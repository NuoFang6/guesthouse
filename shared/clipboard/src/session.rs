// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The host's side of one guest's port, of either version: the text state (`Texts`) and, with a
//! version 2 helper, negotiated binary formats. The host sends explicit copies directly. With
//! mac-offer the guest can request a format from an automatic announcement. Guest binary
//! copies also use an offer followed by a request.
//!
//! No input or output here: the host's thread reads lines and bodies and writes what `Out` says.

use crate::wire::{self, ImageRefused, PNG, Word};
use crate::{Texts, passes};
use std::collections::VecDeque;
use std::sync::Arc;

/// Maximum in-flight extended IDs and recent delivery acknowledgements kept per session.
const MAX_DELIVERIES: usize = 32;

/// What to write to the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Line(String),
    /// A header line, then the body's bytes.
    Data {
        header: String,
        body: Arc<Vec<u8>>,
    },
}

/// What to do after a line from the guest.
#[derive(Debug, PartialEq, Eq)]
pub enum Arrival {
    /// Write these (often nothing).
    Answer(Vec<Out>),
    /// A header that answers the host's `want`: read `bytes` raw bytes now, then `body_read`.
    Body { id: u64, bytes: u64 },
    /// A header that was not asked for, or one too large or not right: the bytes after it cannot be
    /// told from the next line, so the connection ends and the next one starts clean.
    Broken,
}

/// An image the guest's clipboard holds, of which nothing crossed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestOffer {
    pub id: u64,
    pub kind: String,
    /// Local serial. A replacement helper may reuse the same wire ID and kind.
    serial: u64,
}

/// Why the bytes of a guest's offer did not come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// Sharing is off for the machine.
    Off,
    /// The guest offers nothing of that id now (it copied something else since, or left).
    NoOffer,
    /// The guest did not answer in time.
    Timeout,
    /// The guest said no, with its reason (too large, gone from its clipboard).
    Refused(String),
    /// The bytes did not match their checksum.
    BadSum,
    /// The bytes were no PNG.
    NotPng,
    /// The connection ended before the bytes were all there.
    Ended,
}

/// The bytes of an offer, or why they did not come.
pub type Fetched = Result<Arc<Vec<u8>>, FetchError>;

/// The Mac's clipboard holds this image.
struct HostImage {
    id: u64,
    png: Arc<Vec<u8>>,
    sum: [u8; 32],
}

#[derive(Default)]
pub struct Session {
    texts: Texts,
    epoch: u64,
    next_offer: u64,
    /// The guest's version on this connection; 0 before its hello.
    version: u64,
    guest_kinds: Vec<String>,
    mac_offer: Option<MacOffer>,
    /// What the host's clipboard holds when it is an image: sent at hello as text is.
    image: Option<HostImage>,
    /// The checksum of the image both ends have, so it does not go round.
    shared_image: Option<[u8; 32]>,
    /// The guest's offer, and whether the host has not been told of it yet.
    offer: Option<GuestOffer>,
    offer_new: bool,
    /// The offer the host wants the bytes of, and the body being read for it.
    asked: Option<u64>,
    asked_kind: String,
    /// The offer the host stopped waiting for: its answer is read past, not taken.
    late: Option<(u64, String)>,
    reading: Option<(u64, u64, [u8; 32], bool)>,
    fetched: Option<(u64, Fetched)>,
    /// Pending outbound extended transfers and recent guest delivery acknowledgements.
    pending: VecDeque<u64>,
    delivered: VecDeque<(u64, Result<(), String>)>,
    /// Pending drop target reservations and recent settled/refused answers.
    pending_drops: VecDeque<u64>,
    settled_drops: VecDeque<(u64, Result<String, String>)>,
}

struct MacOffer {
    id: u64,
    kinds: Vec<&'static str>,
    requested: Option<&'static str>,
}

impl Session {
    pub fn accepts_mac_offers(&self) -> bool {
        self.version >= 2 && self.guest_kinds.iter().any(|k| k == wire::MAC_OFFER)
    }

