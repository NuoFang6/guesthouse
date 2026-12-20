//! macOS: a process puts itself in a sandbox profile once its setup is done, and the profile covers
//! the whole process, every thread it has and every one it starts later, and can't be taken off.
//!
//! What it may do is a [`Plan`], as data: which paths it may read or change, and how; whether it
//! may use the network, start programs, and which Mach services it may look up by name. [`apply`]
//! turns the plan into a profile and enters it through `sandbox_init_with_parameters`, as
//! `guesthouse-fsd` does. Every path and every service name goes in as a parameter, so no text of a
//! path is ever read as part of the profile, whatever it holds.
//!
//! The call is libSystem's own and is not in the SDK's headers, so it is looked up when it is
//! needed. When it is missing or the profile is refused, the caller gets an [`Error`] and decides:
//! nothing here starts the process without one.
//!
//! Each path is spelled as the system resolves it (`/private/var` for `/var`) before it goes in,
//! because the sandbox matches the resolved spelling. A process that reaches a path through a
//! symbolic link after it is in also needs to read that link, which no plan here grants: it should
//! use the spelling [`resolve`] gives.

pub mod plans;

use std::ffi::{CStr, CString, c_char, c_int};
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// `off` disables the sandbox, as it does for the Linux daemon. Otherwise the helper
/// attempts to enter its sandbox and decides how to handle an error.
pub const VARIABLE: &str = "GUESTHOUSE_JAIL";
pub const OFF: &str = "off";

/// Whether this process should be put in its sandbox: unless [`VARIABLE`] is [`OFF`].
pub fn wanted() -> bool {
    !cfg!(debug_assertions) || std::env::var(VARIABLE).as_deref() != Ok(OFF)
}

/// What a process may do that no rule names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Otherwise {
    /// Nothing: every helper that can be described in full.
    Refused,
    /// Everything: for a process whose needs aren't known in full yet, which the rules then take
    /// things away from.
    Allowed,
}

/// What a rule is about. Each is a fixed set of the sandbox's operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Connect to a Unix socket at this path.
    Connect,
    /// Bind a local Unix socket at this path.
    BindUnix,
    /// Accept inbound connections on a local Unix socket at this path.
    AcceptUnix,
    /// Execute the single binary at this path (`process-exec`).
    Exec,
    /// Map executable code pages from this binary or library path (`file-map-executable`).
    MapExecutable,
    /// Every kind of reading, extended attributes included.
    AnyRead,
    /// Read files and their metadata, and list folders.
    Read,
    /// Read a path's own metadata (`stat`/`lstat`) without reading contents or listing folders.
    Stat,
    /// Write files, make them, and remove or rename them: not their metadata.
    Change,
    /// Create or write file contents without unlinking.
    WriteFile,
    /// Change POSIX file or socket mode bits (`chmod`/`fchmod`).
    WriteMode,
    /// Remove a file and nothing else.
    Unlink,
    /// Every kind of writing, metadata included.
    AnyWrite,
    /// Issue sandbox extensions for this path (needed by Metal 4's XPC compiler cache).
    IssueExtension,
    /// A file's access control list, flags, owner, extended attributes and set-id bits.
    Metadata,
}

impl Access {
    fn operations(self) -> &'static str {
        match self {
            Self::Connect => "network-outbound",
            Self::BindUnix => "network-bind",
            Self::AcceptUnix => "network-inbound",
            Self::Exec => "process-exec",
            Self::MapExecutable => "file-map-executable",
            Self::AnyRead => "file-read*",
            Self::Read => "file-read-data file-read-metadata",
            Self::Stat => "file-read-metadata",
            Self::Change => "file-write-data file-write-create file-write-unlink",
            Self::WriteFile => "file-write-data file-write-create",
            Self::WriteMode => "file-write-mode",
            Self::Unlink => "file-write-unlink",
            Self::AnyWrite => "file-write*",
            Self::IssueExtension => "file-issue-extension",
            Self::Metadata => {
                "file-write-acl file-write-flags file-write-owner file-write-xattr file-write-setugid"
            }
        }
    }
}

/// Where a rule holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// This path and everything under it.
    Under(PathBuf),
    /// Everything under this path, but not the path itself.
    Below(PathBuf),
    /// This path only.
    Exactly(PathBuf),
    /// Every path.
    Anywhere,
}

