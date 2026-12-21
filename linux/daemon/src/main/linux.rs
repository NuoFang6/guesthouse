use guesthouse_daemon::logger;
#[cfg(any(feature = "nvidia", feature = "intel"))]
use guesthouse_daemon::publisher::Maker;
use guesthouse_daemon::slot::Slot;
use guesthouse_daemon_shell::fail;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

pub fn main() -> ExitCode {
    let verbose = env::var_os("GUESTHOUSE_VERBOSE").is_some();
    logger::start(verbose);
    let words: Vec<String> = env::args().skip(1).collect();
    if words.first().map(String::as_str) == Some(guesthouse_daemon::publisher::WORD) {
        return match guesthouse_daemon::publisher::run(&words[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail("", error),
        };
    }
    let slot = match Slot::from_environment() {
        Ok(slot) => slot,
        Err(error) => return fail("", error),
    };
    // Which build this is, so a log says what ran without the version, which a build after a release
    // shares with it. A build with no backend only refuses, in one bare line.
    #[cfg(any(feature = "stand-in", feature = "nvidia", feature = "amd", feature = "intel"))]
    log::info!("build {} of guesthouse {}", guesthouse_daemon_shell::BUILD_ID, env!("CARGO_PKG_VERSION"));
    let project = env::args_os().nth(1).map_or_else(|| PathBuf::from("."), PathBuf::from);
    match serve(slot, project) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail("", error),
    }
}

#[cfg(not(any(feature = "stand-in", feature = "nvidia", feature = "amd", feature = "intel")))]
fn serve(_slot: Slot, _project: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    Err("This build has no GPU backend in it, so it cannot run a guest.".into())
}

/// Serves on the card the app chose for this guest.
#[cfg(any(feature = "nvidia", feature = "amd", feature = "intel"))]
fn serve(slot: Slot, project: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    use guesthouse_daemon::card_choice::{amd_card, intel_card, nvidia_card};
    match (amd_card()?, intel_card()?, nvidia_card()?) {
        (Some(card), None, None) => serve_amd(slot, project, Some(card)),
        (None, Some(card), None) => serve_intel(slot, project, Some(card)),
        (None, None, card) => serve_nvidia(slot, project, card),
        _ => Err("This guest was given cards of more than one maker.".into()),
    }
}

#[cfg(all(any(feature = "nvidia", feature = "intel"), not(feature = "amd")))]
fn serve_amd(
    _slot: Slot,
    _project: PathBuf,
    _card: Option<guesthouse_backend::PciAddress>,
) -> Result<(), Box<dyn std::error::Error>> {
    Err("This daemon was built without the AMD backend, so it cannot run a guest on an AMD card.".into())
}

#[cfg(all(any(feature = "nvidia", feature = "amd"), not(feature = "intel")))]
fn serve_intel(
    _slot: Slot,
    _project: PathBuf,
    _card: Option<guesthouse_backend::PciAddress>,
) -> Result<(), Box<dyn std::error::Error>> {
    Err("This daemon was built without the Intel backend, so it cannot run a guest on an Intel card.".into())
}

/// With no NVIDIA backend, a guest with no card named is on the card in the AMD setup file.
#[cfg(all(feature = "amd", not(feature = "nvidia")))]
fn serve_nvidia(
    slot: Slot,
    project: PathBuf,
    card: Option<guesthouse_backend::PciAddress>,
) -> Result<(), Box<dyn std::error::Error>> {
    without_nvidia(card)?;
    serve_amd(slot, project, None)
}

/// With neither the NVIDIA nor the AMD backend, it is on the card in the Intel setup file.
#[cfg(all(feature = "intel", not(feature = "nvidia"), not(feature = "amd")))]
fn serve_nvidia(
    slot: Slot,
    project: PathBuf,
    card: Option<guesthouse_backend::PciAddress>,
) -> Result<(), Box<dyn std::error::Error>> {
    without_nvidia(card)?;
    serve_intel(slot, project, None)
}

