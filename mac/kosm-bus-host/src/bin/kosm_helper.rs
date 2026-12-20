// SPDX-License-Identifier: GPL-2.0-or-later
//! Zero-entitlement out-of-process helper binary (`guesthouse-kosm-helper`) isolating
//! Kosm-FS supervision, CoreAudio, and Kosm-Net NAT outside `guesthouse-vmm` so the
//! hypervisor itself can run under strict `(deny default)` Seatbelt confinement.
//!
//! Modes:
//! - `fs-supervisor`: unconfined supervisor spawning sandboxed `guesthouse-fsd` + `FSEvents`.
//! - `audio-helper`: pre-binds `audio-sup.sock` (+ optional `mic.sock`), enters `plans::audio_helper`,
//!   and runs CoreAudio + host-gated microphone ingest over `SCM_RIGHTS`.
//! - `net-helper`: pre-binds `net-sup.sock`, enters `plans::net_helper`, and runs `smoltcp` +
//!   `EgressPolicy` NAT over `SCM_RIGHTS`.

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("guesthouse-kosm-helper is only supported on macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    // Enforce owner-only file/socket creation by default before any bind/open.
    // SAFETY: `umask` has no preconditions and never fails.
    unsafe {
        libc::umask(0o077);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = macos::run(&args) {
        eprintln!("guesthouse-kosm-helper: {err}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::net::Ipv4Addr;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::thread;

    use kosm_bus_host::{
        AudioHelperConfig, AudioHelperServer, BoundNetHelper, FsConfig, FsdSupervisor, FsdSupervisorConfig,
        NetConfig, NetGuestFwd, NetHelperConfig, NetHostFwd,
    };

    const USAGE: &str = "\
Usage: guesthouse-kosm-helper <fs-supervisor|audio-helper|net-helper> [OPTIONS]

Subcommands:
  fs-supervisor  --sock <path> --share-path <path> [--fsd-bin <path>] [--tag <str>]
                 [--writable <0|1>] [--project <0|1>] [--noflush <0|1>]
                 [--quarantine <0|1>] [--cache-ms <ms>]
  audio-helper   --sock <path> [--mic-sock <path>] [--rate <hz>] [--channels <1|2>]
                 [--volume <0..255>] [--muted <0|1>] [--capture <0|1>]
  net-helper     --sock <path> [--mac <xx:xx:xx:xx:xx:xx>] [--queues <1..4>]
                 [--mtu <bytes>] [--host-loopback <0|1>]
                 [--hostfwd <tcp|udp:host:guest>]... [--guestfwd <ip:port:sock>]...";

    static SIG_PIPE_WR: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_term_signal(_sig: libc::c_int) {
        let fd = SIG_PIPE_WR.load(Ordering::Relaxed);
        if fd >= 0 {
            let b: u8 = 1;
            // SAFETY: `write(2)` is async-signal-safe and `fd` is non-blocking.
            unsafe {
                libc::write(fd, (&raw const b).cast(), 1);
            }
        }
    }

    struct SignalRelay {
        write_fd: OwnedFd,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl SignalRelay {
        fn install<F>(on_signal: F) -> Result<Self, String>
        where
            F: FnOnce() + Send + 'static,
        {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: `fds` is a valid 2-element array.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return Err(format!("pipe failed: {}", std::io::Error::last_os_error()));
            }
            // SAFETY: descriptors were returned by `pipe`.
            let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
            let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
            unsafe {
                let flags = libc::fcntl(write_fd.as_raw_fd(), libc::F_GETFL);
                libc::fcntl(write_fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
                libc::fcntl(read_fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
                libc::fcntl(write_fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
            }

            let thread = thread::Builder::new()
                .name("kosm-helper-sig".to_owned())
                .spawn(move || {
                    let mut byte = [0u8; 1];
                    loop {
                        // SAFETY: blocking read of 1 byte on owned `read_fd`.
                        let n = unsafe { libc::read(read_fd.as_raw_fd(), byte.as_mut_ptr().cast(), 1) };
                        if n < 0 {
                            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                                continue;
                            }
                            break;
                        }
                        if n == 0 || byte[0] == 2 {
                            break;
                        }
                        on_signal();
                        break;
                    }
                })
                .map_err(|e| format!("spawn signal thread: {e}"))?;

            SIG_PIPE_WR.store(write_fd.as_raw_fd(), Ordering::Release);
            // SAFETY: `on_term_signal` only calls async-signal-safe `write(2)`.
            unsafe {
                libc::signal(libc::SIGTERM, on_term_signal as *const () as libc::sighandler_t);
                libc::signal(libc::SIGINT, on_term_signal as *const () as libc::sighandler_t);
                libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            }
            Ok(Self { write_fd, thread: Some(thread) })
        }
    }

    impl Drop for SignalRelay {
        fn drop(&mut self) {
            SIG_PIPE_WR.store(-1, Ordering::Release);
            // SAFETY: restoring default handlers is safe.
            unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                libc::signal(libc::SIGINT, libc::SIG_DFL);
            }
            let sentinel = [2u8; 1];
            // SAFETY: non-blocking write to wake the relay thread with sentinel 2.
            let _ = unsafe { libc::write(self.write_fd.as_raw_fd(), sentinel.as_ptr().cast(), 1) };
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }

    fn canonicalize_parent(path: PathBuf) -> PathBuf {
        let Some(name) = path.file_name().map(std::ffi::OsStr::to_os_string) else {
            return path;
        };
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        match std::fs::canonicalize(parent) {
            Ok(canon) => canon.join(name),
            Err(_) => path,
        }
    }

    #[inline]
    fn jail_wanted() -> bool {
        #[cfg(debug_assertions)]
        {
            guesthouse_jail::macos::wanted()
        }
        #[cfg(not(debug_assertions))]
        {
            true
        }
    }

    fn next_val<'a>(flag: &str, it: &mut std::slice::Iter<'a, String>) -> Result<&'a str, String> {
        it.next().map(String::as_str).ok_or_else(|| format!("missing value for {flag}"))
    }

    fn parse_bool(flag: &str, v: &str) -> Result<bool, String> {
        match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Ok(true),
            "0" | "false" | "off" | "no" => Ok(false),
            other => Err(format!("invalid {flag} '{other}' (expected 0 or 1)")),
        }
    }

    fn parse_mac(v: &str) -> Result<[u8; 6], String> {
        let parts: Vec<&str> = v.split(':').collect();
        if parts.len() != 6 {
            return Err(format!("invalid --mac '{v}'"));
        }
        let mut out = [0u8; 6];
        for (slot, part) in out.iter_mut().zip(parts) {
            *slot = u8::from_str_radix(part, 16).map_err(|_| format!("invalid --mac '{v}'"))?;
        }
        Ok(out)
    }

    fn parse_hostfwd(spec: &str) -> Result<NetHostFwd, String> {
        let parts: Vec<&str> = spec.split(':').collect();
        match parts.as_slice() {
            [proto, h, g] if *proto == "tcp" || *proto == "udp" => Ok(NetHostFwd {
                host_port: h.parse().map_err(|_| format!("invalid host port '{h}'"))?,
                guest_port: g.parse().map_err(|_| format!("invalid guest port '{g}'"))?,
                udp: *proto == "udp",
            }),
            _ => Err(format!("invalid --hostfwd '{spec}'")),
        }
    }

    fn parse_guestfwd(spec: &str) -> Result<NetGuestFwd, String> {
        let mut parts = spec.splitn(3, ':');
        let ip_s = parts.next().ok_or_else(|| format!("invalid --guestfwd '{spec}'"))?;
        let port_s = parts.next().ok_or_else(|| format!("invalid --guestfwd '{spec}'"))?;
        let path_s = parts.next().ok_or_else(|| format!("invalid --guestfwd '{spec}'"))?;
        let ip: Ipv4Addr = ip_s.parse().map_err(|_| format!("invalid --guestfwd IP '{ip_s}'"))?;
        let port: u16 = port_s.parse().map_err(|_| format!("invalid --guestfwd port '{port_s}'"))?;
        if port == 0 || path_s.is_empty() {
            return Err(format!("invalid --guestfwd '{spec}'"));
        }
        Ok(NetGuestFwd { guest_ipv4: ip.to_bits(), guest_port: port, unix_path: PathBuf::from(path_s) })
    }

    pub fn run(args: &[String]) -> Result<(), String> {
        let Some(cmd) = args.first().map(String::as_str) else {
            eprintln!("{USAGE}");
            return Err("missing subcommand".to_owned());
        };
        match cmd {
            "-h" | "--help" => {
                println!("{USAGE}");
                Ok(())
            }
            "-V" | "--version" => {
                println!("guesthouse-kosm-helper {}", env!("CARGO_PKG_VERSION"));
                Ok(())
            }
            "fs-supervisor" => run_fs_supervisor(&args[1..]),
            "audio-helper" => run_audio_helper(&args[1..]),
            "net-helper" => run_net_helper(&args[1..]),
            other => Err(format!("unknown subcommand '{other}'")),
        }
    }

    fn run_fs_supervisor(args: &[String]) -> Result<(), String> {
        let mut socket_path = PathBuf::new();
        let mut share_path = PathBuf::new();
        let mut fsd_bin = None;
        let mut tag = "guesthouse-fs".to_owned();
        let mut writable = false;
        let mut project = false;
        let mut noflush = false;
        let mut quarantine = false;
        let mut cache_ms = 5000u32;

        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--sock" => socket_path = PathBuf::from(next_val("--sock", &mut it)?),
                "--share-path" => share_path = PathBuf::from(next_val("--share-path", &mut it)?),
                "--fsd-bin" => fsd_bin = Some(PathBuf::from(next_val("--fsd-bin", &mut it)?)),
                "--tag" => tag = next_val("--tag", &mut it)?.to_owned(),
                "--writable" => writable = parse_bool("--writable", next_val("--writable", &mut it)?)?,
                "--project" => project = parse_bool("--project", next_val("--project", &mut it)?)?,
                "--noflush" => noflush = parse_bool("--noflush", next_val("--noflush", &mut it)?)?,
                "--quarantine" => {
                    quarantine = parse_bool("--quarantine", next_val("--quarantine", &mut it)?)?
                }
                "--cache-ms" => {
                    let v = next_val("--cache-ms", &mut it)?;
                    cache_ms = v.parse().map_err(|_| format!("invalid --cache-ms '{v}'"))?;
                }
                other => return Err(format!("fs-supervisor: unknown flag '{other}'")),
            }
        }
        if socket_path.as_os_str().is_empty() || share_path.as_os_str().is_empty() {
            return Err("fs-supervisor requires --sock <path> and --share-path <path>".to_owned());
        }

        let sup = FsdSupervisor::start(FsdSupervisorConfig {
            socket_path,
            fs: FsConfig {
                share_path,
                fsd_bin,
                tag,
                cache_ms,
                writable,
                project,
                noflush,
                quarantine,
                fs_supervisor_socket: None,
            },
        })
        .map_err(|e| format!("start FsdSupervisor: {e}"))?;

        let (tx, rx) = std::sync::mpsc::channel();
        let _sig = SignalRelay::install(move || {
            let _ = tx.send(());
        })?;
        let _ = rx.recv();
        drop(sup);
        Ok(())
    }

    fn run_audio_helper(args: &[String]) -> Result<(), String> {
        let mut cfg = AudioHelperConfig {
            socket_path: PathBuf::new(),
            mic_socket_path: None,
            sample_rate: 48_000,
            channels: 2,
            initial_volume: 204,
            initial_muted: false,
            enable_capture: false,
        };

        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--sock" => cfg.socket_path = PathBuf::from(next_val("--sock", &mut it)?),
                "--mic-sock" => cfg.mic_socket_path = Some(PathBuf::from(next_val("--mic-sock", &mut it)?)),
                "--rate" => {
                    let v = next_val("--rate", &mut it)?;
                    cfg.sample_rate = v.parse().map_err(|_| format!("invalid --rate '{v}'"))?;
                }
                "--channels" => {
                    let v = next_val("--channels", &mut it)?;
                    cfg.channels = v.parse().map_err(|_| format!("invalid --channels '{v}'"))?;
                }
                "--volume" => {
                    let v = next_val("--volume", &mut it)?;
                    cfg.initial_volume = v.parse().map_err(|_| format!("invalid --volume '{v}'"))?;
                }
                "--muted" => cfg.initial_muted = parse_bool("--muted", next_val("--muted", &mut it)?)?,
                "--capture" => cfg.enable_capture = parse_bool("--capture", next_val("--capture", &mut it)?)?,
                other => return Err(format!("audio-helper: unknown flag '{other}'")),
            }
        }
        if cfg.socket_path.as_os_str().is_empty() {
            return Err("audio-helper requires --sock <path>".to_owned());
        }
        cfg.socket_path = canonicalize_parent(cfg.socket_path);
        cfg.mic_socket_path = cfg.mic_socket_path.map(canonicalize_parent);

        // Pre-bind audio-sup.sock (+ optional mic.sock) BEFORE entering Seatbelt.
        let bound = AudioHelperServer::bind(cfg).map_err(|e| format!("bind audio-helper: {e}"))?;
        let mut unlink_owned = vec![bound.socket_path().to_path_buf()];
        if let Some(mic) = bound.mic_socket_path() {
            unlink_owned.push(mic.to_path_buf());
        }
        if jail_wanted() {
            let unlink_refs: Vec<&Path> = unlink_owned.iter().map(PathBuf::as_path).collect();
            let plan = guesthouse_jail::macos::plans::audio_helper(&unlink_refs)
                .map_err(|e| format!("build audio_helper Seatbelt plan: {e}"))?;
            guesthouse_jail::macos::apply(&plan)
                .map_err(|e| format!("apply audio_helper Seatbelt plan: {e}"))?;
        }

        let stop = bound.stop_handle();
        let _sig = SignalRelay::install(move || stop.stop())?;
        bound.run().map_err(|e| format!("run audio-helper: {e}"))
    }

    fn run_net_helper(args: &[String]) -> Result<(), String> {
        let mut socket_path = PathBuf::new();
        let mut net = NetConfig::default();

        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--sock" => socket_path = PathBuf::from(next_val("--sock", &mut it)?),
                "--mac" => net.mac = parse_mac(next_val("--mac", &mut it)?)?,
                "--queues" => {
                    let v = next_val("--queues", &mut it)?;
                    net.num_queues =
                        v.parse::<u16>().map_err(|_| format!("invalid --queues '{v}'"))?.clamp(1, 4);
                }
                "--mtu" => {
                    let v = next_val("--mtu", &mut it)?;
                    net.mtu = v.parse().map_err(|_| format!("invalid --mtu '{v}'"))?;
                }
                "--host-loopback" => {
                    net.host_loopback = parse_bool("--host-loopback", next_val("--host-loopback", &mut it)?)?;
                }
                "--hostfwd" => net.host_fwds.push(parse_hostfwd(next_val("--hostfwd", &mut it)?)?),
                "--guestfwd" => net.guest_fwds.push(parse_guestfwd(next_val("--guestfwd", &mut it)?)?),
                other => return Err(format!("net-helper: unknown flag '{other}'")),
            }
        }
        if socket_path.as_os_str().is_empty() {
            return Err("net-helper requires --sock <path>".to_owned());
        }
        socket_path = canonicalize_parent(socket_path);
        for fwd in &mut net.guest_fwds {
            fwd.unix_path = canonicalize_parent(std::mem::take(&mut fwd.unix_path));
        }

        let guestfwd_paths: Vec<PathBuf> = net.guest_fwds.iter().map(|g| g.unix_path.clone()).collect();
        // Pre-bind net-sup.sock BEFORE entering Seatbelt.
        let bound = BoundNetHelper::bind(NetHelperConfig { socket_path, net })
            .map_err(|e| format!("bind net-helper: {e}"))?;
        if jail_wanted() {
            let unlink_refs = [bound.socket_path()];
            let guestfwd_refs: Vec<&Path> = guestfwd_paths.iter().map(PathBuf::as_path).collect();
            let plan = guesthouse_jail::macos::plans::net_helper(&unlink_refs, &guestfwd_refs)
                .map_err(|e| format!("build net_helper Seatbelt plan: {e}"))?;
            guesthouse_jail::macos::apply(&plan)
                .map_err(|e| format!("apply net_helper Seatbelt plan: {e}"))?;
        }

        let stop = bound.stop_handle();
        let _sig = SignalRelay::install(move || stop.stop())?;
        bound.run().map_err(|e| format!("run net-helper: {e}"))
    }
}