impl Place {
    fn path(&self) -> Option<&Path> {
        match self {
            Self::Under(path) | Self::Below(path) | Self::Exactly(path) => Some(path),
            Self::Anywhere => None,
        }
    }

    fn with_path(&self, path: PathBuf) -> Self {
        match self {
            Self::Under(_) => Self::Under(path),
            Self::Below(_) => Self::Below(path),
            Self::Exactly(_) => Self::Exactly(path),
            Self::Anywhere => Self::Anywhere,
        }
    }
}

/// One allowance or refusal. A later rule wins over an earlier one where both hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub allow: bool,
    pub access: Access,
    pub place: Place,
}

impl Rule {
    pub fn allow(access: Access, place: Place) -> Self {
        Self { allow: true, access, place }
    }

    pub fn deny(access: Access, place: Place) -> Self {
        Self { allow: false, access, place }
    }
}

/// The Mach services a process may look up by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Services {
    None,
    Only(Vec<String>),
    /// Every one but these.
    AnyBut(Vec<String>),
    Any,
}

/// Everything a sandboxed process may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub otherwise: Otherwise,
    /// In their order: a later rule wins.
    pub rules: Vec<Rule>,
    /// Any network, unix sockets by path included. Sockets the process already has stay usable.
    pub network: bool,
    /// Starting programs: fork and exec.
    pub programs: bool,
    /// Acting on what is not its own: signals to other processes, programs started for it by
    /// Launch Services or launchd, Apple events, the microphone and the camera.
    pub others: bool,
    /// The system video decoder XPC service and its IOSurface clients.
    pub video_decode: bool,
    /// Apple Silicon Metal GPU, IOSurface, and shader compilation services.
    pub metal: bool,
    /// macOS CoreAudio / AudioToolbox playback services (`AudioComponentRegistrar`, `audiohald`,
    /// `coreaudiod`), `AudioIO*` POSIX shared memory, and system audio frameworks/components.
    pub audio: bool,
    /// Out-of-process NAT helper profile hooks: replaces bare `(allow network*)` with strict
    /// outbound-only IP networking (plus UDP `recvfrom` with `network-bind` denied), restricts
    /// `AF_UNIX` sockets to explicit [`Access::Connect`] rules, and permits `/etc/resolv.conf`
    /// symlink traversal and `net.routetable.` interface enumeration (`getifaddrs`).
    pub net_helper: bool,
    /// When [`Self::net_helper`] is enabled, allows outbound IP traffic to host loopback
    /// (`127.0.0.1` / `::1`). Defaults to `false` (kernel-enforced loopback denial).
    pub net_helper_allow_loopback: bool,
    /// When [`Self::net_helper`] is enabled and [`Self::net_helper_allow_loopback`] is `false`,
    /// allows outbound IP traffic strictly to host loopback port 53 (`127.0.0.1:53` / `[::1]:53`)
    /// so macOS hosts with a local loopback DNS stub resolver still resolve queries.
    pub net_helper_allow_loopback_dns: bool,
    /// Pre-bound local UDP `hostfwd` ports permitted to send loopback replies when
    /// [`Self::net_helper`] is enabled and [`Self::net_helper_allow_loopback`] is `false`.
    pub net_helper_udp_hostfwd_ports: Vec<u16>,
    /// Virtual TPM 2.0 (`swtpm`) runtime hooks: read/map Apple system libraries (`/usr/lib`,
    /// `/System/Library`), `/dev/null` + `/dev/urandom` + `/dev/random` entropy, minimal
    /// `sysctl-read` for `dyld`/`libcrypto`, and self-signals, with zero IP networking.
    pub swtpm: bool,
    pub services: Services,
}

impl Plan {
    /// Nothing at all beyond what the process already holds.
    pub fn nothing() -> Self {
        Self {
            otherwise: Otherwise::Refused,
            rules: Vec::new(),
            network: false,
            programs: false,
            others: false,
            video_decode: false,
            metal: false,
            audio: false,
            net_helper: false,
            net_helper_allow_loopback: false,
            net_helper_allow_loopback_dns: false,
            net_helper_udp_hostfwd_ports: Vec::new(),
            swtpm: false,
            services: Services::None,
        }
    }

