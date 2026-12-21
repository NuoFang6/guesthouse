// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
use super::*;

#[test]
fn the_variable_wins_over_the_dylib_beside_and_empty_turns_kosmodrom_off() {
    let beside = || Some(std::path::PathBuf::from("/App/Contents/Helpers/libkosm_host.dylib"));
    assert_eq!(choose(Some("/x/libkosm_host.dylib".into()), beside), Some("/x/libkosm_host.dylib".into()));
    assert_eq!(choose(Some("".into()), beside), None);
    assert_eq!(choose(None, beside), Some("/App/Contents/Helpers/libkosm_host.dylib".into()));
    assert_eq!(choose(None, || None), None);
}

#[test]
fn a_dylib_that_does_not_load_is_not_offered() {
    let why = check(std::ffi::OsStr::new("/nowhere/libkosm_host.dylib")).unwrap_err();
    assert!(why.starts_with("dlopen /nowhere/libkosm_host.dylib"), "{why}");
}

#[test]
fn k_show_routes_storage_and_transfer_to_matching_slots() {
    assert_eq!(show_format(115), Some(u32::from_be_bytes(*b"RGhA")));
    assert_eq!(show_format(80), Some(u32::from_be_bytes(*b"BGRA")));
    assert_eq!(show_format(0), None);
    for fmt in [90, 94] {
        assert_eq!(show_format(fmt), Some(crate::export::FORMAT_BGRA));
        assert_eq!(show_format(fmt | (1 << 31)), Some(crate::export::FORMAT_L10R));
    }
    assert_eq!(show_format(80 | (1 << 31)), None);
}

#[test]
fn config_is_kosm_host_config() {
    // kosm_host.h (ABI 2) on aarch64 and x86_64 macOS: retain_surface at 120 ends what every
    // dylib reads (128 bytes), show at 128 is the display's, display at 136 the rest of it,
    // owned_scanout_flags at 144, show_wait at 152, and hostmem_bytes at 160.
    assert_eq!(std::mem::size_of::<Config>(), 168);
    assert_eq!(std::mem::offset_of!(Config, hostmem_bytes), 160);
    assert_eq!(std::mem::offset_of!(Config, show_wait), 152);
    assert_eq!(std::mem::offset_of!(Config, owned_scanout_flags), 144);
    assert_eq!(std::mem::offset_of!(Config, display), 136);
    assert_eq!(std::mem::size_of::<DisplayEvent>(), 48);
    assert_eq!(std::mem::offset_of!(DisplayEvent, glyph), 40);
    assert_eq!(std::mem::offset_of!(Config, archive_path), 112);
    assert_eq!(std::mem::offset_of!(Config, retain_surface), 120);
    assert_eq!(std::mem::offset_of!(Config, show), 128);
    assert_eq!(std::mem::offset_of!(Config, user), 48);
    assert_eq!(std::mem::size_of::<Stats>(), 15 * 8);
}

