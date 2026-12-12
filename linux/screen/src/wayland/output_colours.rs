//! Pure Wayland HDR colour-management readout (`wp_color_manager_v1`) and HDR image description
//! creation with explicit luminance matching (PQ + BT.2020 + output peak/reference white).

use guesthouse_app_core::display::ScreenHdr;
use std::collections::{HashMap, HashSet};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::{Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_manager_v1::{self, Feature, Primaries, RenderIntent, TransferFunction, WpColorManagerV1},
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};

/// Minimum PQ peak nits above which an output is considered to be showing HDR.
const HDR_MIN_PEAK_NITS: u32 = 300;
/// Fallback mastering peak when the compositor reports none.
const DEFAULT_HDR_PEAK_NITS: u32 = 1000;
/// ST2084 PQ container peak luminance in cd/m^2 (`wp_color_management_v1` `set_luminances`).
const PQ_PEAK_NITS: u32 = 10_000;
/// Default SDR reference white in HDR mode.
const DEFAULT_REF_WHITE_NITS: u32 = 203;
/// `wp_color_management_v1` minimum luminance is encoded in units of 0.0001 cd/m^2.
const MIN_LUM_UNITS: u32 = 50; // 0.005 nits

#[derive(Debug, Clone, Default)]
pub struct OutputColourState {
    pub transfer: Option<TransferFunction>,
    pub primaries: Option<Primaries>,
    pub max_lum: u32,
    pub min_lum: u32,
    pub ref_lum: u32,
    pub ready: bool,
}

impl OutputColourState {
    pub fn shows_hdr(&self) -> bool {
        if !self.ready {
            return false;
        }
        matches!(self.transfer, Some(TransferFunction::St2084Pq | TransferFunction::ExtLinear))
            || self.max_lum >= HDR_MIN_PEAK_NITS
    }

    pub fn peak_nits(&self) -> Option<u32> {
        (self.ready && self.max_lum > 0).then_some(self.max_lum)
    }
}

/// Pure-logic HDR verdict across outputs (returns `Shows` if any ready output shows HDR,
/// `Cannot` if at least one output is ready and none show HDR, `CantTell` if none are ready).
pub fn hdr_verdict(states: &[OutputColourState]) -> ScreenHdr {
    let any_ready = states.iter().any(|s| s.ready);
    if !any_ready {
        return ScreenHdr::CantTell;
    }
    if states.iter().any(OutputColourState::shows_hdr) { ScreenHdr::Shows } else { ScreenHdr::Cannot }
}

/// Chooses the peak luminance (in nits) to offer the guest when HDR is active.
pub fn preferred_peak(
    states: &[OutputColourState],
    active_output: Option<u32>,
    by_id: &HashMap<u32, OutputColourState>,
) -> u32 {
    if let Some(id) = active_output
        && let Some(st) = by_id.get(&id)
        && let Some(peak) = st.peak_nits()
    {
        return peak;
    }
    states.iter().filter_map(OutputColourState::peak_nits).max().unwrap_or(DEFAULT_HDR_PEAK_NITS)
}

/// The peak the HDR description names for the picture.
///
/// PQ's own range ends at 10 000 cd/m², and the protocol has a compositor ignore this number for PQ. Hyprland
/// takes it as the picture's peak all the same, and with 10 000 it tone-maps the whole picture down to the
/// screen: white at half its level, the guest's brightness setting nearly without effect. So it's the screen's
/// own peak. Hyprland multiplies it by the screen's reference white over the picture's before it compares the
/// two peaks, so a screen with the higher reference white gets the number scaled back the other way.
pub fn described_peak(screen_peak: u32, picture_ref: u32, screen_ref: Option<u32>) -> u32 {
    let peak = match screen_ref {
        Some(screen_ref) if screen_ref > picture_ref => {
            u32::try_from(u64::from(screen_peak) * u64::from(picture_ref) / u64::from(screen_ref))
                .unwrap_or(screen_peak)
        }
        _ => screen_peak,
    };
    peak.clamp(picture_ref, PQ_PEAK_NITS)
}

/// Tracks `wp_color_manager_v1` capabilities and per-output colour descriptions.
#[derive(Default)]
pub struct ColourTracker {
    pub manager: Option<WpColorManagerV1>,
    pub features: HashSet<Feature>,
    pub transfers: HashSet<TransferFunction>,
    pub primaries: HashSet<Primaries>,
    pub intents: HashSet<RenderIntent>,
    pub outputs: HashMap<u32, OutputColourState>,
    pub bindings: HashMap<u32, WpColorManagementOutputV1>,
    pub pending_info: HashMap<u32, OutputColourState>,
}

impl ColourTracker {
    pub fn set_manager(&mut self, manager: WpColorManagerV1) {
        self.manager = Some(manager);
    }