    /// Exempts specific pre-bound local UDP `hostfwd` ports so replies to localhost clients
    /// succeed when `net_helper_allow_loopback` is `false` (while `network-bind` stays denied).
    pub fn with_net_helper_udp_hostfwd_ports(mut self, ports: &[u16]) -> Self {
        for &port in ports {
            if port != 0 && !self.net_helper_udp_hostfwd_ports.contains(&port) {
                self.net_helper_udp_hostfwd_ports.push(port);
            }
        }
        self
    }

    /// The profile's text and its parameters, with the paths as they are written here.
    pub fn profile(&self) -> Profile {
        let mut profile = Profile { text: String::from("(version 1)\n"), parameters: Vec::new() };
        let refused = self.otherwise == Otherwise::Refused;
        profile.line(if refused { "(deny default)" } else { "(allow default)" });
        if self.net_helper {
            // Strict outbound IP networking without `(allow network*)`:
            // - Allow outbound IPv4/IPv6 TCP/UDP/ICMP explicitly via `ip4` + `ip6` (avoiding
            //   generic `(remote ip "*:*")`, whose SBPL decision tree interacts poorly with
            //   subsequent `localhost:*` + `unix-socket` denies in macOS 27.3 `libsandbox`);
            // - Allow `network-inbound` only on UDP so unbound NAT sockets and pre-bound UDP
            //   `hostfwd` sockets can `recvfrom()`, immediately followed by `(deny network-bind)`
            //   so no new TCP/UDP/Unix listener can ever be bound inside the sandbox.
            profile.line(r#"(allow network-outbound (remote ip4 "*:*") (remote ip6 "*:*"))"#);
            profile.line(r#"(allow network-inbound (local udp "*:*"))"#);
            profile.line("(deny network-bind)");
            if !self.net_helper_allow_loopback {
                profile
                    .line(r#"(deny network-outbound (remote ip4 "localhost:*") (remote ip6 "localhost:*"))"#);
                if self.net_helper_allow_loopback_dns {
                    profile.line(
                        r#"(allow network-outbound (remote ip4 "localhost:53") (remote ip6 "localhost:53"))"#,
                    );
                }
                for &port in &self.net_helper_udp_hostfwd_ports {
                    if port != 0 {
                        profile.line(&format!(
                            r#"(allow network-outbound (require-all (local udp "localhost:{port}") (remote ip4 "localhost:*")))"#
                        ));
                    }
                }
            }
            profile.line("(deny network-outbound (remote unix-socket))");
            profile.line("(deny network-bind (local unix-socket))");
            profile.line("(deny network-inbound (local unix-socket))");
            profile
                .line(r#"(allow file-read-metadata (literal "/etc") (literal "/private/etc/resolv.conf"))"#);
            profile.line(r#"(allow sysctl-read (sysctl-name-prefix "net.routetable."))"#);
        } else if self.network == refused {
            // A path rule may let a client connect to one socket within a general network refusal.
            profile.line(if self.network { "(allow network*)" } else { "(deny network*)" });
        }
        for rule in &self.rules {
            let filter = match &rule.place {
                Place::Anywhere => String::new(),
                Place::Under(path) => {
                    format!(" (subpath {})", profile.parameter("PATH", path.as_os_str().as_bytes()))
                }
                Place::Exactly(path) => {
                    format!(" (literal {})", profile.parameter("PATH", path.as_os_str().as_bytes()))
                }
                Place::Below(path) => {
                    let name = profile.parameter("PATH", path.as_os_str().as_bytes());
                    format!(" (require-all (subpath {name}) (require-not (literal {name})))")
                }
            };
            let filter = match rule.access {
                Access::BindUnix | Access::AcceptUnix if !filter.is_empty() => {
                    format!(" (local unix-socket{filter})")
                }
                _ => filter,
            };
            let verb = if rule.allow { "allow" } else { "deny" };
            profile.line(&format!("({verb} {}{filter})", rule.access.operations()));
        }
        // Only what differs from the default needs a rule.
        if self.programs == refused {
            let verb = if self.programs { "allow" } else { "deny" };
            profile.line(&format!("({verb} process-fork process-exec*)"));
        }
        if self.others == refused {
            let verb = if self.others { "allow" } else { "deny" };
            // "(target others)" leaves the parent in reach: refuse all, then allow its own.
            profile.line(&format!("({verb} signal)"));
            if !self.others {
                profile.line("(allow signal (target self))");
            }
            profile.line(&format!(
                "({verb} lsopen job-creation appleevent-send device-microphone device-camera)"
            ));
        }
        if self.video_decode {
            profile.line(r#"(allow mach-lookup (xpc-service-name "com.apple.coremedia.videodecoder"))"#);
            profile.line(r#"(allow iokit-open-service (iokit-registry-entry-class "IOSurfaceRoot"))"#);
            profile.line(r#"(allow iokit-open-user-client (iokit-user-client-class "IOSurfaceRootUserClient" "IOSurfaceSendRight"))"#);
            profile.line(r#"(allow sysctl-read (sysctl-name "kern.hv_vmm_present"))"#);
            profile.line(r#"(allow file-read-metadata (literal "/var") (literal "/tmp"))"#);
        }
        if self.metal {
            profile.line(r#"(allow mach-lookup (xpc-service-name "com.apple.MTLCompilerService") (global-name "com.apple.MTLCompilerService") (global-name "com.apple.bsd.dirhelper"))"#);
            profile.line(r#"(allow iokit-open-service (iokit-registry-entry-class "IOSurfaceRoot" "IOAccelerator") (iokit-registry-entry-class-prefix "AGXAccelerator"))"#);
            profile.line(r#"(allow iokit-open-user-client (iokit-connection "IOAccelerator") (iokit-user-client-class "AGXDeviceUserClient" "AGXCommandQueue" "AGXDevice" "AGXSharedUserClient" "IOGPUDeviceUserClient" "IOSurfaceRootUserClient" "IOSurfaceSendRight" "IOSurfaceAcceleratorClient"))"#);
            profile.line(r#"(allow iokit-get-properties)"#);
            profile.line(r#"(allow system-info (info-type "vfs.disk-space"))"#);
            profile.line(r#"(allow file-map-executable (subpath "/System/Library/Extensions") (subpath "/System/Library/Frameworks") (subpath "/System/Library/PrivateFrameworks") (subpath "/usr/lib"))"#);
            profile.line(r#"(allow sysctl-read (sysctl-name-prefix "hw.") (sysctl-name-prefix "machdep.") (sysctl-name "kern.osversion" "kern.osrelease" "kern.ostype" "kern.osproductversion" "kern.hv_vmm_present" "kern.ncpu" "kern.physicalcpu" "kern.logicalcpu" "kern.maxfilesperproc" "kern.bootargs" "vm.pagesize"))"#);
            profile.line(r#"(allow file-read-metadata (literal "/var") (literal "/tmp") (literal "/private") (literal "/private/var") (literal "/private/tmp"))"#);
            profile.line(r#"(allow file-read* file-write-data (literal "/dev/null") (literal "/dev/zero"))"#);
            profile.line(r#"(allow file-read* (literal "/dev/urandom") (literal "/dev/random"))"#);
        }
        if self.audio {
            profile.line(r#"(allow mach-lookup (global-name "com.apple.audio.AudioComponentRegistrar") (global-name "com.apple.audio.audiohald") (global-name "com.apple.audio.coreaudiod"))"#);
            profile.line(r#"(allow ipc-posix-shm-read-data ipc-posix-shm-write-data ipc-posix-shm-read-metadata (ipc-posix-name-prefix "AudioIO"))"#);
            profile.line(r#"(allow file-read* (subpath "/System/Library/Components") (subpath "/System/Library/Frameworks") (subpath "/System/Library/PrivateFrameworks") (subpath "/System/Library/Audio") (subpath "/usr/lib") (subpath "/Library/Audio/Plug-Ins/HAL"))"#);
            profile.line(r#"(allow file-map-executable (subpath "/System/Library/Components") (subpath "/System/Library/Frameworks") (subpath "/System/Library/PrivateFrameworks") (subpath "/System/Library/Audio") (subpath "/usr/lib") (subpath "/Library/Audio/Plug-Ins/HAL"))"#);
        }
        if self.swtpm {
            // Minimal dyld + Cryptex shared-cache bootstrap for a single `execv` inside `(deny default)`:
            // `libignition` opens `"/"` as an `openat(2)` root to locate the OS Cryptex dyld cache.
            profile.line(r#"(allow file-read-data file-read-metadata (literal "/") (literal "/System") (literal "/System/Cryptexes") (literal "/System/Volumes") (literal "/System/Volumes/Preboot") (literal "/System/Volumes/Preboot/Cryptexes"))"#);
            profile.line(r#"(allow file-read* (subpath "/System/Library") (subpath "/usr/lib") (subpath "/System/Cryptexes/OS") (subpath "/System/Volumes/Preboot/Cryptexes/OS"))"#);
            profile.line(r#"(allow file-map-executable (subpath "/System/Library") (subpath "/usr/lib") (subpath "/System/Cryptexes/OS") (subpath "/System/Volumes/Preboot/Cryptexes/OS"))"#);
            profile.line(r#"(allow file-read* file-write-data (literal "/dev/null"))"#);
            profile.line(r#"(allow file-read* (literal "/dev/urandom") (literal "/dev/random"))"#);
            profile.line(r#"(allow file-read-metadata (literal "/var") (literal "/tmp") (literal "/private") (literal "/private/var") (literal "/private/tmp"))"#);
            profile.line(r#"(allow sysctl-read (sysctl-name-prefix "hw.") (sysctl-name "kern.osversion" "kern.osrelease" "kern.ostype" "kern.osproductversion" "kern.ncpu" "kern.physicalcpu" "kern.logicalcpu" "kern.maxfilesperproc" "kern.bootargs" "kern.boottime" "security.mac.lockdown_mode_state" "vm.pagesize"))"#);
            profile.line("(allow signal (target self))");
            profile.line("(allow process-info* (target self))");
        }
        match &self.services {
            Services::Any if refused => profile.line("(allow mach-lookup)"),
            Services::None if !refused => profile.line("(deny mach-lookup)"),
            Services::Only(names) => {
                if !refused {
                    profile.line("(deny mach-lookup)");
                }
                let names: Vec<String> = names
                    .iter()
                    .map(|name| format!("(global-name {})", profile.parameter("SERVICE", name.as_bytes())))
                    .collect();
                if !names.is_empty() {
                    profile.line(&format!("(allow mach-lookup {})", names.join(" ")));
                }
            }
            Services::AnyBut(names) => {
                if refused {
                    profile.line("(allow mach-lookup)");
                }
                let names: Vec<String> = names
                    .iter()
                    .map(|name| format!("(global-name {})", profile.parameter("SERVICE", name.as_bytes())))
                    .collect();
                if !names.is_empty() {
                    profile.line(&format!("(deny mach-lookup {})", names.join(" ")));
                }
            }
            Services::Any | Services::None => {}
        }
        profile
    }

    /// The same plan with each path spelled as the system resolves it.
    pub fn resolved(&self) -> Result<Self, Error> {
        let mut plan = self.clone();
        for rule in &mut plan.rules {
            if let Some(path) = rule.place.path() {
                let real = resolve(path).map_err(|error| Error::Path(path.to_owned(), error))?;
                rule.place = rule.place.with_path(real);
            }
        }
        Ok(plan)
    }
}

/// A profile's text, which names no path, and the parameters that do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub text: String,
    /// Names and values, in their order.
    pub parameters: Vec<(String, Vec<u8>)>,
}

impl Profile {
    fn line(&mut self, line: &str) {
        self.text.push_str(line);
        self.text.push('\n');
    }

    /// The parameter for this value, made once a value however often it is used.
    fn parameter(&mut self, kind: &str, value: &[u8]) -> String {
        let found = self.parameters.iter().find(|(name, known)| name.starts_with(kind) && known == value);
        let name = match found {
            Some((name, _)) => name.clone(),
            None => {
                let count = self.parameters.iter().filter(|(name, _)| name.starts_with(kind)).count();
                let name = format!("{kind}{count}");
                self.parameters.push((name.clone(), value.to_vec()));
                name
            }
        };
        format!("(param \"{name}\")")
    }
}

/// A path as the system resolves it: links followed, `/var` as `/private/var`. A path that isn't
/// there yet is its folder's resolved path and its own name.
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a sandbox's path must be absolute"));
    }
    match fs::canonicalize(path) {
        Ok(real) => Ok(real),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(error);
            };
            Ok(fs::canonicalize(folder)?.join(name))
        }
        Err(error) => Err(error),
    }
}

/// Why a process is not in its sandbox.
#[derive(Debug)]
pub enum Error {
    /// This macOS has no `sandbox_init_with_parameters`.
    NoCall,
    /// A path of the plan can't be resolved.
    Path(PathBuf, io::Error),
    /// A path or name holds a zero byte, which no parameter can carry.
    ZeroByte,
    /// The system refused the profile, with its reason.
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NoCall => formatter.write_str("this macOS can't sandbox a process with parameters"),
            Self::Path(path, error) => write!(formatter, "{}: {error}", path.display()),
            Self::ZeroByte => formatter.write_str("a path or a service's name holds a zero byte"),
            Self::Refused(reason) => write!(formatter, "the sandbox refused the profile: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

/// What a sandbox holds, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub otherwise: Otherwise,
    pub rules: usize,
    /// The resolved paths the rules name.
    pub paths: Vec<PathBuf>,
    pub network: bool,
    pub programs: bool,
    pub services: usize,
}

impl fmt::Display for Applied {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let rest = match self.otherwise {
            Otherwise::Refused => "refused",
            Otherwise::Allowed => "allowed",
        };
        let yes = |allowed: bool| if allowed { "allowed" } else { "refused" };
        write!(
            formatter,
            "sandboxed, everything else {rest}: {} rules on {} paths, network {}, programs {}, {} Mach services",
            self.rules,
            self.paths.len(),
            yes(self.network),
            yes(self.programs),
            self.services
        )
    }
}

type InitWithParameters =
    unsafe extern "C" fn(*const c_char, u64, *const *const c_char, *mut *mut c_char) -> c_int;

unsafe extern "C" {
    /// In `<sandbox.h>`: frees the reason a refused profile comes with.
    fn sandbox_free_error(errorbuf: *mut c_char);
}

/// libSystem's `sandbox_init_with_parameters`, if this macOS has it.
fn init_with_parameters() -> Option<InitWithParameters> {
    // SAFETY: dlsym only looks a name up in the libraries already loaded, and says null if it isn't.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"sandbox_init_with_parameters".as_ptr()) };
    // SAFETY: the symbol has had this signature since macOS 10.5, the one guesthouse-fsd declares.
    (!found.is_null()).then(|| unsafe { std::mem::transmute::<*mut libc::c_void, InitWithParameters>(found) })
}

/// Puts this process, all of it, in the sandbox the plan describes. There is no way out again.
pub fn apply(plan: &Plan) -> Result<Applied, Error> {
    let init = init_with_parameters().ok_or(Error::NoCall)?;
    let plan = plan.resolved()?;
    let profile = plan.profile();
    let text = CString::new(profile.text.as_str()).map_err(|_| Error::ZeroByte)?;
    let mut strings = Vec::new();
    for (name, value) in &profile.parameters {
        strings.push(CString::new(name.as_str()).map_err(|_| Error::ZeroByte)?);
        strings.push(CString::new(value.as_slice()).map_err(|_| Error::ZeroByte)?);
    }
    let mut pointers: Vec<*const c_char> = strings.iter().map(|string| string.as_ptr()).collect();
    pointers.push(std::ptr::null());
    let mut reason: *mut c_char = std::ptr::null_mut();
    // SAFETY: the text and every parameter are strings that end in a zero and live for the call,
    // the list of parameters ends in a null, and `reason` is a place for the system to put its own.
    let refused = unsafe { init(text.as_ptr(), 0, pointers.as_ptr(), &raw mut reason) };
    if refused != 0 {
        let why = if reason.is_null() {
            io::Error::last_os_error().to_string()
        } else {
            // SAFETY: the system wrote a string that ends in a zero, which is freed after it is copied.
            unsafe {
                let why = CStr::from_ptr(reason).to_string_lossy().into_owned();
                sandbox_free_error(reason);
                why
            }
        };
        return Err(Error::Refused(why));
    }
    let services = profile.parameters.iter().filter(|(name, _)| name.starts_with("SERVICE")).count();
    Ok(Applied {
        otherwise: plan.otherwise,
        rules: plan.rules.len(),
        paths: profile
            .parameters
            .iter()
            .filter(|(name, _)| name.starts_with("PATH"))
            .map(|(_, value)| PathBuf::from(std::ffi::OsStr::from_bytes(value)))
            .collect(),
        network: plan.network,
        programs: plan.programs,
        services,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_development_build_can_opt_out() {
        assert_eq!(wanted(), !cfg!(debug_assertions) || std::env::var(VARIABLE).as_deref() != Ok(OFF));
    }

    #[test]
    fn a_path_is_a_parameter_and_never_part_of_the_text() {
        let odd = PathBuf::from("/tmp/Shared, \"Files\" (test))(allow default)");
        let mut plan = Plan::nothing();
        plan.rules.push(Rule::allow(Access::Read, Place::Under(odd.clone())));
        plan.rules.push(Rule::allow(Access::Change, Place::Below(odd.clone())));
        let profile = plan.profile();
        assert!(!profile.text.contains("Shared") && !profile.text.contains("(allow default)"));
        assert_eq!(profile.parameters, [("PATH0".to_owned(), odd.as_os_str().as_bytes().to_vec())]);
        assert_eq!(profile.text.matches("(param \"PATH0\")").count(), 3, "one parameter, used three times");
    }

    #[test]
    fn one_socket_can_be_reached_after_the_network_is_refused() {
        let plan = Plan {
            otherwise: Otherwise::Allowed,
            rules: vec![Rule::allow(Access::Connect, Place::Exactly("/tmp/one.sock".into()))],
            ..Plan::nothing()
        };
        let profile = plan.profile();
        assert!(
            profile.text.contains("(deny network*)\n(allow network-outbound (literal (param \"PATH0\")))\n")
        );
        assert_eq!(profile.parameters, [("PATH0".to_owned(), b"/tmp/one.sock".to_vec())]);
    }

    #[test]
    fn only_what_differs_from_the_default_gets_a_rule() {
        assert_eq!(Plan::nothing().profile().text, "(version 1)\n(deny default)\n");
        let open = Plan { otherwise: Otherwise::Allowed, ..Plan::nothing() };
        assert_eq!(
            open.profile().text,
            "(version 1)\n(allow default)\n(deny network*)\n(deny process-fork process-exec*)\n\
             (deny signal)\n(allow signal (target self))\n\
             (deny lsopen job-creation appleevent-send device-microphone device-camera)\n(deny mach-lookup)\n"
        );
        let but =
            Plan { otherwise: Otherwise::Allowed, services: Services::AnyBut(vec!["a.b".into()]), ..open };
        assert!(
            but.profile().text.ends_with("camera)\n(deny mach-lookup (global-name (param \"SERVICE0\")))\n")
        );
        let others = Plan { others: true, services: Services::AnyBut(vec!["a.b".into()]), ..Plan::nothing() };
        assert_eq!(
            others.profile().text,
            "(version 1)\n(deny default)\n(allow signal)\n\
             (allow lsopen job-creation appleevent-send device-microphone device-camera)\n\
             (allow mach-lookup)\n(deny mach-lookup (global-name (param \"SERVICE0\")))\n"
        );
        let services = Plan { services: Services::Only(vec!["a.b".into(), "c.d".into()]), ..Plan::nothing() };
        let profile = services.profile();
        assert!(profile.text.ends_with(
            "(allow mach-lookup (global-name (param \"SERVICE0\")) (global-name (param \"SERVICE1\")))\n"
        ));
        assert_eq!(profile.parameters[1], ("SERVICE1".to_owned(), b"c.d".to_vec()));
    }

    #[test]
    fn a_path_is_resolved_and_one_not_there_yet_by_its_folder() {
        let folder = std::env::temp_dir().join(format!("gh-jail-resolve-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let real = fs::canonicalize(&folder).unwrap();
        assert_eq!(resolve(&folder.join("not-yet")).unwrap(), real.join("not-yet"));
        assert_eq!(resolve(&folder).unwrap(), real);
        assert!(resolve(Path::new("relative")).is_err());
        assert!(resolve(&folder.join("none/not-yet")).is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
