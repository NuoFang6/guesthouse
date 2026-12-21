use crate::card::CardFacts;
use crate::generation::Generation;
use crate::hwconfig::{self, Hwconfig};
use crate::protocol::record::{
    EngineMaxima, GtSystem, IpWord, Memory, Platform, RecordFacts, StageThreads, Urb, UrbEntries,
};
use crate::protocol::shape;
use crate::xe_query::{Engine, Gt};
use crate::{Keying, adapter_name};

pub(crate) fn record_facts(
    card: &CardFacts,
    generation: &Generation,
    shared: u64,
    render_keying: Keying,
    compressed_card: bool,
) -> RecordFacts {
    let ip = |gt: Option<&Gt>| {
        gt.map_or(IpWord::default(), |gt| IpWord::new(gt.ip.major, gt.ip.minor, gt.ip.revision))
    };
    let config = |key| card.hwconfig.value(key).unwrap_or(0);
    let threads_per_eu =
        card.hwconfig.value(hwconfig::NUM_THREADS_PER_EU).unwrap_or(generation.threads_per_eu);
    let most_dual_subslices = card.hwconfig.most_cores().unwrap_or(0);
    // The counts are of the cores the slice arrays can hold, so the arrays and the counts agree.
    let cores = shape::representable(&card.cores(), config(hwconfig::MAX_SLICES_SUPPORTED));
    let (eus, dual_subslices, slices) = if cores.is_empty() {
        (card.eu_count(), card.dual_subslices(), card.slices().unwrap_or(0))
    } else {
        let eus = cores.iter().fold(0u32, |sum, core| sum.saturating_add(core.eu_count));
        (eus, cores.len() as u32, shape::slices_in(&cores))
    };
    RecordFacts {
        platform: Platform {
            product_family: generation.product_family,
            pch_family: generation.pch_family,
            display_core: generation.display_core,
            render_core: generation.render_core,
            platform_type: generation.platform_type,
            device_id: card.pci.device,
            revision: card.pci.revision.into(),
            gt_type: generation.gt_type,
            render_ip: ip(card.main_gt()),
        },
        gt: GtSystem {
            eu_count: eus,
            thread_count: eus.saturating_mul(threads_per_eu),
            slice_count: slices,
            subslice_count: dual_subslices,
            dual_subslice_count: dual_subslices,
            max_eu_per_subslice: card.hwconfig.most_eus_per_core().unwrap_or(0),
            max_slices: config(hwconfig::MAX_SLICES_SUPPORTED),
            max_subslices: most_dual_subslices,
            max_dual_subslices: most_dual_subslices,
            threads_per_eu,
            stage_threads: StageThreads {
                vertex: config(hwconfig::TOTAL_VS_THREADS),
                hull: config(hwconfig::TOTAL_HS_THREADS),
                domain: config(hwconfig::TOTAL_DS_THREADS),
                geometry: config(hwconfig::TOTAL_GS_THREADS),
                pixel: config(hwconfig::TOTAL_PS_THREADS),
                vertex_pocs: config(hwconfig::TOTAL_VS_THREADS_POCS),
            },
            // The hwconfig's most, or what the xe driver lists where the table doesn't say.
            engine_maxima: {
                let most = |key, class| card.hwconfig.value(key).unwrap_or_else(|| card.engines_of(class));
                EngineMaxima {
                    render: most(hwconfig::MAX_RCS, Engine::RENDER),
                    compute: most(hwconfig::MAX_CCS, Engine::COMPUTE),
                    video: most(hwconfig::MAX_VCS, Engine::VIDEO_DECODE),
                    video_enhance: most(hwconfig::MAX_VECS, Engine::VIDEO_ENHANCE),
                    copy: most(hwconfig::MAX_COPY_CS, Engine::COPY),
                }
            },
        },
        timestamp_hz: card.main_gt().map_or(0, |gt| gt.reference_clock),
        adapter_name: adapter_name(card),
        render_mhz: (card.frequencies.lowest.unwrap_or(0), card.frequencies.highest.unwrap_or(0)),
        memory: Memory { dedicated: card.card_memory(), system_shared: shared, system_video: 0 },
        local_memory: card.config.has_vram(),
        urb: urb(&card.hwconfig, generation, slices),
        cores,
        compute_engines: card.engines_of(Engine::COMPUTE),
        copy_engine: card.engines_of(Engine::COPY) > 0,
        video_engines: card.instance_mask(Engine::VIDEO_DECODE),
        video_enhance_engines: card.instance_mask(Engine::VIDEO_ENHANCE),
        address_bits: card.config.va_bits,
        xe2_tiling: generation.xe2_tiling,
        media_ip: card.media_gt().map(|gt| ip(Some(gt))),
        subsystem: (card.pci.subsystem_vendor, card.pci.subsystem_device),
        pci_class: card.pci.class,
        hwconfig: card
            .hwconfig
            .entries
            .iter()
            .filter_map(|entry| Some((entry.key, *entry.values.first()?)))
            .collect(),
        local_memory_small_pages: card.small_pages_on_card(),
        render_cache_keyed: render_keying == Keying::BindingTableAndIndex,
        compressed_card,
    }
}

/// The card's URB from its hwconfig. The size is per slice there and for the whole GPU in the
/// record; a table without it gets the generation's. A stage whose limits the table lacks is left at
/// zero, which gives that stage no entries.
pub(crate) fn urb(config: &Hwconfig, generation: &Generation, slices: u32) -> Urb {
    let value = |key| config.value(key).unwrap_or(0);
    let entries = |min, max| UrbEntries { min: value(min), max: value(max) };
    let per_slice = config.value(hwconfig::URB_SIZE_PER_SLICE_IN_KB).unwrap_or(generation.urb_kb_per_slice);
    Urb {
        size_kb: per_slice.saturating_mul(slices),
        vertex: entries(hwconfig::MIN_VS_URB_ENTRIES, hwconfig::MAX_VS_URB_ENTRIES),
        hull: entries(hwconfig::MIN_HS_URB_ENTRIES, hwconfig::MAX_HS_URB_ENTRIES),
        geometry: entries(hwconfig::MIN_GS_URB_ENTRIES, hwconfig::MAX_GS_URB_ENTRIES),
        domain: entries(hwconfig::MIN_DS_URB_ENTRIES, hwconfig::MAX_DS_URB_ENTRIES),
        task: entries(hwconfig::MIN_TASK_URB_ENTRIES, hwconfig::MAX_TASK_URB_ENTRIES),
        mesh: entries(hwconfig::MIN_MESH_URB_ENTRIES, hwconfig::MAX_MESH_URB_ENTRIES),
        max_starting_address: value(hwconfig::MAX_URB_STARTING_ADDRESS),
    }
}