/// A build with no NVIDIA backend can't run a guest the app gave an NVIDIA card.
#[cfg(all(any(feature = "amd", feature = "intel"), not(feature = "nvidia")))]
fn without_nvidia(card: Option<guesthouse_backend::PciAddress>) -> Result<(), Box<dyn std::error::Error>> {
    match card {
        Some(_) => Err(
            "This daemon was built without the NVIDIA backend, so it cannot run a guest on an NVIDIA card."
                .into(),
        ),
        None => Ok(()),
    }
}

/// Starts the AMD backend on `card`, or with none, on the card in the AMD setup file, and serves.
/// This opens that AMD card and no other.
#[cfg(feature = "amd")]
fn serve_amd(
    slot: Slot,
    project: PathBuf,
    card: Option<guesthouse_backend::PciAddress>,
) -> Result<(), Box<dyn std::error::Error>> {
    use guesthouse_backend_amd::AmdBackend;
    use guesthouse_daemon::vendor_setup::AMD;

    let mut setup = AMD.read()?;
    if card.is_some() {
        setup.card_address = card;
    }
    let address = setup.card_address.map(|pci| pci.to_string());
    let node = guesthouse_backend_amd::amd_render_node(address.as_deref())
        .ok_or("No AMD graphics card was found at the address this guest was given.")?;
    log::info!("AMD card at {}", node.display());
    let memory_device = PathBuf::from(guesthouse_backend_amd::Udmabuf::DEVICE);
    let memory_device = memory_device.exists().then_some(memory_device);
    let needs = guesthouse_daemon::jail::Needs::of_render_node(
        slot,
        &project,
        &setup.driver_folder,
        node,
        memory_device,
    );
    let run_folder = slot.run_folder(&project);
    // The header of AMD's adapter block gives the device number the guest's bus shows, as DXGI does.
    if let Some((guesthouse_backend_amd::AMD_VENDOR, device)) = guesthouse_daemon::card_choice::render_id() {
        log::info!(
            "the guest's bus shows the render device as {device:#06x}, which the adapter header gives"
        );
        guesthouse_backend_amd::protocol::adapter_header::show_bus_device(device);
    }
    serve_on_render_node::<AmdBackend>(slot, project, &setup, needs, Vendor::Amd, |backend| {
        if env::var_os(guesthouse_backend_amd::IB_DUMP_VARIABLE).is_some() {
            backend.keep_command_buffers(&run_folder, guesthouse_daemon::logger::started());
        }
        let on = |name| guesthouse_backend_amd::video_switch_is_on(name, env::var_os(name).as_deref());
        if on(guesthouse_backend_amd::GIVE_WAY_VARIABLE) {
            backend.give_way();
        }
        if on(guesthouse_backend_amd::GL_COPY_VARIABLE) {
            backend.keep_gl_copies();
        }
        let always_valid = env::var(guesthouse_backend_amd::ALWAYS_VALID_VARIABLE).ok();
        if guesthouse_daemon::environment::switch(always_valid.as_deref(), true) {
            backend.make_always_valid();
        } else {
            log::warn!(
                "{} is off: every submission lists its buffers",
                guesthouse_backend_amd::ALWAYS_VALID_VARIABLE
            );
        }
        if guesthouse_backend_amd::video_is_on(env::var_os(guesthouse_backend_amd::VIDEO_VARIABLE).as_deref())
        {
            backend.offer_video();
        }
        let rest = env::var(guesthouse_backend_amd::VIDEO_REST_VARIABLE).ok();
        backend.close_and_rest_video(on(guesthouse_backend_amd::VIDEO_CLOSE_VARIABLE), rest.as_deref());
        let hold = env::var(guesthouse_backend_amd::VIDEO_HOLD_FREED_VARIABLE).ok();
        backend.hold_freed_addresses(hold.as_deref());
    })
}

