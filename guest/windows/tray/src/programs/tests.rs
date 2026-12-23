use super::*;

#[test]
fn an_engine_instance_names_its_process_adapter_and_kind() {
    let engine = parse_engine("pid_1234_luid_0x00000000_0x0000D1A3_phys_0_eng_0_engtype_3D").unwrap();
    assert_eq!(engine, Engine { pid: 1234, luid: (0, 0xd1a3), kind: "3D".into() });
    let copy = parse_engine("pid_8_luid_0x00000001_0x00012345_phys_0_eng_5_engtype_VideoEncode").unwrap();
    assert_eq!((copy.luid, copy.kind.as_str()), ((1, 0x12345), "VideoEncode"));
    assert_eq!(parse_engine("luid_0x0_0x1_engtype_3D"), None);
    assert_eq!(parse_engine("pid_x_luid_0x0_0x1_engtype_3D"), None);
}

#[test]
fn only_an_explicit_off_keeps_the_copy() {
    assert!(keeps_window_copy("SwapEffectUpgradeEnable=0;GpuPreference=2;"));
    assert!(!keeps_window_copy("SwapEffectUpgradeEnable=1;"));
    assert!(!keeps_window_copy("GpuPreference=2;"));
    assert!(!keeps_window_copy(""));
}

fn program(adapters: &[&str], keeps_copy: bool) -> Program {
    Program {
        pid: 1,
        title: "Game".into(),
        exe: "game.exe".into(),
        adapters: adapters.iter().map(|a| (*a).to_owned()).collect(),
        keeps_copy,
    }
}

#[test]
fn software_and_kept_copies_are_flagged_and_nothing_else() {
    let software = verdict(&program(&["Microsoft Basic Render Driver"], false));
    assert_eq!(software.label.text, "Software rendering");
    assert!(software.setting);
    assert_eq!(verdict(&program(&["NVIDIA GeForce RTX 5090"], true)).label.text, "Window copy kept");
    let mixed = verdict(&program(&["AMD Radeon 780M", "Microsoft Basic Render Driver"], false));
    assert_eq!(
        (mixed.label.text.as_str(), mixed.label.tone, mixed.setting),
        ("On the card", Tone::Good, false)
    );
    let mixed_copy = verdict(&program(&["AMD Radeon 780M", "Microsoft Basic Render Driver"], true));
    assert_eq!(
        (mixed_copy.label.text.as_str(), mixed_copy.label.tone, mixed_copy.setting),
        ("Window copy kept", Tone::Warning, true)
    );
    let fine = verdict(&program(&["NVIDIA GeForce RTX 5090"], false));
    assert_eq!((fine.label.text.as_str(), fine.label.tone, fine.why), ("On the card", Tone::Good, None));
    assert_eq!(verdict(&program(&[], false)).label.tone, Tone::Off);
}

#[test]
fn normalize_adapters_drops_basic_render_beside_a_real_gpu() {
    let mixed =
        vec!["Microsoft Basic Render Driver".into(), "AMD Radeon 780M".into(), "AMD Radeon 780M".into()];
    assert_eq!(normalize_adapters(mixed), vec!["AMD Radeon 780M"]);
    assert_eq!(
        normalize_adapters(vec![
            "Microsoft Basic Render Driver".into(),
            "Microsoft Basic Render Driver".into(),
        ]),
        vec!["Microsoft Basic Render Driver"]
    );
    assert_eq!(normalize_adapters(Vec::new()), Vec::<String>::new());
}

#[test]
fn flagged_programs_come_first() {
    let mut list = vec![
        program(&[], false),
        program(&["NVIDIA"], false),
        program(&["Microsoft Basic Render Driver"], false),
    ];
    list[0].title = "a".into();
    list[1].title = "b".into();
    list[2].title = "c".into();
    sort(&mut list);
    let titles: Vec<&str> = list.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, ["c", "b", "a"]);
}
