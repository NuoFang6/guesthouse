//! Pure-Wayland direct-scanout picture subsurface (`OwnSurface`).
//!
//! Layout for compositor direct scanout (zero-copy KMS):
//! - Parent toplevel attaches a 1x1 opaque black `wp_single_pixel_buffer_v1` (or `wl_shm` fallback)
//!   scaled via `wp_viewport`.
//! - Picture subsurface is placed *above* parent (`subsurface.place_above(&parent)`), desync, with
//!   an empty input region and full opaque region.
//! - Every overlay (bar, HUD, toast, modal, spinner, captured cursor) lives on separate subsurfaces
//!   that detach (`attach(None, 0, 0); commit()`) whenever hidden.

use crate::bench::LatencyTracker;
use crate::frames::buffer_holds::BufferHolds;
use crate::frames::crop::Crop;
use crate::frames::dmabuf_feedback::{self, Reading, Tranche};
use crate::frames::ring::is_dmabuf;
use crate::frames::screen_frame::Placement;
use crate::frames::surface_formats::{LINEAR, opaque_twin, pixel_bytes, shm_layout};
use crate::frames::unlisted::{self, Unlisted};
use crate::frames::{CpuFrame, RingSyncFds, SlotFrame};
use crate::wayland::output_colours::{ColourTracker, OutputDescTag};
use crate::wayland::pacing::{FrameDoneTag, FramePacer};
use crate::wayland::shm_pool::{ShmBufferTag, ShmPool};
use guesthouse_frame_socket::Descriptor;
use std::collections::{HashMap, HashSet, VecDeque};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_shm::WlShm, wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface,
};
use wayland_client::{Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_surface_v1::WpColorManagementSurfaceV1, wp_color_manager_v1::RenderIntent,
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wp_image_description_v1::WpImageDescriptionV1,
};
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1::WpContentTypeManagerV1,
    wp_content_type_v1::{Type as ContentType, WpContentTypeV1},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation,
    wp_presentation_feedback::{self, Kind as PresentKind, WpPresentationFeedback},
};
use wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1::WpTearingControlManagerV1,
    wp_tearing_control_v1::{PresentationHint, WpTearingControlV1},
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};

/// Cache key for imported dmabuf/shm `wl_buffer` objects per ring slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotKey {
    pub generation: u32,
    pub slot: u32,
    pub crop_x: i32,
    pub crop_y: i32,
    pub crop_w: i32,
    pub crop_h: i32,
}

/// Accepted dmabuf buffer layout used to gate `create_immed` after an async `create` succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DmabufLayout {
    pub fourcc: u32,
    pub modifier: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u64,
}

/// User data on `zwp_linux_buffer_params_v1` for non-fatal async `create` replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferParamTag {
    pub owner: u32,
    pub key: SlotKey,
    pub layout: DmabufLayout,
}

/// Marker user data on picture `wl_buffer` objects (buffers are tracked by their `ObjectId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureTag;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentTag {
    pub owner: u32,
    pub committed_at_us: u64,
}

/// Statistics collected from `wp_presentation_feedback`, matching the baseline `Shown` log line.
#[derive(Debug, Default, Clone)]
pub struct ShownStats {
    pub presented: u64,
    pub zero_copy: u64,
    pub discarded: u64,
}

struct PendingSlot {
    key: SlotKey,
    slot: SlotFrame,
    crop: Option<Crop>,
    cut_rect: Option<Crop>,
    sdr_nits: Option<u32>,
}