    /// The caller owns focus and pasteboard change tracking. Never cache Mac bytes here.
    pub fn announce(&mut self, id: u64, kinds: Vec<&'static str>) -> Option<Out> {
        if !self.accepts_mac_offers()
            || kinds.is_empty()
            || !kinds
                .iter()
                .all(|&k| k == "text" || (matches!(k, PNG | wire::RICH | wire::FILES) && self.supports(k)))
        {
            return None;
        }
        let line = serde_json::json!({"offer": {"id": id, "kinds": kinds}});
        self.mac_offer = Some(MacOffer { id, kinds, requested: None });
        Some(Out::Line(format!("{line}\n")))
    }

    pub fn request_waiting(&self) -> bool {
        self.mac_offer.as_ref().is_some_and(|o| o.requested.is_some())
    }

    pub fn take_request(&mut self, id: u64) -> Option<&'static str> {
        let offer = self.mac_offer.as_ref().filter(|o| o.id == id)?;
        let kind = offer.requested?;
        self.mac_offer = None;
        Some(kind)
    }

    pub fn withdraw(&mut self, id: u64) {
        if self.mac_offer.as_ref().is_some_and(|o| o.id == id) {
            self.mac_offer = None;
        }
    }

    pub fn reply(&mut self, id: u64, kind: &str, body: Arc<Vec<u8>>) -> Option<Out> {
        if kind != "text" {
            return self.send_once(id, kind, body);
        }
        let text = std::str::from_utf8(&body).ok()?;
        if !passes(text) || text.contains('\0') || !self.accepts_mac_offers() {
            return None;
        }
        self.texts.forget();
        self.offered(text)?;
        let line = serde_json::json!({"text": text, "reply": id});
        Some(Out::Line(format!("{line}\n")))
    }

    /// Changes on both a physical disconnect and a new helper on the same socket.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn texts(&self) -> &Texts {
        &self.texts
    }

    /// What the guest copied as text since the last call, if anything.
    pub fn take_text(&mut self) -> Option<String> {
        self.texts.take_for_host()
    }

    /// The guest helper's version on this connection: 0 before its hello.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Whether the guest on this connection takes images.
    pub fn takes_images(&self) -> bool {
        self.version >= 2 && self.guest_kinds.iter().any(|kind| kind == PNG)
    }

    pub fn supports(&self, kind: &str) -> bool {
        self.version >= 2
            && (kind == PNG || wire::EXTRA.contains(&kind))
            && self.guest_kinds.iter().any(|k| k == kind)
    }

    /// Whether the guest answers a drop's reservation. One that does not takes the window it finds
    /// when the files come.
    pub fn settles_drops(&self) -> bool {
        self.version >= 2 && self.guest_kinds.iter().any(|k| k == wire::DROP_TARGET)
    }

    /// A user explicitly requested this copy. Even identical contents may need sending
    /// again, and nothing should be kept for a future hello.
    pub fn send_once(&mut self, id: u64, kind: &str, body: Arc<Vec<u8>>) -> Option<Out> {
        if self.version == 0 {
            return None;
        }
        match kind {
            "text" => {
                let text = std::str::from_utf8(&body).ok()?;
                if !passes(text) || text.contains('\0') {
                    return None;
                }
                self.texts.forget();
                self.offered(text).map(Out::Line)
            }
            PNG if self.takes_images() => {
                self.shared_image = None;
                let out = self.offered_image(id, body).ok().flatten();
                self.image = None;
                out
            }
            wire::DRAG => None,
            _ => self.extended(id, kind, body),
        }
    }

    // Extended items are never replayed on reconnect, especially an explicit file drop.
    pub fn extended(&mut self, id: u64, kind: &str, body: Arc<Vec<u8>>) -> Option<Out> {
        if !self.supports(kind) || !wire::EXTRA.contains(&kind) || body.len() as u64 > wire::body_limit(kind)
        {
            return None;
        }
        if kind != wire::DROP {
            self.host_copied();
            self.guest_copied();
            self.texts.forget();
        } else {
            self.pending_drops.retain(|&at| at != id);
            self.settled_drops.retain(|(at, _)| *at != id);
        }
        self.track(id);
        let header = wire::data_line(id, kind, body.len() as u64, &wire::sha256(&body));
        Some(Out::Data { header, body })
    }

    /// Asks the guest to settle the drop target for `id` before packing starts.
    pub fn reserve_drop(&mut self, id: u64) -> Option<Out> {
        if !self.supports(wire::DROP) {
            return None;
        }
        self.settled_drops.retain(|(at, _)| *at != id);
        self.pending_drops.retain(|&at| at != id);
        if self.pending_drops.len() >= MAX_DELIVERIES {
            self.pending_drops.pop_front();
        }
        self.pending_drops.push_back(id);
        Some(Out::Line(wire::drop_line(id)))
    }

    /// Frees a pending or settled drop reservation on the guest if the guest may still hold one.
    pub fn cancel_drop(&mut self, id: u64) -> Option<Out> {
        let was_pending = self.take_pending_drop(id);
        let was_settled_ok =
            self.settled_drops.iter().rev().find(|(at, _)| *at == id).is_some_and(|(_, res)| res.is_ok());
        self.settled_drops.retain(|(at, _)| *at != id);
        if (was_pending || was_settled_ok) && self.supports(wire::DROP) {
            Some(Out::Line(wire::cancel_drop_line(id)))
        } else {
            None
        }
    }

    pub fn drop_settled(&self, id: u64) -> Option<Result<String, String>> {
        self.settled_drops.iter().rev().find(|(at, _)| *at == id).map(|(_, res)| res.clone())
    }

    fn take_pending_drop(&mut self, id: u64) -> bool {
        if let Some(pos) = self.pending_drops.iter().position(|&at| at == id) {
            self.pending_drops.remove(pos);
            true
        } else {
            false
        }
    }

    fn record_drop_settled(&mut self, id: u64, result: Result<String, String>) {
        self.settled_drops.retain(|(at, _)| *at != id);
        if self.settled_drops.len() >= MAX_DELIVERIES {
            self.settled_drops.pop_front();
        }
        self.settled_drops.push_back((id, result));
    }

    fn track(&mut self, id: u64) {
        self.delivered.retain(|(at, _)| *at != id);
        self.pending.retain(|&at| at != id);
        if self.pending.len() >= MAX_DELIVERIES {
            self.pending.pop_front();
        }
        self.pending.push_back(id);
    }

    fn take_pending(&mut self, id: u64) -> bool {
        if let Some(pos) = self.pending.iter().position(|&at| at == id) {
            self.pending.remove(pos);
            true
        } else {
            false
        }
    }

    fn record_delivery(&mut self, id: u64, result: Result<(), String>) {
        self.delivered.retain(|(at, _)| *at != id);
        if self.delivered.len() >= MAX_DELIVERIES {
            self.delivered.pop_front();
        }
        self.delivered.push_back((id, result));
    }

    /// Everything the host's side said came from the guest is older now: the host copied.
    fn host_copied(&mut self) {
        self.offer = None;
        self.offer_new = false;
    }

    /// The guest copied: what the host copied before is older.
    fn guest_copied(&mut self) {
        self.image = None;
        self.shared_image = None;
    }

    /// The host's clipboard holds `text`. Returns the line to send now, if any.
    pub fn offered(&mut self, text: &str) -> Option<String> {
        if passes(text) && self.texts.last_text() != Some(text) {
            self.host_copied();
            self.image = None;
            self.shared_image = None;
        }
        self.texts.offered(text)
    }

    /// The host's clipboard holds the PNG `png`, numbered `id` by the host. Returns what to send
    /// now: nothing when the guest has it already or takes no images (it gets it at its hello if
    /// it does then).
    pub fn offered_image(&mut self, id: u64, png: Arc<Vec<u8>>) -> Result<Option<Out>, ImageRefused> {
        wire::image_passes(&png)?;
        let sum = wire::sha256(&png);
        if self.shared_image == Some(sum) {
            return Ok(None);
        }
        self.host_copied();
        self.texts.forget();
        self.shared_image = Some(sum);
        self.track(id);
        let image = HostImage { id, png, sum };
        let out = self.takes_images().then(|| data_out(&image));
        self.image = Some(image);
        Ok(out)
    }

    /// A line came from the guest. With sharing `on` off nothing is kept, but a hello is noted.
    pub fn arrived(&mut self, line: &str, on: bool) -> Arrival {
        self.arrived_if(line, on, |_| true)
    }

    /// Keep disallowed copies out of the pending slot even while the viewer is away.
    /// Control words and receipts continue to work in either direction.
    pub fn arrived_if(&mut self, line: &str, on: bool, receive: impl Fn(&str) -> bool) -> Arrival {
        let word = wire::word(line);
        let v2 = self.version >= 2;
        let mut out = Vec::new();
        match word {
            Word::Hello { version, kinds, start } => {
                if start && self.version != 0 {
                    self.hung_up();
                }
                let first = self.version == 0;
                let text = self.texts.hello(on);
                if first {
                    self.version = version;
                    self.guest_kinds = kinds;
                    if version >= 2 {
                        let extra = self.accepts_mac_offers() || wire::EXTRA.iter().any(|k| self.supports(k));
                        out.push(Out::Line(if extra { wire::extended_hello() } else { wire::hello_line() }));
                    }
                }
                out.extend(text.map(Out::Line));
                if let (true, true, true, Some(image)) = (first, on, self.takes_images(), &self.image) {
                    out.push(data_out(image));
                }
            }
            Word::Want { id, kind } if on => {
                if let Some(offer) = self.mac_offer.as_mut().filter(|o| o.id == id && o.requested.is_none()) {
                    offer.requested = offer.kinds.iter().copied().find(|&k| k == kind);
                }
            }
            Word::Text(text) if receive("text") => {
                if self.texts.copied(text, on) {
                    self.guest_copied();
                    self.host_copied();
                }
            }
            Word::Offer { id, kind }
                if on && receive(&kind) && self.supports(&kind) && kind != wire::DROP =>
            {
                self.guest_copied();
                self.texts.forget();
                self.next_offer = self.next_offer.wrapping_add(1);
                self.offer = Some(GuestOffer { id, kind, serial: self.next_offer });
                self.offer_new = true;
            }
            Word::Gone(id) if self.offer.as_ref().is_some_and(|offer| offer.id == id) => self.host_copied(),
            Word::DropSettled { id, folder } if v2 && self.take_pending_drop(id) => {
                self.record_drop_settled(id, Ok(folder));
            }
            Word::Refuse { id, why } if v2 => {
                if self.take_pending(id) {
                    if self.image.as_ref().is_some_and(|image| image.id == id) {
                        self.shared_image = None;
                    }
                    self.record_delivery(id, Err(why));
                } else if self.take_pending_drop(id) {
                    self.record_drop_settled(id, Err(why));
                } else if self.asked == Some(id) {
                    self.asked = None;
                    self.fetched = Some((id, Err(FetchError::Refused(why))));
                }
            }
            Word::Took(id) if v2 && self.take_pending(id) => {
                self.record_delivery(id, Ok(()));
            }
            Word::Data { id, kind, bytes, sha256 } => {
                let asked = self.asked == Some(id) && self.asked_kind == kind;
                let late = self.late.as_ref().is_some_and(|(at, k)| *at == id && *k == kind);
                if !v2
                    || !(asked || late)
                    || !self.supports(&kind)
                    || bytes == 0
                    || bytes > wire::body_limit(&kind)
                {
                    return Arrival::Broken;
                }
                self.reading = Some((id, bytes, sha256, kind == PNG));
                return Arrival::Body { id, bytes };
            }
            Word::BadData { .. } => return Arrival::Broken,
            _ => {}
        }
        Arrival::Answer(out)
    }

    /// Asks for offer `id`'s bytes. The `want` line to send, or why there is nothing to ask for.
    pub fn want(&mut self, id: u64) -> Result<Out, FetchError> {
        if self.asked.is_some() || self.late.as_ref().is_some_and(|(at, _)| *at == id) {
            return Err(FetchError::NoOffer);
        }
        match &self.offer {
            Some(offer) if self.supports(&offer.kind) && offer.id == id => {
                self.asked = Some(id);
                self.asked_kind.clone_from(&offer.kind);
                self.fetched = None;
                Ok(Out::Line(wire::want_line(id, &offer.kind)))
            }
            _ => Err(FetchError::NoOffer),
        }
    }

    /// The host stopped waiting for offer `id`: a late answer is read and dropped.
    pub fn gave_up(&mut self, id: u64) {
        if self.asked == Some(id) {
            self.asked = None;
            self.late = Some((id, std::mem::take(&mut self.asked_kind)));
        }
        if self.fetched.as_ref().is_some_and(|(at, _)| *at == id) {
            self.fetched = None;
        }
    }

    /// The body of data `id` was read, or could not be. Checks it against its header's checksum
    /// and that it is a PNG; keeps it for `take_fetched` if the host still waits for it.
    pub fn body_read(&mut self, id: u64, body: Result<Vec<u8>, FetchError>, on: bool) {
        let Some((reading, size, sum, png)) = self.reading.take() else { return };
        if reading != id {
            return;
        }
        let result = body.and_then(|bytes| {
            if !on {
                Err(FetchError::Off)
            } else if bytes.len() as u64 != size {
                Err(FetchError::Ended)
            } else if wire::sha256(&bytes) != sum {
                Err(FetchError::BadSum)
            } else if png && !wire::is_png(&bytes) {
                Err(FetchError::NotPng)
            } else {
                Ok(Arc::new(bytes))
            }
        });
        if self.late.as_ref().is_some_and(|(at, _)| *at == id) {
            self.late = None;
        }
        if self.asked == Some(id) {
            if png && result.is_ok() && self.offer.as_ref().is_some_and(|o| o.id == id) {
                // The host's clipboard is about to hold it: it is not to go back.
                self.shared_image = Some(sum);
            }
            self.asked = None;
            self.fetched = Some((id, result));
        }
    }

    /// The answer to `want(id)`, once it came.
    pub fn take_fetched(&mut self, id: u64) -> Option<Fetched> {
        if self.fetched.as_ref().is_some_and(|(at, _)| *at == id) {
            return self.fetched.take().map(|(_, result)| result);
        }
        None
    }

    /// The guest's offer, once: the host shows it (a lazy item on its clipboard).
    pub fn take_offer(&mut self) -> Option<GuestOffer> {
        std::mem::take(&mut self.offer_new).then(|| self.offer.clone()).flatten()
    }

    /// The guest's offer now, whether or not the host was told.
    pub fn current_offer(&self) -> Option<&GuestOffer> {
        self.offer.as_ref()
    }

    /// What the guest said of the host's outbound item `id`: accepted, or why not.
    pub fn delivery(&self, id: u64) -> Option<Result<(), String>> {
        self.delivered.iter().rev().find(|(at, _)| *at == id).map(|(_, result)| result.clone())
    }

    /// The connection ended: the guest says hello again before it is sent anything, and its offer
    /// went with it.
    pub fn hung_up(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.texts.hung_up();
        self.texts.forget();
        self.guest_copied();
        self.version = 0;
        self.guest_kinds.clear();
        self.mac_offer = None;
        while let Some(id) = self.pending.pop_front() {
            self.record_delivery(id, Err("Guest clipboard disconnected".into()));
        }
        while let Some(id) = self.pending_drops.pop_front() {
            self.record_drop_settled(id, Err("Guest clipboard disconnected".into()));
        }
        self.reading = None;
        self.late = None;
        if let Some(id) = self.asked.take().or_else(|| self.fetched.take().map(|(id, _)| id)) {
            self.fetched = Some((id, Err(FetchError::Ended)));
        }
        self.host_copied();
    }
}

fn data_out(image: &HostImage) -> Out {
    Out::Data {
        header: wire::data_line(image.id, PNG, image.png.len() as u64, &image.sum),
        body: image.png.clone(),
    }
}