    pub fn on_manager_event(&mut self, event: wp_color_manager_v1::Event) {
        match event {
            wp_color_manager_v1::Event::SupportedFeature { feature: WEnum::Value(f) } => {
                self.features.insert(f);
            }
            wp_color_manager_v1::Event::SupportedTfNamed { tf: WEnum::Value(tf) } => {
                self.transfers.insert(tf);
            }
            wp_color_manager_v1::Event::SupportedPrimariesNamed { primaries: WEnum::Value(p) } => {
                self.primaries.insert(p);
            }
            wp_color_manager_v1::Event::SupportedIntent { render_intent: WEnum::Value(i) } => {
                self.intents.insert(i);
            }
            _ => {}
        }
    }

    pub fn can_describe_hdr(&self) -> bool {
        self.manager.is_some()
            && self.features.contains(&Feature::Parametric)
            && self.transfers.contains(&TransferFunction::St2084Pq)
            && self.primaries.contains(&Primaries::Bt2020)
    }

    pub fn watch_output<D>(&mut self, output: &WlOutput, qh: &QueueHandle<D>)
    where
        D: Dispatch<WpColorManagementOutputV1, u32>
            + Dispatch<WpImageDescriptionV1, OutputDescTag>
            + Dispatch<WpImageDescriptionInfoV1, u32>
            + 'static,
    {
        let Some(mgr) = &self.manager else { return };
        let out_id = output.id().protocol_id();
        if self.bindings.contains_key(&out_id) {
            return;
        }
        let cm_out = mgr.get_output(output, qh, out_id);
        let desc = cm_out.get_image_description(qh, OutputDescTag::Output(out_id));
        let _ = desc;
        self.bindings.insert(out_id, cm_out);
    }

    pub fn on_output_changed<D>(&mut self, out_id: u32, qh: &QueueHandle<D>)
    where
        D: Dispatch<WpImageDescriptionV1, OutputDescTag> + 'static,
    {
        if let Some(cm_out) = self.bindings.get(&out_id) {
            let _ = cm_out.get_image_description(qh, OutputDescTag::Output(out_id));
        }
    }

    pub fn remove_output(&mut self, out_id: u32) {
        if let Some(cm_out) = self.bindings.remove(&out_id) {
            cm_out.destroy();
        }
        self.outputs.remove(&out_id);
        self.pending_info.remove(&out_id);
    }

    pub fn on_info_event(&mut self, out_id: u32, event: wp_image_description_info_v1::Event) -> bool {
        let entry = self.pending_info.entry(out_id).or_default();
        match event {
            wp_image_description_info_v1::Event::TfNamed { tf: WEnum::Value(tf) } => {
                entry.transfer = Some(tf);
            }
            wp_image_description_info_v1::Event::PrimariesNamed { primaries: WEnum::Value(p) } => {
                entry.primaries = Some(p);
            }
            wp_image_description_info_v1::Event::Luminances { min_lum, max_lum, reference_lum } => {
                entry.min_lum = min_lum;
                entry.max_lum = max_lum;
                entry.ref_lum = reference_lum;
            }
            wp_image_description_info_v1::Event::TargetMaxCll { max_cll } if entry.max_lum == 0 => {
                entry.max_lum = max_cll;
            }
            wp_image_description_info_v1::Event::Done => {
                let mut done = self.pending_info.remove(&out_id).unwrap_or_default();
                done.ready = true;
                self.outputs.insert(out_id, done);
                return true;
            }
            _ => {}
        }
        false
    }

    pub fn hdr_answer(&self) -> ScreenHdr {
        let all: Vec<OutputColourState> = self.outputs.values().cloned().collect();
        hdr_verdict(&all)
    }

    pub fn peak_nits_for(&self, active_output: Option<u32>) -> u32 {
        let all: Vec<OutputColourState> = self.outputs.values().cloned().collect();
        preferred_peak(&all, active_output, &self.outputs)
    }

    /// The reference white the compositor gives for this output, if it gave one.
    pub fn screen_ref_for(&self, active_output: Option<u32>) -> Option<u32> {
        self.outputs.get(&active_output?).map(|st| st.ref_lum).filter(|&nits| nits >= 80)
    }

    pub fn ref_white_for(&self, active_output: Option<u32>, guest_sdr_nits: Option<u32>) -> u32 {
        if let Some(nits) = guest_sdr_nits.filter(|&n| (80..=500).contains(&n)) {
            return nits;
        }
        if let Some(id) = active_output
            && let Some(st) = self.outputs.get(&id)
            && st.ref_lum >= 80
        {
            return st.ref_lum;
        }
        DEFAULT_REF_WHITE_NITS
    }

