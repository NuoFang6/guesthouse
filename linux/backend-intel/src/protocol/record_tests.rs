use super::*;
use crate::protocol::bytes::word;

pub fn facts() -> RecordFacts {
    RecordFacts {
        platform: Platform {
            product_family: 1275,
            render_core: 0x0C09,
            display_core: 0x0C09,
            device_id: 0x64A0,
            revision: 4,
            gt_type: 18,
            render_ip: IpWord::new(20, 4, 4),
            ..Platform::default()
        },
        gt: GtSystem {
            eu_count: 64,
            thread_count: 512,
            dual_subslice_count: 8,
            threads_per_eu: 8,
            engine_maxima: EngineMaxima { render: 1, compute: 2, video: 2, video_enhance: 2, copy: 1 },
            ..GtSystem::default()
        },
        timestamp_hz: 19_200_000,
        adapter_name: "Intel GPU 0x64a0".to_owned(),
        render_mhz: (400, 2050),
        memory: Memory { system_shared: 16 << 30, ..Memory::default() },
        local_memory: false,
        urb: Urb::default(),
        cores: (0..8).map(|index| Core { slice: 0, index, eu_count: 8, eu_mask: 0xFF }).collect(),
        compute_engines: 1,
        copy_engine: true,
        video_engines: 0b11,
        video_enhance_engines: 0b11,
        address_bits: 48,
        xe2_tiling: true,
        media_ip: Some(IpWord::new(20, 0, 0)),
        subsystem: (0, 0),
        pci_class: 0x03_0000,
        hwconfig: Vec::new(),
        local_memory_small_pages: false,
        render_cache_keyed: false,
        compressed_card: false,
    }
}

pub(super) fn query(size: usize, data: &[u8]) -> VendorQuery<'_> {
    VendorQuery { kind: QUERY_TYPE, size, data, process_is_32_bit: false, program: "" }
}

#[test]
fn the_record_is_one_size_and_names_the_platform_the_guest_picks_its_module_by() {
    let record = build(&facts());
    assert_eq!(record.len(), RECORD_SIZE);
    assert_eq!(dword(&record, at::PRODUCT_FAMILY), Some(1275));
    assert_eq!(dword(&record, at::RENDER_CORE), Some(0x0C09));
    assert_eq!(word(&record, at::DEVICE_ID), Some(0x64A0));
    assert_eq!(word(&record, at::REVISION), Some(4));
    assert_eq!(dword(&record, at::GT_TYPE), Some(0), "GTTYPE_GT1, as the kernel driver gives it");
}

#[test]
fn ip_versions_pack_as_architecture_release_and_revision() {
    assert_eq!(IpWord::new(20, 4, 4).0, 20 << 22 | 4 << 14 | 4);
    assert_eq!(IpWord::new(20, 4, 0x41).0 & 0x3F, 1, "the revision has six bits");
    let record = build(&facts());
    assert_eq!(dword(&record, at::RENDER_IP), Some(IpWord::new(20, 4, 4).0));
}

#[test]
fn the_record_says_virtual_machine_and_not_secure() {
    let record = build(&facts());
    assert_eq!(record[at::FROM_VIRTUAL_MACHINE], 1);
    assert_eq!(record[at::SECURE_VIRTUAL_MACHINE], 0);
}

#[test]
fn the_video_engines_are_in_both_copies_of_their_blocks() {
    let record = build(&facts());
    for block in at::VDBOX_INFO.into_iter().chain(at::VEBOX_INFO) {
        assert_eq!(dword(&record, block), Some(0b11), "{block:#x}");
    }
    assert_eq!(dword(&record, 0x2340), Some(2), "NumberOfVDBoxEnabled");
    assert_eq!(dword(&record, 0x235C), Some(2), "NumberOfVEBoxEnabled");
    assert_eq!((record[0x2344], record[0x2360]), (1, 1), "both valid");
}