/// A picture subsurface attached above its parent toplevel for zero-copy direct scanout.
pub struct OwnSurface {
    pub owner: u32,
    pub surface: WlSurface,
    pub subsurface: WlSubsurface,
    pub viewport: Option<WpViewport>,
    content_type: Option<WpContentTypeV1>,
    tearing: Option<WpTearingControlV1>,
    tearing_async: bool,
    colour_surface: Option<WpColorManagementSurfaceV1>,
    dmabuf_feedback: Option<ZwpLinuxDmabufFeedbackV1>,
    feedback_reading: Reading,
    pub last_tranches: Vec<Tranche>,
    pub feedback_main_device: Option<u64>,
    pub feedback_logged: bool,
    cached_buffers: HashMap<SlotKey, WlBuffer>,
    pending_buffers: HashSet<SlotKey>,
    accepted_dmabuf_layouts: HashSet<DmabufLayout>,
    pending_slot: Option<PendingSlot>,
    holds: BufferHolds<ObjectId, WlBuffer>,
    cpu_shm: ShmPool,
    last_placement: Option<Placement>,
    last_sub_pos: Option<(i32, i32)>,
    parent_commit_needed: bool,
    last_crop: Option<Crop>,
    pub last_format: Option<(u32, u64)>,
    pub last_hdr: bool,
    hdr_desc: Option<WpImageDescriptionV1>,
    hdr_key: Option<(u32, u32)>,
    hdr_ready: bool,
    pub dmabuf_failed: bool,
    /// Frames in a layout the compositor doesn't list, which are never asked for.
    pub unlisted: Unlisted,
    syncobj_mgr: Option<WpLinuxDrmSyncobjManagerV1>,
    syncobj_surface: Option<WpLinuxDrmSyncobjSurfaceV1>,
    sync_timelines: Option<(u32, WpLinuxDrmSyncobjTimelineV1, WpLinuxDrmSyncobjTimelineV1)>,
    pub explicit_sync_frames: u64,
    pub shown: ShownStats,
    epoch: Instant,
    last_stats_log: Instant,
    pending_feedback: VecDeque<WpPresentationFeedback>,
    pub pacer: FramePacer,
}

pub struct OwnSurfaceGlobals<'a> {
    pub compositor: &'a WlCompositor,
    pub subcompositor: &'a WlSubcompositor,
    pub viewporter: Option<&'a WpViewporter>,
    pub dmabuf: Option<&'a ZwpLinuxDmabufV1>,
    pub syncobj_mgr: Option<&'a WpLinuxDrmSyncobjManagerV1>,
    pub content_type: Option<&'a WpContentTypeManagerV1>,
    pub tearing: Option<&'a WpTearingControlManagerV1>,
    pub colour: &'a ColourTracker,
}