/// Starts the Intel backend on `card`, or with none, on the card in the Intel setup file, and
/// serves. This opens that Intel card and no other.
#[cfg(feature = "intel")]
fn serve_intel(
    slot: Slot,
    project: PathBuf,
    card: Option<guesthouse_backend::PciAddress>,
) -> Result<(), Box<dyn std::error::Error>> {
    use guesthouse_backend_intel::IntelBackend;
    use guesthouse_daemon::jail::Needs;
    use guesthouse_daemon::vendor_setup::INTEL;

    let mut setup = INTEL.read()?;
    if card.is_some() {
        setup.card_address = card;
    }
    // A recording a person named stands in for the card, and then no card is looked for or opened.
    let needs = match guesthouse_backend_intel::recording::recorded_card_file() {
        Some(recording) => Needs::of_recorded_card(slot, &project, &setup.driver_folder, recording),
        None => {
            let address = setup.card_address.map(|pci| pci.to_string());
            let node = guesthouse_backend_intel::intel_render_node(address.as_deref()).ok_or(
                "No Intel graphics card on the xe driver was found at the address this guest was given.",
            )?;
            log::info!("Intel card at {}", node.device_file.display());
            start_publisher(Maker::Intel, setup.card_address.as_ref());
            // Intel's backend makes no dma-buf of the guest's memory, so it is given no device for one.
            Needs::of_render_node(slot, &project, &setup.driver_folder, node.device_file, None)
        }
    };
    use guesthouse_backend_intel::stage::{DESKTOP_VARIABLE, Desktop};
    let desktop = Desktop::from_environment();
    if desktop == Desktop::Software {
        log::info!(
            "Windows composes the guest's desktop in software on this start; {DESKTOP_VARIABLE}=0 gives it \
             the hardware desktop instead"
        );
    }
    let run_folder = slot.run_folder(&project);
    serve_on_render_node::<IntelBackend>(slot, project, &setup, needs, Vendor::Intel, |backend| {
        let why = backend.set_desktop(desktop);
        if let Err(error) = guesthouse_daemon::desktop_note::write_note(&run_folder, why.as_deref()) {
            log::warn!("The note on the guest's desktop couldn't be written: {error}");
        }
    })
}

/// Serves with a backend whose card is reached through one render node, which with what else is in
/// `needs` is all the jail lets this process open. A recorded card needs no device at all.
/// `configure` sets the backend's own switches once it is open.
#[cfg(any(feature = "amd", feature = "intel"))]
fn serve_on_render_node<B: guesthouse_backend::Backend>(
    slot: Slot,
    project: PathBuf,
    setup: &guesthouse_backend::Setup,
    needs: guesthouse_daemon::jail::Needs,
    vendor: Vendor,
    configure: impl FnOnce(&mut B),
) -> Result<(), Box<dyn std::error::Error>> {
    use guesthouse_core::{MemoryLimits, Session};
    use guesthouse_daemon::environment::{guest_ram, video_cap};
    use guesthouse_daemon::guest_memory::SharedMemory;
    use guesthouse_daemon::jail::{lock_calls, lock_files};
    use guesthouse_daemon::router::Router;
    use guesthouse_daemon::startup::start_backend;

    let run_folder = slot.run_folder(&project);
    let (ram, cap) = (env::var("GUESTHOUSE_RAM").ok(), env::var("GUESTHOUSE_VRAM").ok());
    let memory = SharedMemory::from_environment(slot, guest_ram(ram.as_deref()))?;
    needs.prepare()?;
    let locked = lock_files(&needs)?;
    let mut backend: B = start_backend(setup)?;
    configure(&mut backend);
    let limits = MemoryLimits::new(backend.facts(), video_cap(cap.as_deref()), guest_ram(ram.as_deref()))
        .within_the_card(backend.video_memory_cap());
    let config = session_config(limits, vendor);
    let mut session = Session::new(backend, memory, config);
    session.timings_mut().set_enabled(env::var_os("GUESTHOUSE_TIMING").is_some());
    let mut server = bind_server(&run_folder, Router::new(session))?;
    lock_calls(locked)?;
    server.run()?;
    Ok(())
}