#[test]
fn map_callback_handles_region_window_and_region_guest_hostmem_fallback() {
    let memory = guesthouse_helper_mac::ram::for_test(0x1_0000_0000, 2 * HOST_PAGE);
    let hostmem = HostMem::for_test(4 * HOST_PAGE);
    let shared = Box::new(Shared {
        memory: memory.clone(),
        hostmem: Some(hostmem.clone()),
        raise: Arc::new(|| {}),
        export: None,
        gate: Arc::new(Gate::default()),
        taken: Arc::new(Taken::new()),
    });
    let user = &*shared as *const Shared as *mut c_void;

    // REGION_WINDOW maps 16 KiB-aligned slices inside hostmem.
    // SAFETY: `user` points to `shared` for the duration of the calls.
    unsafe {
        let p0 = map(user, 0, 0, REGION_WINDOW, 0, HOST_PAGE);
        let p2 = map(user, 0, 0, REGION_WINDOW, 2 * HOST_PAGE, 2 * HOST_PAGE);
        assert!(!p0.is_null());
        assert!(!p2.is_null());
        assert_eq!(p2 as usize - p0 as usize, (2 * HOST_PAGE) as usize);

        // Reject unaligned, zero-size, out-of-bounds, and overflow REGION_WINDOW requests.
        assert!(map(user, 0, 0, REGION_WINDOW, 0, 0).is_null());
        assert!(map(user, 0, 0, REGION_WINDOW, 4096, HOST_PAGE).is_null());
        assert!(map(user, 0, 0, REGION_WINDOW, 0, 4096).is_null());
        assert!(map(user, 0, 0, REGION_WINDOW, 3 * HOST_PAGE, 2 * HOST_PAGE).is_null());
        assert!(map(user, 0, 0, REGION_WINDOW, u64::MAX - HOST_PAGE + 1, HOST_PAGE).is_null());
        assert!(map(user, 0, 0, 99, 0, HOST_PAGE).is_null());

        // REGION_GUEST resolves guest RAM first, and falls back to hostmem when GPA is set.
        let ram = map(user, 0, 0, REGION_GUEST, 0x1_0000_0000, HOST_PAGE);
        assert!(!ram.is_null());
        assert_ne!(ram, p0);

        let bar_gpa = 0x80_0000_0000;
        assert!(map(user, 0, 0, REGION_GUEST, bar_gpa, HOST_PAGE).is_null());
        hostmem.set_gpa(bar_gpa);
        let via_gpa = map(user, 0, 0, REGION_GUEST, bar_gpa + HOST_PAGE, HOST_PAGE);
        assert_eq!(via_gpa as usize - p0 as usize, HOST_PAGE as usize);
        assert!(map(user, 0, 0, REGION_GUEST, bar_gpa + 3 * HOST_PAGE, 2 * HOST_PAGE).is_null());

        // Unmapping BAR 2 GPA (0) immediately disables the GPA fallback.
        hostmem.set_gpa(0);
        assert!(map(user, 0, 0, REGION_GUEST, bar_gpa, HOST_PAGE).is_null());
    }

    // Without hostmem, REGION_WINDOW returns null.
    let without = Box::new(Shared {
        memory,
        hostmem: None,
        raise: Arc::new(|| {}),
        export: None,
        gate: Arc::new(Gate::default()),
        taken: Arc::new(Taken::new()),
    });
    let user_without = &*without as *const Shared as *mut c_void;
    // SAFETY: `user_without` points to `without` for the duration of the call.
    assert!(unsafe { map(user_without, 0, 0, REGION_WINDOW, 0, HOST_PAGE) }.is_null());
}