impl OwnSurface {
    pub fn new<D>(
        owner: u32,
        parent: &WlSurface,
        globals: &OwnSurfaceGlobals<'_>,
        qh: &QueueHandle<D>,
    ) -> Self
    where
        D: Dispatch<WlSurface, ()>
            + Dispatch<WlSubsurface, ()>
            + Dispatch<WpViewport, ()>
            + Dispatch<WpContentTypeV1, ()>
            + Dispatch<WpTearingControlV1, ()>
            + Dispatch<WpColorManagementSurfaceV1, ()>
            + Dispatch<ZwpLinuxDmabufFeedbackV1, u32>
            + Dispatch<WpLinuxDrmSyncobjSurfaceV1, ()>
            + Dispatch<wayland_client::protocol::wl_region::WlRegion, ()>
            + 'static,
    {
        let surface = globals.compositor.create_surface(qh, ());
        let empty = globals.compositor.create_region(qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();

        let subsurface = globals.subcompositor.get_subsurface(&surface, parent, qh, ());
        // Critical for direct scanout: picture subsurface sits ABOVE the 1x1 black parent surface.
        subsurface.place_above(parent);
        subsurface.set_desync();

        let viewport = globals.viewporter.map(|vp| vp.get_viewport(&surface, qh, ()));
        let content_type = globals.content_type.map(|ct| {
            let obj = ct.get_surface_content_type(&surface, qh, ());
            obj.set_content_type(ContentType::Game);
            obj
        });
        let tearing = globals.tearing.map(|tc| tc.get_tearing_control(&surface, qh, ()));
        let colour_surface = globals.colour.manager.as_ref().map(|cm| cm.get_surface(&surface, qh, ()));
        let dmabuf_feedback = globals
            .dmabuf
            .and_then(|dm| (dm.version() >= 4).then(|| dm.get_surface_feedback(&surface, qh, owner)));
        // Do NOT create wp_linux_drm_syncobj_surface_v1 eagerly: the protocol forbids committing
        // implicit-sync dmabufs or wl_shm buffers while a syncobj surface object is attached.
        let syncobj_mgr = globals.syncobj_mgr.cloned();

        let now = Instant::now();
        Self {
            owner,
            surface,
            subsurface,
            viewport,
            content_type,
            tearing,
            tearing_async: false,
            colour_surface,
            dmabuf_feedback,
            feedback_reading: Reading::default(),
            last_tranches: Vec::new(),
            feedback_main_device: None,
            feedback_logged: false,
            cached_buffers: HashMap::new(),
            pending_buffers: HashSet::new(),
            accepted_dmabuf_layouts: HashSet::new(),
            pending_slot: None,
            holds: BufferHolds::default(),
            cpu_shm: ShmPool::new(),
            last_placement: None,
            last_sub_pos: None,
            parent_commit_needed: false,
            last_crop: None,
            last_format: None,
            last_hdr: false,
            hdr_desc: None,
            hdr_key: None,
            hdr_ready: false,
            dmabuf_failed: false,
            unlisted: Unlisted::default(),
            syncobj_mgr,
            syncobj_surface: None,
            sync_timelines: None,
            explicit_sync_frames: 0,
            pacer: FramePacer::default(),
            shown: ShownStats::default(),
            epoch: now,
            last_stats_log: now,
            pending_feedback: VecDeque::new(),
        }
    }

    pub fn set_tearing(&mut self, allow_async: bool) {
        if self.tearing_async == allow_async {
            return;
        }
        self.tearing_async = allow_async;
        if let Some(tc) = &self.tearing {
            tc.set_presentation_hint(if allow_async {
                PresentationHint::Async
            } else {
                PresentationHint::Vsync
            });
        }
    }

    /// Imports the acquire and release DRM syncobj timelines for a ring generation.
    pub fn import_sync_timelines<D>(
        &mut self,
        mgr: &WpLinuxDrmSyncobjManagerV1,
        fds: &RingSyncFds,
        qh: &QueueHandle<D>,
    ) where
        D: Dispatch<WpLinuxDrmSyncobjTimelineV1, ()> + 'static,
    {
        if let Some((_, old_acq, old_rel)) = self.sync_timelines.take() {
            old_acq.destroy();
            old_rel.destroy();
        }
        let acq = mgr.import_timeline(fds.acquire.as_fd(), qh, ());
        let rel = mgr.import_timeline(fds.release.as_fd(), qh, ());
        self.sync_timelines = Some((fds.generation, acq, rel));
    }

    /// Updates subsurface position and viewport destination, returning `true` if a live surface changed.
    pub fn place(
        &mut self,
        p: Placement,
        compositor: &WlCompositor,
        qh: &QueueHandle<impl Dispatch<wayland_client::protocol::wl_region::WlRegion, ()> + 'static>,
    ) -> bool {
        let had = self.last_placement.is_some();
        if self.last_placement == Some(p) {
            return false;
        }
        self.last_placement = Some(p);
        let pos = (p.x.round() as i32, p.y.round() as i32);
        if self.last_sub_pos != Some(pos) {
            self.subsurface.set_position(pos.0, pos.1);
            self.last_sub_pos = Some(pos);
            self.parent_commit_needed = true;
        }
        if let Some(vp) = &self.viewport {
            vp.set_destination(p.width.max(1), p.height.max(1));
        }
        let opaque = compositor.create_region(qh, ());
        opaque.add(0, 0, p.width.max(1), p.height.max(1));
        self.surface.set_opaque_region(Some(&opaque));
        opaque.destroy();
        had
    }

    /// Returns `true` once after `subsurface.set_position` changed so the caller commits parent.
    pub fn take_parent_commit(&mut self) -> bool {
        std::mem::take(&mut self.parent_commit_needed)
    }

    /// Shows a GPU dmabuf or memfd `SlotFrame` with optional crop and HDR colour description.
    /// Returns `Ok(true)` if committed now, or `Ok(false)` while waiting for async dmabuf import.
    #[allow(clippy::too_many_arguments)]
    pub fn show_slot<D>(
        &mut self,
        slot: SlotFrame,
        placement: Placement,
        crop: Option<Crop>,
        compositor: &WlCompositor,
        shm: Option<&WlShm>,
        dmabuf: Option<&ZwpLinuxDmabufV1>,
        presentation: Option<&WpPresentation>,
        colour: &ColourTracker,
        active_output: Option<u32>,
        guest_sdr_nits: Option<u32>,
        qh: &QueueHandle<D>,
    ) -> Result<bool, &'static str>
    where
        D: Dispatch<WlBuffer, PictureTag>
            + Dispatch<ZwpLinuxBufferParamsV1, BufferParamTag>
            + Dispatch<WlShmPool, ()>
            + Dispatch<WpPresentationFeedback, PresentTag>
            + Dispatch<WlCallback, FrameDoneTag>
            + Dispatch<WpImageDescriptionCreatorParamsV1, ()>
            + Dispatch<WpImageDescriptionV1, OutputDescTag>
            + Dispatch<WpLinuxDrmSyncobjSurfaceV1, ()>
            + Dispatch<wayland_client::protocol::wl_region::WlRegion, ()>
            + 'static,
    {
        let d = slot.descriptor;
        let is_dma = is_dmabuf(&slot.file);
        if is_dma && !self.feedback_accepts(d.format.fourcc, d.format.modifier) {
            self.unlisted.came(d.format, Instant::now());
            return Ok(false);
        }
        self.unlisted.listed();
        self.place(placement, compositor, qh);

        // Byte-offset cropping (`cut_rect`) is only valid for CPU `wl_shm` slots; dmabufs (both
        // tiled and linear) must keep their GPU-aligned plane offset and crop via `wp_viewport`.
        let (crop_key, cut_rect) = match crop {
            Some(c) if !is_dma && d.format.modifier == LINEAR && pixel_bytes(d.format.fourcc).is_some() => {
                ((c.x, c.y, c.width, c.height), Some(c))
            }
            _ => ((0, 0, 0, 0), None),
        };
        let key = SlotKey {
            generation: slot.generation,
            slot: slot.slot,
            crop_x: crop_key.0,
            crop_y: crop_key.1,
            crop_w: crop_key.2,
            crop_h: crop_key.3,
        };

        // Retire buffers from previous generations or different crop rectangles.
        if self.cached_buffers.keys().any(|k| k.generation != slot.generation) {
            self.pending_buffers.retain(|k| k.generation == slot.generation);
            self.pending_slot = None;
            let old: Vec<_> = self.cached_buffers.drain().collect();
            for (_, buf) in old {
                let id = buf.id();
                if let Some(dead) = self.holds.retire(id, buf) {
                    dead.destroy();
                }
            }
        }

        let wl_buf = if let Some(buf) = self.cached_buffers.get(&key) {
            buf.clone()
        } else if is_dma {
            let dm = dmabuf.ok_or("no zwp_linux_dmabuf_v1")?;
            let layout = DmabufLayout {
                fourcc: d.format.fourcc,
                modifier: d.format.modifier,
                width: d.width,
                height: d.height,
                stride: d.stride,
                offset: d.offset,
            };
            let use_immed = dm.version() >= 2 && self.accepted_dmabuf_layouts.contains(&layout);
            let tag = BufferParamTag { owner: self.owner, key, layout };
            if !use_immed && self.pending_buffers.contains(&key) {
                self.pending_slot = Some(PendingSlot { key, slot, crop, cut_rect, sdr_nits: guest_sdr_nits });
                return Ok(false);
            }
            if let Some(buf) = create_dmabuf_buffer(dm, &slot.file, d, cut_rect, tag, use_immed, qh)? {
                self.cached_buffers.insert(key, buf.clone());
                buf
            } else {
                self.pending_buffers.insert(key);
                // Hold the newest pending slot so it commits immediately on `Event::Created` even on
                // an idle static desktop where no second frame arrives.
                self.pending_slot = Some(PendingSlot { key, slot, crop, cut_rect, sdr_nits: guest_sdr_nits });
                return Ok(false);
            }
        } else {
            let shm = shm.ok_or("no wl_shm")?;
            let buf = create_shm_slot_buffer(shm, &slot.file, d, cut_rect, qh)?;
            self.cached_buffers.insert(key, buf.clone());
            buf
        };

        self.pending_slot = None;
        self.commit_slot_buffer(
            wl_buf,
            slot,
            is_dma,
            crop,
            cut_rect,
            presentation,
            colour,
            active_output,
            guest_sdr_nits,
            qh,
        );
        Ok(true)
    }

    /// Commits a held `pending_slot` right after its async `zwp_linux_buffer_params_v1::Created`.
    pub fn commit_pending<D>(
        &mut self,
        presentation: Option<&WpPresentation>,
        colour: &ColourTracker,
        active_output: Option<u32>,
        qh: &QueueHandle<D>,
    ) -> bool
    where
        D: Dispatch<WpPresentationFeedback, PresentTag>
            + Dispatch<WlCallback, FrameDoneTag>
            + Dispatch<WpImageDescriptionCreatorParamsV1, ()>
            + Dispatch<WpImageDescriptionV1, OutputDescTag>
            + Dispatch<WpLinuxDrmSyncobjSurfaceV1, ()>
            + 'static,
    {
        let Some(p) = self.pending_slot.take() else { return false };
        let Some(wl_buf) = self.cached_buffers.get(&p.key).cloned() else {
            self.pending_slot = Some(p);
            return false;
        };
        let is_dma = is_dmabuf(&p.slot.file);
        self.commit_slot_buffer(
            wl_buf,
            p.slot,
            is_dma,
            p.crop,
            p.cut_rect,
            presentation,
            colour,
            active_output,
            p.sdr_nits,
            qh,
        );
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_slot_buffer<D>(
        &mut self,
        wl_buf: WlBuffer,
        mut slot: SlotFrame,
        is_dma: bool,
        crop: Option<Crop>,
        cut_rect: Option<Crop>,
        presentation: Option<&WpPresentation>,
        colour: &ColourTracker,
        active_output: Option<u32>,
        guest_sdr_nits: Option<u32>,
        qh: &QueueHandle<D>,
    ) where
        D: Dispatch<WpPresentationFeedback, PresentTag>
            + Dispatch<WlCallback, FrameDoneTag>
            + Dispatch<WpImageDescriptionCreatorParamsV1, ()>
            + Dispatch<WpImageDescriptionV1, OutputDescTag>
            + Dispatch<WpLinuxDrmSyncobjSurfaceV1, ()>
            + 'static,
    {
        let d = slot.descriptor;
        // Set wp_viewport source rectangle when cropping a non-linear buffer.
        if let Some(vp) = &self.viewport {
            if let Some(c) = crop
                && cut_rect.is_none()
            {
                if self.last_crop != Some(c) {
                    vp.set_source(f64::from(c.x), f64::from(c.y), f64::from(c.width), f64::from(c.height));
                    self.last_crop = Some(c);
                }
            } else if self.last_crop.is_some() {
                vp.set_source(-1.0, -1.0, -1.0, -1.0);
                self.last_crop = None;
            }
        }

        // Update HDR colour description when frame HDR flag (ITU-T H.273 PQ = 16) or output luminance changes.
        let is_hdr = d.colour.transfer == crate::frames::slot_hold::PQ_TRANSFER;
        self.update_colour(is_hdr, colour, active_output, guest_sdr_nits, qh);

        self.last_format = Some((opaque_twin(d.format.fourcc), d.format.modifier));
        self.holds.hold(wl_buf.id(), slot.take_release());
        self.surface.attach(Some(&wl_buf), 0, 0);
        if is_dma
            && let (Some(mgr), Some((sync_gen, acq_tl, rel_tl)), Some(pts)) =
                (&self.syncobj_mgr, &self.sync_timelines, slot.sync)
            && *sync_gen == slot.generation
        {
            let ss = self.syncobj_surface.get_or_insert_with(|| mgr.get_surface(&self.surface, qh, ()));
            ss.set_acquire_point(acq_tl, (pts.acquire >> 32) as u32, pts.acquire as u32);
            ss.set_release_point(rel_tl, (pts.release >> 32) as u32, pts.release as u32);
            self.explicit_sync_frames += 1;
        } else if let Some(ss) = self.syncobj_surface.take() {
            ss.destroy();
        }
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.request_presentation(presentation, qh);
        self.surface.commit();
    }

    /// Shows a CPU BGRA frame (e.g. from QEMU D-Bus display) on the picture subsurface.
    pub fn show_cpu<D>(
        &mut self,
        cpu: &CpuFrame,
        placement: Placement,
        compositor: &WlCompositor,
        shm: &WlShm,
        presentation: Option<&WpPresentation>,
        qh: &QueueHandle<D>,
    ) where
        D: Dispatch<WlShmPool, ()>
            + Dispatch<WlBuffer, ShmBufferTag>
            + Dispatch<WpPresentationFeedback, PresentTag>
            + Dispatch<WlCallback, FrameDoneTag>
            + Dispatch<wayland_client::protocol::wl_region::WlRegion, ()>
            + 'static,
    {
        self.place(placement, compositor, qh);
        if let Some(vp) = &self.viewport
            && self.last_crop.take().is_some()
        {
            vp.set_source(-1.0, -1.0, -1.0, -1.0);
        }
        if let Some(ss) = self.syncobj_surface.take() {
            ss.destroy();
        }
        if let Some(buf) = self.cpu_shm.upload_bgra(
            shm,
            qh,
            cpu.width,
            cpu.height,
            cpu.stride,
            &cpu.bgra,
            wayland_client::protocol::wl_shm::Format::Xrgb8888,
        ) {
            self.surface.attach(Some(&buf), 0, 0);
            self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            self.request_presentation(presentation, qh);
            self.surface.commit();
        }
    }

    fn update_colour<D>(
        &mut self,
        hdr: bool,
        colour: &ColourTracker,
        active_output: Option<u32>,
        guest_sdr_nits: Option<u32>,
        qh: &QueueHandle<D>,
    ) where
        D: Dispatch<WpImageDescriptionCreatorParamsV1, ()>
            + Dispatch<WpImageDescriptionV1, OutputDescTag>
            + 'static,
    {
        let Some(cs) = &self.colour_surface else { return };
        if !hdr {
            if self.last_hdr {
                cs.unset_image_description();
                self.last_hdr = false;
            }
            return;
        }
        let peak = colour.peak_nits_for(active_output);
        let ref_white = colour.ref_white_for(active_output, guest_sdr_nits);
        if self.hdr_key != Some((peak, ref_white)) {
            if let Some(old) = self.hdr_desc.take() {
                old.destroy();
            }
            self.hdr_ready = false;
            self.hdr_key = Some((peak, ref_white));
            self.hdr_desc = colour.create_hdr_description(
                peak,
                ref_white,
                colour.screen_ref_for(active_output),
                qh,
                OutputDescTag::SurfaceHdr(self.owner),
            );
        }
        if self.hdr_ready
            && !self.last_hdr
            && let Some(desc) = &self.hdr_desc
        {
            cs.set_image_description(desc, RenderIntent::Perceptual);
            self.last_hdr = true;
        }
    }

    pub fn hdr_key(&self) -> Option<(u32, u32)> {
        self.hdr_key
    }

    pub fn on_hdr_desc_ready(&mut self, ready: bool) {
        self.hdr_ready = ready;
        if ready && let (Some(cs), Some(desc)) = (&self.colour_surface, &self.hdr_desc) {
            cs.set_image_description(desc, RenderIntent::Perceptual);
            self.last_hdr = true;
        } else if !ready {
            if let Some(old) = self.hdr_desc.take() {
                old.destroy();
            }
            self.hdr_key = None;
        }
    }

    fn request_presentation<D>(&mut self, presentation: Option<&WpPresentation>, qh: &QueueHandle<D>)
    where
        D: Dispatch<WpPresentationFeedback, PresentTag> + Dispatch<WlCallback, FrameDoneTag> + 'static,
    {
        self.pacer.request(self.owner, &self.surface, qh);
        if let Some(pres) = presentation {
            let committed_at_us = self.epoch.elapsed().as_micros() as u64;
            let fb = pres.feedback(&self.surface, qh, PresentTag { owner: self.owner, committed_at_us });
            self.pending_feedback.push_back(fb);
            while self.pending_feedback.len() > 64 {
                self.pending_feedback.pop_front();
            }
        }
    }

    pub fn on_buffer_release(&mut self, buf_id: &ObjectId) {
        if let Some(dead) = self.holds.released(buf_id) {
            dead.destroy();
        }
    }

    /// Handles `zwp_linux_buffer_params_v1` replies. Returns `true` when `pending_slot` is now
    /// ready to be committed via [`Self::commit_pending`].
    pub fn on_dmabuf_params_event(
        &mut self,
        params: &ZwpLinuxBufferParamsV1,
        tag: BufferParamTag,
        event: zwp_linux_buffer_params_v1::Event,
    ) -> bool {
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                self.pending_buffers.remove(&tag.key);
                self.accepted_dmabuf_layouts.insert(tag.layout);
                if let Some(old) = self.cached_buffers.insert(tag.key, buffer) {
                    let id = old.id();
                    if let Some(dead) = self.holds.retire(id, old) {
                        dead.destroy();
                    }
                }
                params.destroy();
                self.pending_slot.as_ref().is_some_and(|p| p.key == tag.key)
            }
            zwp_linux_buffer_params_v1::Event::Failed => {
                self.pending_buffers.remove(&tag.key);
                if self.pending_slot.as_ref().is_some_and(|p| p.key == tag.key) {
                    self.pending_slot = None;
                }
                self.dmabuf_failed = true;
                params.destroy();
                false
            }
            _ => false,
        }
    }