/// Starts the NVIDIA backend on `card`, or with none, on the NVIDIA card setup chose, and serves.
#[cfg(feature = "nvidia")]
fn serve_nvidia(
    slot: Slot,
    project: PathBuf,
    card: Option<guesthouse_backend::PciAddress>,
) -> Result<(), Box<dyn std::error::Error>> {
    use guesthouse_backend::Backend;
    use guesthouse_backend_nvidia::NvidiaBackend;
    use guesthouse_backend_nvidia::rm::linux::LinuxRm;
    use guesthouse_core::{MemoryLimits, Session};
    use guesthouse_daemon::environment::{guest_ram, video_cap};
    use guesthouse_daemon::guest_memory::SharedMemory;
    use guesthouse_daemon::jail::{Needs, lock_calls, lock_files};
    use guesthouse_daemon::router::Router;
    use guesthouse_daemon::setup::{on_card, read_setup};
    use guesthouse_daemon::startup::start_backend;

    let setup = match card {
        Some(card) => on_card(read_setup()?, card)?,
        None => read_setup()?,
    };
    let run_folder = slot.run_folder(&project);
    let (ram, cap) = (env::var("GUESTHOUSE_RAM").ok(), env::var("GUESTHOUSE_VRAM").ok());
    let memory = SharedMemory::from_environment(slot, guest_ram(ram.as_deref()))?;
    let needs = Needs::of_card(slot, &project, &setup.driver_folder, setup.card_address.as_ref());
    needs.prepare()?;
    start_publisher(Maker::Nvidia, setup.card_address.as_ref());
    let locked = lock_files(&needs)?;
    let mut backend: NvidiaBackend<LinuxRm> = start_backend(&setup)?;
    if let Some(micros) =
        timeslice("GUESTHOUSE_TIMESLICE_US", env::var("GUESTHOUSE_TIMESLICE_US").ok().as_deref())
    {
        backend.set_graphics_timeslice(micros);
    }
    let shared = env::var("GUESTHOUSE_SHARED_CONTEXT_TIMESLICE_US").ok();
    let shared = timeslice("GUESTHOUSE_SHARED_CONTEXT_TIMESLICE_US", shared.as_deref());
    backend.set_shared_context_timeslice(shared.unwrap_or(SHARED_CONTEXT_TIMESLICE_MICROS));
    backend.set_context_groups(context_groups(env::var("GUESTHOUSE_CONTEXT_GROUPS").ok().as_deref()));
    if env::var_os("GUESTHOUSE_QUEUE_WATCH").is_some() {
        backend.watch_queues();
    }
    let limits = MemoryLimits::new(backend.facts(), video_cap(cap.as_deref()), guest_ram(ram.as_deref()));
    let mut config = session_config(limits, Vendor::Nvidia);
    config.card_reserve = card_reserve(env::var("GUESTHOUSE_CARD_RESERVE_MIB").ok().as_deref());
    if config.card_reserve != 0 {
        backend.track_card_usage();
    }
    let mut session = Session::new(backend, memory, config);
    session.timings_mut().set_enabled(env::var_os("GUESTHOUSE_TIMING").is_some());
    if env::var_os("GUESTHOUSE_HELD_COPIES").is_some() {
        session.set_copy_order(guesthouse_core::CopyOrder::Held);
    }
    let mut server = bind_server(&run_folder, Router::new(session))?;
    lock_calls(locked)?;
    server.run()?;
    Ok(())
}

/// Starts the card's sensors publisher, before the jail. Readings are a bonus, so a failure here
/// only means going without.
#[cfg(any(feature = "nvidia", feature = "intel"))]
fn start_publisher(maker: Maker, card: Option<&guesthouse_backend::PciAddress>) {
    if let Err(error) = guesthouse_daemon::publisher::start(maker, card) {
        log::info!("no host sensors: the sensors publisher didn't start: {error}");
    }
}