#[test]
fn running_set_clock_calls_optional_symbol_and_handles_absence() {
    use std::sync::atomic::{AtomicI64, AtomicUsize};

    static STOPPED: AtomicUsize = AtomicUsize::new(0);
    static LAST_OFFSET: AtomicI64 = AtomicI64::new(0);

    unsafe extern "C" fn fake_stop(_host: *mut c_void) {
        STOPPED.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "C" fn fake_set_clock(_host: *mut c_void, offset: i64) {
        LAST_OFFSET.store(offset, Ordering::SeqCst);
    }

    let memory = guesthouse_helper_mac::ram::for_test(0x1_0000_0000, 32768);
    let make_running = |set_clock: Option<SetClockFn>| {
        let gate = Arc::new(Gate::default());
        let shared = Box::new(Shared {
            memory: memory.clone(),
            hostmem: None,
            raise: Arc::new(|| {}),
            export: None,
            gate: Arc::clone(&gate),
            taken: Arc::new(Taken::new()),
        });
        Running {
            host: ptr::dangling_mut(),
            stop: fake_stop,
            gpu_busy: None,
            modes: None,
            set_clock,
            _shared: shared,
            _doorbell: None,
            _archive: None,
            reporter: None,
            gate,
        }
    };

    let with_sym = make_running(Some(fake_set_clock));
    assert!(with_sym.set_clock(0x55aa_1234_5678_9abc));
    assert_eq!(LAST_OFFSET.load(Ordering::SeqCst), 0x55aa_1234_5678_9abcu64 as i64);
    drop(with_sym);

    let without_sym = make_running(None);
    assert!(!without_sym.set_clock(0x1111_2222_3333_4444));
    assert_eq!(LAST_OFFSET.load(Ordering::SeqCst), 0x55aa_1234_5678_9abcu64 as i64);
    drop(without_sym);

    assert_eq!(STOPPED.load(Ordering::SeqCst), 2);
}

#[test]
fn per_vm_pipeline_archive_isolation_traversal_fallback_and_dev_override() {
    use std::ffi::OsStr;

    let support = Path::new("/tmp/support-root");

    // Two distinct VMs receive distinct per-VM archive files and writable folders.
    let (arc_a, dir_a) = resolve_archive_with(None, Some(support), "lane1");
    let (arc_b, dir_b) = resolve_archive_with(None, Some(support), "lane2");
    assert_eq!(dir_a, Some(support.join("kosm/machines/lane1")));
    assert_eq!(dir_b, Some(support.join("kosm/machines/lane2")));
    assert_eq!(
        arc_a.unwrap().to_str().unwrap(),
        "/tmp/support-root/kosm/machines/lane1/kosm-pipelines.mtl4archive"
    );
    assert_eq!(
        arc_b.unwrap().to_str().unwrap(),
        "/tmp/support-root/kosm/machines/lane2/kosm-pipelines.mtl4archive"
    );

    // Path-traversal and unusual VM IDs hash deterministically to distinct `vm-<16hex>` folders
    // strictly inside `kosm/machines/` rather than colliding on `default` (`SEC-W3D-04`).
    let (arc_trav_a, dir_trav_a) = resolve_archive_with(None, Some(support), "../../etc");
    let (arc_trav_b, dir_trav_b) = resolve_archive_with(None, Some(support), "../../var");
    let dir_trav_a = dir_trav_a.expect("hashed traversal dir A");
    let dir_trav_b = dir_trav_b.expect("hashed traversal dir B");
    assert_eq!(dir_trav_a.parent(), Some(support.join("kosm/machines").as_path()));
    assert_eq!(dir_trav_b.parent(), Some(support.join("kosm/machines").as_path()));
    assert_ne!(dir_trav_a, dir_trav_b);
    assert!(dir_trav_a.file_name().unwrap().to_str().unwrap().starts_with("vm-"));
    assert_eq!(
        arc_trav_a.unwrap().to_str().unwrap(),
        dir_trav_a.join("kosm-pipelines.mtl4archive").to_str().unwrap()
    );
    assert_eq!(
        arc_trav_b.unwrap().to_str().unwrap(),
        dir_trav_b.join("kosm-pipelines.mtl4archive").to_str().unwrap()
    );

    // Only a completely empty VM ID falls back to `default`.
    let (arc_empty, dir_empty) = resolve_archive_with(None, Some(support), "");
    assert_eq!(dir_empty, Some(support.join("kosm/machines/default")));
    assert_eq!(
        arc_empty.unwrap().to_str().unwrap(),
        "/tmp/support-root/kosm/machines/default/kosm-pipelines.mtl4archive"
    );

    // Explicit GUESTHOUSE_KOSM_ARCHIVE dev override wins; empty disables archive without dir.
    let (arc_ov, dir_ov) = resolve_archive_with(
        Some(OsStr::new("/tmp/dev-override/custom.mtl4archive")),
        Some(support),
        "lane1",
    );
    assert_eq!(dir_ov, Some(PathBuf::from("/tmp/dev-override")));
    assert_eq!(arc_ov.unwrap().to_str().unwrap(), "/tmp/dev-override/custom.mtl4archive");

    let (arc_off, dir_off) = resolve_archive_with(Some(OsStr::new("")), Some(support), "lane1");
    assert_eq!(dir_off, None);
    assert_eq!(arc_off.unwrap().to_str().unwrap(), "");
}