#[test]
fn the_3d_stages_threads_go_where_gt_system_info_has_them() {
    let threads =
        StageThreads { vertex: 546, hull: 336, domain: 546, geometry: 312, pixel: 96, vertex_pocs: 0 };
    let mut facts = facts();
    facts.gt.stage_threads = threads;
    let record = build(&facts);
    let read: Vec<u32> = (0..6).map(|at| dword(&record, 0xB78 + at * 4).unwrap()).collect();
    assert_eq!(read, [546, 336, 546, 312, 96, 0]);
}

#[test]
fn the_kernel_driver_runs_from_the_driver_store_and_says_nothing_else() {
    let record = build(&facts());
    assert_eq!(dword(&record, at::KERNEL_DRIVER_CAPS), Some(1 << 10));
}

#[test]
fn compression_is_off_whatever_else_is_on() {
    let record = build(&facts());
    for feature in features::COMPRESSION {
        assert!(!features::is_set(&record, feature), "{}", feature.name);
    }
    assert!(!summary(&record).compression);
}

#[test]
fn direct3d_11_sees_every_pipeline_level_from_10_0_to_12_1_with_no_gap() {
    let record = build(&facts());
    assert_eq!(record[0x305] & 0x1B, 0x1B, "10_0, 10_1, 11_0 and 11_1");
    assert!(features::is_set(&record, features::WDDM2_GPU_MMU), "12_0 and 12_1");
}

#[test]
fn the_memory_model_is_the_cores() {
    let record = build(&facts());
    for feature in [features::PPGTT, features::WDDM2_GPU_MMU, features::WDDM2_64KB_PAGES] {
        assert!(features::is_set(&record, feature), "{}", feature.name);
    }
    for feature in [features::SVM, features::WDDM2_SVM, features::LOCAL_MEMORY, features::TILE_Y] {
        assert!(!features::is_set(&record, feature), "{}", feature.name);
    }
    let discrete = build(&RecordFacts { local_memory: true, ..facts() });
    assert!(features::is_set(&discrete, features::LOCAL_MEMORY));
}

#[test]
fn xe2_tiling_is_said_only_of_a_card_that_has_it() {
    let older = build(&RecordFacts { xe2_tiling: false, ..facts() });
    assert!(!features::is_set(&older, features::XE2_TILING));
    assert!(!features::is_set(&older, features::TILE_Y), "nor the tiling before it");
}

#[test]
fn hardware_scheduling_engines_and_preemption_are_set_for_a_card_with_them() {
    let record = build(&facts());
    for feature in [
        features::HW_SCHEDULING,
        features::XE2_TILING,
        features::WALKER_MTP,
        features::CCS_RING,
        features::CCS_NODE,
        features::BLITTER_RING,
        features::GPGPU_MID_BATCH_PREEMPT,
        features::GPGPU_THREAD_GROUP_PREEMPT,
        features::GPGPU_MID_THREAD_PREEMPT,
    ] {
        assert!(features::is_set(&record, feature), "{}", feature.name);
    }
    for feature in [features::CCS_MULTI_INSTANCE, features::PML5] {
        assert!(!features::is_set(&record, feature), "{}", feature.name);
    }
    assert_eq!(dword(&record, at::COMPUTE_ENGINE_MASK), Some(1));
    assert_eq!(dword(&record, at::COMPUTE_ENGINE_COUNT), Some(1));
    assert_eq!(record[at::COMPUTE_ENGINES_VALID], 1);
}

#[test]
fn the_engine_flags_follow_the_engines_the_card_has() {
    let bare = build(&RecordFacts { compute_engines: 0, copy_engine: false, ..facts() });
    for feature in [features::CCS_RING, features::BLITTER_RING, features::WALKER_MTP] {
        assert!(!features::is_set(&bare, feature), "{}", feature.name);
    }
    assert_eq!(bare[at::COMPUTE_ENGINES_VALID], 0);
    let two = build(&RecordFacts { compute_engines: 2, ..facts() });
    assert!(features::is_set(&two, features::CCS_MULTI_INSTANCE));
    assert_eq!(dword(&two, at::COMPUTE_ENGINE_MASK), Some(0b11));
}