    pub fn on_feedback_event(&mut self, event: zwp_linux_dmabuf_feedback_v1::Event) -> Option<String> {
        match event {
            zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } => {
                if device.len() >= 8 {
                    self.feedback_main_device =
                        Some(u64::from_ne_bytes(device[..8].try_into().unwrap_or([0; 8])));
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd, size } => {
                self.feedback_reading.format_table(&fd, size);
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                self.feedback_reading.tranche_formats(&indices);
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFlags { flags: WEnum::Value(flags) } => {
                self.feedback_reading
                    .tranche_scanout(flags.contains(zwp_linux_dmabuf_feedback_v1::TrancheFlags::Scanout));
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheDone => {
                self.feedback_reading.tranche_done();
            }
            zwp_linux_dmabuf_feedback_v1::Event::Done => {
                self.last_tranches = self.feedback_reading.done();
                if !self.feedback_logged {
                    self.feedback_logged = true;
                    return Some(format!(
                        "dmabuf feedback: {}",
                        dmabuf_feedback::describe(&self.last_tranches, self.last_format)
                    ));
                }
            }
            _ => {}
        }
        None
    }

    pub fn on_presentation_event(
        &mut self,
        tag: PresentTag,
        event: wp_presentation_feedback::Event,
        bench: &mut LatencyTracker,
    ) -> Option<String> {
        match event {
            wp_presentation_feedback::Event::Presented { flags: WEnum::Value(flags), refresh, .. } => {
                self.shown.presented += 1;
                self.pacer.set_refresh(refresh);
                if flags.contains(PresentKind::ZeroCopy) {
                    self.shown.zero_copy += 1;
                }
                let now_us = self.epoch.elapsed().as_micros() as u64;
                bench.record_commit_to_present(Duration::from_micros(
                    now_us.saturating_sub(tag.committed_at_us),
                ));
            }
            wp_presentation_feedback::Event::Discarded => {
                self.shown.discarded += 1;
            }
            _ => {}
        }
        if self.last_stats_log.elapsed() >= Duration::from_secs(10) {
            self.last_stats_log = Instant::now();
            return Some(self.stats_line());
        }
        None
    }

    pub fn stats_line(&self) -> String {
        format!(
            "frames: Shown {{ presented: {}, zero_copy: {}, discarded: {}, explicit_sync: {} }}",
            self.shown.presented, self.shown.zero_copy, self.shown.discarded, self.explicit_sync_frames
        )
    }

    /// What there is to say about frames the compositor doesn't list. Once they have stayed too long, the
    /// surface counts as refused, so its owner falls back.
    pub fn settle_unlisted(&mut self, now: Instant) -> Option<unlisted::Note> {
        let note = self.unlisted.settle(now)?;
        self.dmabuf_failed |= note.gave_up;
        Some(note)
    }

    /// Whether the compositor lists a frame of this format and layout for this surface.
    pub fn feedback_accepts(&self, fourcc: u32, modifier: u64) -> bool {
        dmabuf_feedback::lists(&self.last_tranches, fourcc, modifier)
    }

    pub fn hide(&mut self) {
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self.release_all();
    }

    pub fn release_all(&mut self) {
        self.pending_buffers.clear();
        self.pending_slot = None;
        self.accepted_dmabuf_layouts.clear();
        for (_, buf) in self.cached_buffers.drain() {
            buf.destroy();
        }
        for dead in self.holds.release_all() {
            dead.destroy();
        }
    }
}

impl Drop for OwnSurface {
    fn drop(&mut self) {
        self.release_all();
        self.pending_feedback.clear();
        if let Some((_, acq, rel)) = self.sync_timelines.take() {
            acq.destroy();
            rel.destroy();
        }
        if let Some(ss) = self.syncobj_surface.take() {
            ss.destroy();
        }
        if let Some(d) = self.hdr_desc.take() {
            d.destroy();
        }
        if let Some(f) = self.dmabuf_feedback.take() {
            f.destroy();
        }
        if let Some(c) = self.colour_surface.take() {
            c.destroy();
        }
        if let Some(t) = self.tearing.take() {
            t.destroy();
        }
        if let Some(ct) = self.content_type.take() {
            ct.destroy();
        }
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

fn create_dmabuf_buffer<D>(
    dmabuf: &ZwpLinuxDmabufV1,
    file: &std::os::fd::OwnedFd,
    d: Descriptor,
    crop: Option<Crop>,
    tag: BufferParamTag,
    use_immed: bool,
    qh: &QueueHandle<D>,
) -> Result<Option<WlBuffer>, &'static str>
where
    D: Dispatch<ZwpLinuxBufferParamsV1, BufferParamTag> + Dispatch<WlBuffer, PictureTag> + 'static,
{
    let params = dmabuf.create_params(qh, tag);
    let (offset, width, height) = if let Some(c) = crop
        && let Some(bpp) = pixel_bytes(d.format.fourcc)
    {
        let off = u32::try_from(d.offset)
            .ok()
            .and_then(|base| base.checked_add((c.y as u32).checked_mul(d.stride)?))
            .and_then(|o| o.checked_add((c.x as u32).checked_mul(bpp)?))
            .ok_or("crop offset overflow")?;
        (off, c.width, c.height)
    } else {
        (u32::try_from(d.offset).map_err(|_| "offset too large")?, d.width as i32, d.height as i32)
    };
    let mod_hi = (d.format.modifier >> 32) as u32;
    let mod_lo = d.format.modifier as u32;
    params.add(file.as_fd(), 0, offset, d.stride, mod_hi, mod_lo);
    let format = opaque_twin(d.format.fourcc);
    let flags = zwp_linux_buffer_params_v1::Flags::empty();
    if use_immed {
        let buf = params.create_immed(width, height, format, flags, qh, PictureTag);
        params.destroy();
        Ok(Some(buf))
    } else {
        // Async non-fatal `create` so compositor refusal emits `Event::Failed` instead of protocol error 7.
        params.create(width, height, format, flags);
        Ok(None)
    }
}

fn create_shm_slot_buffer<D>(
    shm: &WlShm,
    file: &std::os::fd::OwnedFd,
    d: Descriptor,
    crop: Option<Crop>,
    qh: &QueueHandle<D>,
) -> Result<WlBuffer, &'static str>
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, PictureTag> + 'static,
{
    let file_size = rustix::fs::fstat(file).map_err(|_| "fstat failed")?.st_size as u64;
    let (offset, width, height) = if let Some(c) = crop
        && let Some(bpp) = pixel_bytes(d.format.fourcc)
    {
        let off = u32::try_from(d.offset)
            .ok()
            .and_then(|base| base.checked_add((c.y as u32).checked_mul(d.stride)?))
            .and_then(|o| o.checked_add((c.x as u32).checked_mul(bpp)?))
            .ok_or("crop offset overflow")?;
        (off, c.width, c.height)
    } else {
        (u32::try_from(d.offset).map_err(|_| "offset too large")?, d.width as i32, d.height as i32)
    };
    let (pool_size, off, stride, fmt) =
        shm_layout(d.format.fourcc, file_size, (offset, d.stride), (width, height))?;
    let pool = shm.create_pool(file.as_fd(), pool_size, qh, ());
    let buf = pool.create_buffer(off, width, height, stride, fmt, qh, PictureTag);
    pool.destroy();
    Ok(buf)
}