/// The video memory kept free on the card, from `GUESTHOUSE_CARD_RESERVE_MIB`. None unless it is
/// set: an allocation that would leave the card less goes to system memory, so the card's page
/// tables and the daemon's channels still find room. The reserve is best effort:
/// the card is tried if spill space is exhausted or sensors are unavailable.
#[cfg(feature = "nvidia")]
fn card_reserve(setting: Option<&str>) -> u64 {
    let Some(text) = setting.map(str::trim) else { return 0 };
    match text.parse::<u64>() {
        Ok(mib) => mib.saturating_mul(1 << 20),
        Err(_) => {
            log::warn!("GUESTHOUSE_CARD_RESERVE_MIB is {text}, which isn't a number of MiB");
            0
        }
    }
}

/// Whether a guest context's queues share one channel group: yes, unless
/// `GUESTHOUSE_CONTEXT_GROUPS` is 0, which gives every queue a group of its own as before. A
/// start with them off says so, as a report then shows which layout a fault came from.
#[cfg(feature = "nvidia")]
fn context_groups(setting: Option<&str>) -> bool {
    let grouped = guesthouse_daemon::environment::switch(setting.map(str::trim), true);
    if !grouped {
        log::warn!(
            "GUESTHOUSE_CONTEXT_GROUPS is 0: every queue of a guest context has a channel group of its own"
        );
    }
    grouped
}

/// How long a ring channel of a context with several queues holds the GPU, unless
/// `GUESTHOUSE_SHARED_CONTEXT_TIMESLICE_US` says otherwise (0 for the RM's own slice). The RM's is
/// 1,024 µs, which a Direct3D 12 queue's waiting channel sits through every frame.
#[cfg(feature = "nvidia")]
const SHARED_CONTEXT_TIMESLICE_MICROS: u64 = 250;

/// Binds the VM's sockets, and with `GUESTHOUSE_MIRROR=1` a mirror's too: a second viewer that shares
/// the frames, for a program of the user's that shows the guest's screen itself. It's off unless
/// asked for, as a mirror watches without the machine's screen knowing.
#[cfg(any(feature = "stand-in", feature = "nvidia", feature = "amd", feature = "intel"))]
fn bind_server<B: guesthouse_backend::Backend, M: guesthouse_backend::GuestMemory>(
    run_folder: &std::path::Path,
    router: guesthouse_daemon::router::Router<B, M>,
) -> std::io::Result<guesthouse_daemon::server::Server<B, M>> {
    use guesthouse_daemon::environment::{MIRROR_VARIABLE, switch};
    let mut server = guesthouse_daemon::server::Server::bind(run_folder, router)?;
    if switch(env::var(MIRROR_VARIABLE).ok().as_deref(), false) {
        server.serve_mirror()?;
    }
    Ok(server)
}

/// Whose card the session drives, for the settings that differ by vendor.
#[cfg(any(feature = "stand-in", feature = "nvidia", feature = "amd", feature = "intel"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Vendor {
    Amd,
    Intel,
    Nvidia,
    /// No card: the stand-in, which is only built without a real backend.
    #[cfg(not(any(feature = "nvidia", feature = "amd", feature = "intel")))]
    Other,
}