#[test]
fn five_level_page_tables_need_the_address_bits() {
    let wide = build(&RecordFacts { address_bits: 57, ..facts() });
    assert!(features::is_set(&wide, features::PML5));
}

#[test]
fn direct3d_11_reads_tiled_resources_from_the_top_of_dword_0x4a8() {
    let record = build(&facts());
    assert_eq!(features::workaround(&record, 535), Some(1));
    assert_eq!(record[0x4AB], 0x10);
    assert_ne!(dword(&record, 0x4A8).unwrap() & 0xF000_0000, 0);
    assert_eq!(features::workaround(&record, 534), Some(0));
}

/// The table Intel's kernel driver gives an Arc B580, as `entry:value` with the value in hex,
/// on a guest whose feature table is a real card's.
pub(super) const B580_REAL_CARD: &str = "\
    0:1 91:1 427:1 535:1 705:1 830:1 876:1 925:1 926:1 957:1 968:1 982:1 984:1 1002:1 1093:1 \
    1234:1 1249:1 1261:1 1316:1 1385:1 1398:1 1401:1 1402:1 1403:1 1405:1 1407:1 1408:1 1410:1 \
    1413:1 1414:1 1432:1 1433:1 1468:1 1527:1 1528:1 2159:8 2163:2 2287:1 2350:8 2368:8 2411:8 \
    2414:8 2456:8 2457:1 2479:8 2480:8 2500:8 2523:8 2525:4 2532:2 2533:2 2534:2 2535:1 2540:2 \
    2541:2 2542:4 2543:4 2544:2 2554:2 2559:2 2563:2 2569:2 2571:8 2572:8 2574:8 2581:2 2588:8 \
    2595:2 2596:2 2607:2 2613:2 2627:4 2628:2 2631:2 2632:2 2635:2 2644:2 2648:4 2650:2 2651:8 \
    2654:4 2655:4 2661:2 2662:2 2663:2 2665:2 2667:2 2668:2 2669:2 2671:2 2672:4 2676:2 2678:6 \
    2681:4 2682:2 2683:2 2687:2 2690:4 2695:2 2697:2 2698:2 2699:4 2705:4 2709:8 2710:2 2711:4 \
    2714:2 2719:2 2721:2 2722:6 2725:2 2734:2 2735:2 2740:8 2741:4 2742:8 2743:8 2744:2 2747:2 \
    2750:8 2752:2 2754:8 2756:2 2759:8 2760:2 2763:2 2765:2 2770:2 2774:8 2775:2 2776:4 2777:2 \
    2781:2 2782:2 2783:2 2784:2 2787:8 2789:2 2791:8 2792:2 2794:2 2795:2 2796:8 2799:8 2802:2 \
    2803:2 2807:2 2811:2 2815:4 2822:8 2827:2 2834:2 2835:1 2836:1 2838:1 2839:1 2847:1 2851:2 \
    2854:2 2860:2 2864:1 2865:1 2866:8 2867:2 2869:2 2871:2 2874:6 2876:2 2877:2 2878:2 2882:4 \
    2883:2 2888:2 2893:2 2896:8 2913:2 2920:2 2922:4 2924:8 2925:2 2927:2 2928:8 2930:8 2935:6 \
    2943:6 2948:4 2949:2 2950:8 2964:2 3024:1 3039:3 3040:5 3041:9";
// What Intel's kernel driver gives the other cards in the tests below for the same inputs,
// with the feature table this record carries (the newest Direct3D 11 interface version alone).
// Lunar Lake's and Panther Lake's entry 2849 and Alchemist's 2835 go with feature bits of their
// tables.