    /// Creates a parametric HDR10 (PQ + BT.2020) `WpImageDescriptionV1` with explicit luminance matching.
    pub fn create_hdr_description<D>(
        &self,
        peak_nits: u32,
        ref_white_nits: u32,
        screen_ref_nits: Option<u32>,
        qh: &QueueHandle<D>,
        tag: OutputDescTag,
    ) -> Option<WpImageDescriptionV1>
    where
        D: Dispatch<WpImageDescriptionCreatorParamsV1, ()>
            + Dispatch<WpImageDescriptionV1, OutputDescTag>
            + 'static,
    {
        if !self.can_describe_hdr() {
            return None;
        }
        let mgr = self.manager.as_ref()?;
        let creator = mgr.create_parametric_creator(qh, ());
        creator.set_tf_named(TransferFunction::St2084Pq);
        creator.set_primaries_named(Primaries::Bt2020);
        let max_lum = peak_nits.max(HDR_MIN_PEAK_NITS);
        let ref_lum = ref_white_nits.clamp(80, PQ_PEAK_NITS);
        if self.features.contains(&Feature::SetLuminances) {
            creator.set_luminances(MIN_LUM_UNITS, described_peak(max_lum, ref_lum, screen_ref_nits), ref_lum);
        }
        if self.features.contains(&Feature::SetMasteringDisplayPrimaries) {
            creator.set_mastering_luminance(MIN_LUM_UNITS, max_lum);
        }
        Some(creator.create(qh, tag))
    }
}

/// Tag distinguishing output inspection descriptions from surface HDR image descriptions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputDescTag {
    Output(u32),
    SurfaceHdr(u32),
}

pub fn handle_desc_event<D>(
    desc: &WpImageDescriptionV1,
    event: wp_image_description_v1::Event,
    tag: OutputDescTag,
    qh: &QueueHandle<D>,
) -> Option<(u32, bool)>
where
    D: Dispatch<WpImageDescriptionInfoV1, u32> + 'static,
{
    match (tag, event) {
        (
            OutputDescTag::Output(out_id),
            wp_image_description_v1::Event::Ready { .. } | wp_image_description_v1::Event::Ready2 { .. },
        ) => {
            let _ = desc.get_information(qh, out_id);
            desc.destroy();
            None
        }
        (OutputDescTag::Output(_), wp_image_description_v1::Event::Failed { .. }) => {
            desc.destroy();
            None
        }
        (
            OutputDescTag::SurfaceHdr(key),
            wp_image_description_v1::Event::Ready { .. } | wp_image_description_v1::Event::Ready2 { .. },
        ) => Some((key, true)),
        (OutputDescTag::SurfaceHdr(key), wp_image_description_v1::Event::Failed { .. }) => Some((key, false)),
        _ => None,
    }
}

pub fn handle_cm_output_event<D>(
    tracker: &mut ColourTracker,
    out_id: u32,
    event: wp_color_management_output_v1::Event,
    qh: &QueueHandle<D>,
) where
    D: Dispatch<WpImageDescriptionV1, OutputDescTag> + 'static,
{
    if let wp_color_management_output_v1::Event::ImageDescriptionChanged = event {
        tracker.on_output_changed(out_id, qh);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_verdict_distinguishes_ready_pq_sdr_and_unknown() {
        assert_eq!(hdr_verdict(&[]), ScreenHdr::CantTell);
        let unready = OutputColourState { ready: false, max_lum: 1000, ..Default::default() };
        assert_eq!(hdr_verdict(&[unready]), ScreenHdr::CantTell);
        let sdr = OutputColourState {
            ready: true,
            transfer: Some(TransferFunction::Gamma22),
            max_lum: 200,
            ..Default::default()
        };
        assert_eq!(hdr_verdict(std::slice::from_ref(&sdr)), ScreenHdr::Cannot);
        let hdr = OutputColourState {
            ready: true,
            transfer: Some(TransferFunction::St2084Pq),
            max_lum: 1000,
            ..Default::default()
        };
        assert_eq!(hdr_verdict(&[sdr, hdr]), ScreenHdr::Shows);
    }

    #[test]
    fn the_described_peak_is_the_screens_and_never_reads_as_above_it() {
        // Not PQ's 10 000: a compositor that believes it tone-maps the whole picture.
        assert_eq!(described_peak(508, 240, None), 508);
        assert_eq!(described_peak(508, 240, Some(203)), 508);
        // Hyprland compares peak * screen_ref / picture_ref with the screen's peak.
        for (picture_ref, screen_ref) in [(80, 203), (203, 250), (240, 250), (464, 203)] {
            let peak = described_peak(508, picture_ref, Some(screen_ref));
            assert!(
                u64::from(peak) * u64::from(screen_ref) / u64::from(picture_ref) <= 508,
                "{picture_ref} {screen_ref}"
            );
            assert!(peak >= picture_ref);
        }
        assert_eq!(described_peak(300, 400, Some(203)), 400);
    }

    #[test]
    fn preferred_peak_prefers_active_output_else_max() {
        let mut by_id = HashMap::new();
        let a = OutputColourState { ready: true, max_lum: 400, ..Default::default() };
        let b = OutputColourState { ready: true, max_lum: 1000, ..Default::default() };
        by_id.insert(1, a.clone());
        by_id.insert(2, b.clone());
        assert_eq!(preferred_peak(&[a.clone(), b.clone()], Some(1), &by_id), 400);
        assert_eq!(preferred_peak(&[a, b], None, &by_id), 1000);
    }
}