/// The session's settings: the defaults, `GUESTHOUSE_UNMAP_AT_UNLOCK`, `GUESTHOUSE_ASYNC_MESSAGES`
/// (on for AMD and NVIDIA, off for the others) and the CPU locks left in video memory: on for AMD unless
/// `GUESTHOUSE_AMD_VRAM_LOCK=0`, on for Intel only with `GUESTHOUSE_INTEL_VRAM_LOCK=1`, which no
/// Intel card has been tested with.
#[cfg(any(feature = "stand-in", feature = "nvidia", feature = "amd", feature = "intel"))]
fn session_config(limits: guesthouse_core::MemoryLimits, vendor: Vendor) -> guesthouse_core::Config {
    use guesthouse_daemon::environment::{keep_cpu_views, switch};
    let mut config = guesthouse_core::Config::new(limits);
    let async_default = matches!(vendor, Vendor::Amd | Vendor::Nvidia);
    config.async_messages = switch(env::var("GUESTHOUSE_ASYNC_MESSAGES").ok().as_deref(), async_default);
    if config.async_messages != async_default {
        log::warn!(
            "GUESTHOUSE_ASYNC_MESSAGES is set: the guest sends without waiting: {}",
            config.async_messages
        );
    }
    let vram_lock = match vendor {
        Vendor::Amd => Some(("GUESTHOUSE_AMD_VRAM_LOCK", true)),
        Vendor::Intel => Some(("GUESTHOUSE_INTEL_VRAM_LOCK", false)),
        _ => None,
    };
    if let Some((name, default)) = vram_lock {
        config.vram_lock = switch(env::var(name).ok().as_deref(), default);
        if config.vram_lock != default {
            log::warn!("{name} is set: CPU locks leave video memory in place: {}", config.vram_lock);
        }
    }
    config.keep_cpu_views = keep_cpu_views(env::var("GUESTHOUSE_UNMAP_AT_UNLOCK").ok().as_deref());
    if !config.keep_cpu_views {
        log::warn!("GUESTHOUSE_UNMAP_AT_UNLOCK is set: the guest takes a CPU view away at each last unlock");
    }
    config
}

/// A timeslice in microseconds, if the setting is there and makes sense.
#[cfg(feature = "nvidia")]
fn timeslice(name: &str, text: Option<&str>) -> Option<u64> {
    let text = text?;
    let micros = text.parse().ok();
    if micros.is_none() {
        log::warn!("{name} is {text}, which isn't a number of microseconds");
    }
    micros
}

#[cfg(all(feature = "stand-in", not(any(feature = "nvidia", feature = "amd", feature = "intel"))))]
fn serve(slot: Slot, project: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    use guesthouse_backend::Backend;
    use guesthouse_backend_standin::{SparseMemory, StandIn};
    use guesthouse_core::{MemoryLimits, Session};
    use guesthouse_daemon::environment::{guest_ram, video_cap};
    use guesthouse_daemon::guest_memory::WINDOW_BASE;
    use guesthouse_daemon::handover::Part;
    use guesthouse_daemon::jail::{Needs, lock_calls, lock_files};
    use guesthouse_daemon::memory_files::MemoryFiles;
    use guesthouse_daemon::router::Router;

    /// A window of the usual size, which costs nothing as the stand-in stores only what is written.
    const WINDOW_SIZE: u64 = 8 << 30;

    let run_folder = slot.run_folder(&project);
    let (ram, cap) = (env::var("GUESTHOUSE_RAM").ok(), env::var("GUESTHOUSE_VRAM").ok());
    // It keeps nothing in them, but holds them as the real one does, so a start from the app, or
    // with the files named, is the same from outside. By hand there are none, which is fine here.
    let held: Vec<_> = match MemoryFiles::from_environment()? {
        Some(files) => {
            let (window, ram) = files.open(guest_ram(ram.as_deref()))?;
            vec![window, ram]
        }
        None => Part::ALL.iter().filter_map(|part| part.inherited(slot).ok()).collect(),
    };
    if held.is_empty() {
        log::warn!("no guest memory was handed over");
    }
    let needs = Needs { run_folder: run_folder.clone(), ..Needs::default() };
    needs.prepare()?;
    let locked = lock_files(&needs)?;
    let backend = StandIn::new();
    let limits = MemoryLimits::new(backend.facts(), video_cap(cap.as_deref()), guest_ram(ram.as_deref()));
    let memory = SparseMemory::new(WINDOW_BASE + WINDOW_SIZE);
    let router = Router::new(Session::new(backend, memory, session_config(limits, Vendor::Other)));
    log::warn!("serving {} with a stand-in GPU: this will not run a guest", run_folder.display());
    let mut server = bind_server(&run_folder, router)?;
    lock_calls(locked)?;
    server.run()?;
    Ok(())
}
