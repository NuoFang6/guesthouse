//! The plans of the Mac's helpers that are known in full.

use super::{Access, Place, Plan, Rule, Services};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Strict Seatbelt plan for `guesthouse-vmm`: starts from [`Plan::nothing`] (`(deny default)` —
/// no network, no process execution/forking, no Mach service lookups, and no general filesystem
/// reads or writes) and grants only exact `file-write-unlink` rules for each path in
/// `unlink_paths` (such as `<run_dir>/vmm.sock` and `<run_dir>/vmm.pid`).
///
/// Each path is resolved via [`super::resolve`] so parent directory symlinks (such as `/tmp` ->
/// `/private/tmp`) are canonicalized even if the leaf file does not exist yet or is a Unix socket.
pub fn vmm_strict(unlink_paths: &[&Path]) -> io::Result<Plan> {
    let mut rules = Vec::with_capacity(unlink_paths.len());
    for path in unlink_paths {
        let resolved = super::resolve(path)?;
        let rule = Rule::allow(Access::Unlink, Place::Exactly(resolved));
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    Ok(Plan { rules, ..Plan::nothing() })
}

/// Resolves `/etc/resolv.conf` to its underlying target path (typically
/// `/private/var/run/resolv.conf`), including on offline macOS hosts where `/etc/resolv.conf` is
/// a dangling symlink whose target has not yet been materialized.
fn resolv_conf_target() -> io::Result<PathBuf> {
    let resolv = Path::new("/etc/resolv.conf");
    match fs::canonicalize(resolv) {
        Ok(real) => Ok(real),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Ok(link) = fs::read_link(resolv) {
                let base = fs::canonicalize("/etc").unwrap_or_else(|_| PathBuf::from("/private/etc"));
                let joined = if link.is_absolute() { link } else { base.join(link) };
                if let Ok(resolved) = super::resolve(&joined) {
                    return Ok(resolved);
                }
            }
            super::resolve(Path::new("/private/var/run/resolv.conf"))
        }
        Err(err) => Err(err),
    }
}

/// Seatbelt plan for `guesthouse-kosm-helper net-helper` (the out-of-process `smoltcp` + BSD
/// socket NAT engine), entered after `net-sup.sock` and all `hostfwd` sockets are pre-bound.
///
/// Defaults to strict loopback isolation (`allow_loopback = false`, `allow_loopback_dns = false`).
/// Use [`net_helper_with_policy`] when the VM explicitly enables host loopback access or when
/// `/etc/resolv.conf` points at a local loopback DNS stub resolver on port 53.
pub fn net_helper(unlink_paths: &[&Path], guestfwd_sockets: &[&Path]) -> io::Result<Plan> {
    net_helper_with_policy(unlink_paths, guestfwd_sockets, false, false)
}

/// Seatbelt plan for `guesthouse-kosm-helper net-helper` with explicit host-loopback and
/// loopback-DNS policy.
///
/// Denies everything by default: no fork/exec, no Mach service lookups, no `network-bind`
/// (pre-bound TCP/UDP `hostfwd` listeners remain usable), and no arbitrary file reads, writes,
/// or Unix-socket connections. Grants outbound IPv4/IPv6 NAT networking, optional kernel-level
/// loopback port-53 exemption when `!allow_loopback && allow_loopback_dns`, `net.routetable.`
/// interface enumeration (`getifaddrs`), read-only access to `/etc/resolv.conf` and its resolved
/// target, exact `file-write-unlink` rules for resolved `unlink_paths` (e.g.
/// `<run_dir>/net-sup.sock`), and exact `network-outbound` connect rules for resolved
/// `guestfwd_sockets` (e.g. `<run_dir>/share.sock`).
pub fn net_helper_with_policy(
    unlink_paths: &[&Path],
    guestfwd_sockets: &[&Path],
    allow_loopback: bool,
    allow_loopback_dns: bool,
) -> io::Result<Plan> {
    let mut rules = Vec::with_capacity(1 + unlink_paths.len() + guestfwd_sockets.len());
    let resolv_target = resolv_conf_target()?;
    rules.push(Rule::allow(Access::Read, Place::Exactly(resolv_target)));
    for path in unlink_paths {
        let resolved = super::resolve(path)?;
        let rule = Rule::allow(Access::Unlink, Place::Exactly(resolved));
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    for path in guestfwd_sockets {
        let resolved = super::resolve(path)?;
        let rule = Rule::allow(Access::Connect, Place::Exactly(resolved));
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    Ok(Plan {
        rules,
        network: true,
        net_helper: true,
        net_helper_allow_loopback: allow_loopback,
        net_helper_allow_loopback_dns: allow_loopback_dns,
        ..Plan::nothing()
    })
}

/// Seatbelt plan for `guesthouse-kosm-helper audio-helper` (the out-of-process CoreAudio +
/// `mic.sock` PCM engine), entered after `audio-sup.sock` and `mic.sock` are bound.
///
/// Denies everything by default: no network, no fork/exec, no arbitrary file access, and no
/// foreign Mach services. Grants the minimal CoreAudio playback rules (`audio: true`),
/// metadata-only `stat` on the executable's immediate ancestor directories (needed by
/// `CFBundleGetMainBundle` inside `AudioUnitInitialize` on macOS 27.3), and exact
/// `file-write-unlink` rules for deduplicated, resolved `unlink_paths`.
pub fn audio_helper(unlink_paths: &[&Path]) -> io::Result<Plan> {
    let mut rules = Vec::with_capacity(unlink_paths.len() + 3);
    if let Ok(exe) = std::env::current_exe().and_then(|path| super::resolve(&path)) {
        for ancestor in exe.ancestors().skip(1).take(3) {
            if !ancestor.as_os_str().is_empty() && ancestor != Path::new("/") {
                let rule = Rule::allow(Access::Stat, Place::Exactly(ancestor.to_path_buf()));
                if !rules.contains(&rule) {
                    rules.push(rule);
                }
            }
        }
    }
    for path in unlink_paths {
        let resolved = super::resolve(path)?;
        let rule = Rule::allow(Access::Unlink, Place::Exactly(resolved));
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    Ok(Plan { rules, audio: true, ..Plan::nothing() })
}

/// The keeper of the graphics process: it binds its socket before it goes in, and after that it
/// only accepts on that socket, passes on the descriptors it holds, looks whether QEMU's socket has
/// closed, and at its end removes its own socket file. Of all that only the removal needs a rule.
/// `socket` should be the spelling [`super::resolve`] gives, and the keeper should remove it by
/// that spelling: a link on the way, as `/var` or `/tmp` is, would need reading.
pub fn keeper(socket: &Path) -> Plan {
    Plan { rules: vec![Rule::allow(Access::Unlink, Place::Exactly(socket.to_owned()))], ..Plan::nothing() }
}

/// How a folder helper shares its folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    /// The guest may read.
    ReadOnly,
    /// The guest may also write, make and remove files and folders below the folder, not the folder
    /// itself, and change no metadata.
    Writable,
    /// As [`Folder::Writable`], and the guest may also change modes and times below the folder, as a
    /// project's build does: macOS checks `futimens` against every kind of writing.
    Project,
}

/// `guesthouse-fsd`'s profile, rule for rule, for the folder at `root`: no network, no programs,
/// no services, nothing outside the folder, and never a file's access control list, flags, owner,
/// extended attributes or set-id bits.
pub fn folder(root: &Path, mode: Folder) -> Plan {
    let root = root.to_owned();
    let mut rules = vec![Rule::allow(Access::Read, Place::Under(root.clone()))];
    if mode != Folder::ReadOnly {
        rules.push(Rule::allow(Access::Change, Place::Below(root.clone())));
    }
    if mode == Folder::Project {
        rules.push(Rule::allow(Access::AnyWrite, Place::Below(root)));
    }
    rules.push(Rule::deny(Access::Metadata, Place::Anywhere));
    Plan { rules, ..Plan::nothing() }
}

/// The graphics process (`guesthouse-pvg-host`): entered after startup (greeting, `dlopen`,
/// socket bind, and Metal warm-up) and before consuming untrusted guest command streams.
///
/// Denies everything by default: no network, no programs, no foreign Mach services, and no
/// arbitrary reads or writes. Grants Apple Silicon Metal/IOSurface access, read-only access to
/// Apple system libraries (plus any explicit `readonly_dirs` such as a signed `.app/Contents`),
/// read/write access only inside `writable_dirs` (per-VM pipeline archive, optional trace or
/// frame-capture folders), and only the explicitly named Mach `services`.
pub fn pvg_host(writable_dirs: &[PathBuf], readonly_dirs: &[PathBuf], services: &[String]) -> Plan {
    pvg_host_with_extension_roots(writable_dirs, readonly_dirs, &[], services)
}

/// Like [`pvg_host`], additionally allowing `file-read-metadata` and literal-only
/// `file-issue-extension` on each path in `extension_only_dirs` without granting any
/// `file-read-data`, `file-write*`, or `subpath` extension access.
///
/// Used for Apple's Metal 4 binary archive staging directory
/// (`<DARWIN_USER_CACHE_DIR>/<bundle-id>/com.apple.gpuarchiver`) so `Metal.framework` can issue an
/// XPC sandbox extension to `com.apple.MTLCompilerService` while `guesthouse-pvg-host` itself
/// cannot list, read, write, or self-consume extensions for any shared system cache directory.
pub fn pvg_host_with_extension_roots(
    writable_dirs: &[PathBuf],
    readonly_dirs: &[PathBuf],
    extension_only_dirs: &[PathBuf],
    services: &[String],
) -> Plan {
    let mut rules = vec![
        Rule::allow(Access::AnyRead, Place::Under("/System/Library".into())),
        Rule::allow(Access::AnyRead, Place::Under("/usr/lib".into())),
        Rule::allow(Access::AnyRead, Place::Under("/usr/share/icu".into())),
    ];
    for dir in readonly_dirs {
        rules.push(Rule::allow(Access::AnyRead, Place::Under(dir.clone())));
    }
    for dir in writable_dirs {
        // Allow `stat`/`lstat` on ancestor components so `NSFileManager` and Metal archive setup
        // can verify parent folders exist without reading or listing them.
        push_ancestor_stats(&mut rules, dir);
        rules.push(Rule::allow(Access::AnyRead, Place::Under(dir.clone())));
        rules.push(Rule::allow(Access::AnyWrite, Place::Under(dir.clone())));
        rules.push(Rule::allow(Access::IssueExtension, Place::Under(dir.clone())));
    }
    for dir in extension_only_dirs {
        push_ancestor_stats(&mut rules, dir);
        push_unique(&mut rules, Rule::allow(Access::Stat, Place::Exactly(dir.clone())));
        push_unique(&mut rules, Rule::allow(Access::IssueExtension, Place::Exactly(dir.clone())));
    }
    rules.push(Rule::deny(Access::Metadata, Place::Anywhere));
    let services = if services.is_empty() { Services::None } else { Services::Only(services.to_vec()) };
    Plan { rules, metal: true, services, ..Plan::nothing() }
}

fn push_unique(rules: &mut Vec<Rule>, rule: Rule) {
    if !rules.contains(&rule) {
        rules.push(rule);
    }
}

fn push_ancestor_stats(rules: &mut Vec<Rule>, path: &Path) {
    for ancestor in path.ancestors().skip(1) {
        if !ancestor.as_os_str().is_empty() {
            push_unique(rules, Rule::allow(Access::Stat, Place::Exactly(ancestor.to_path_buf())));
        }
    }
}

/// Seatbelt plan for `swtpm` (virtual TPM 2.0 daemon), applied by `guesthouse-kosm-helper
/// swtpm-jail` immediately before `execv(swtpm_bin, argv)`.
///
/// Denies everything by default: zero IP networking, zero `process-fork`, zero Mach service
/// lookups, and zero arbitrary `process-exec` or filesystem access. Grants:
/// - exact `process-exec`, read, and executable-mapping on resolved `swtpm_bin`;
/// - read and executable-mapping on Apple system libraries (`/usr/lib`, `/System/Library`) and
///   each resolved directory in `extra_read_dirs` (bundled `Frameworks` or Homebrew dylibs);
/// - read on `state_dir` and write/create/unlink/mode operations strictly below `state_dir`;
/// - exact local Unix socket bind, inbound accept, create/unlink, and `chmod` on `socket_path`;
/// - exact create/write on `log_path`;
/// - metadata-only `stat` on ancestor directories while denying ACL/flags/owner/xattr/setugid
///   mutations globally.
pub fn swtpm(
    swtpm_bin: &Path,
    state_dir: &Path,
    socket_path: &Path,
    log_path: &Path,
    extra_read_dirs: &[&Path],
) -> io::Result<Plan> {
    let bin = super::resolve(swtpm_bin)?;
    let state = super::resolve(state_dir)?;
    let sock = super::resolve(socket_path)?;
    let log = super::resolve(log_path)?;

    let mut rules = Vec::with_capacity(16 + extra_read_dirs.len() * 3);
    push_ancestor_stats(&mut rules, &bin);
    push_ancestor_stats(&mut rules, &state);
    push_ancestor_stats(&mut rules, &sock);
    push_ancestor_stats(&mut rules, &log);

    push_unique(&mut rules, Rule::allow(Access::Exec, Place::Exactly(bin.clone())));
    push_unique(&mut rules, Rule::allow(Access::Read, Place::Exactly(bin.clone())));
    push_unique(&mut rules, Rule::allow(Access::MapExecutable, Place::Exactly(bin)));

    for dir in extra_read_dirs {
        let resolved = super::resolve(dir)?;
        push_ancestor_stats(&mut rules, &resolved);
        push_unique(&mut rules, Rule::allow(Access::Read, Place::Under(resolved.clone())));
        push_unique(&mut rules, Rule::allow(Access::MapExecutable, Place::Under(resolved)));
    }

    push_unique(&mut rules, Rule::allow(Access::Read, Place::Under(state.clone())));
    push_unique(&mut rules, Rule::allow(Access::AnyWrite, Place::Below(state)));

    push_unique(&mut rules, Rule::allow(Access::BindUnix, Place::Exactly(sock.clone())));
    push_unique(&mut rules, Rule::allow(Access::AcceptUnix, Place::Exactly(sock.clone())));
    push_unique(&mut rules, Rule::allow(Access::Stat, Place::Exactly(sock.clone())));
    push_unique(&mut rules, Rule::allow(Access::Change, Place::Exactly(sock.clone())));
    push_unique(&mut rules, Rule::allow(Access::WriteMode, Place::Exactly(sock)));

    push_unique(&mut rules, Rule::allow(Access::Stat, Place::Exactly(log.clone())));
    push_unique(&mut rules, Rule::allow(Access::WriteFile, Place::Exactly(log)));

    rules.push(Rule::deny(Access::Metadata, Place::Anywhere));
    Ok(Plan { rules, swtpm: true, ..Plan::nothing() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BELOW: &str = "(require-all (subpath (param \"PATH0\")) (require-not (literal (param \"PATH0\"))))";

    /// What `fsd-sandbox.h` says once its two `if`s are decided, as WRITE and METADATA decide them.
    fn fsd(write: bool, metadata: bool) -> String {
        let mut text = String::from(
            "(version 1)\n(deny default)\n(allow file-read-data file-read-metadata (subpath (param \"PATH0\")))\n",
        );
        if write {
            text += &format!("(allow file-write-data file-write-create file-write-unlink {BELOW})\n");
        }
        if metadata {
            text += &format!("(allow file-write* {BELOW})\n");
        }
        text + "(deny file-write-acl file-write-flags file-write-owner file-write-xattr file-write-setugid)\n"
    }

    #[test]
    fn the_folder_helper_s_three_modes_are_fsd_s_profile() {
        let root = Path::new("/Users/someone/Shared");
        assert_eq!(folder(root, Folder::ReadOnly).profile().text, fsd(false, false));
        assert_eq!(folder(root, Folder::Writable).profile().text, fsd(true, false));
        assert_eq!(folder(root, Folder::Project).profile().text, fsd(true, true));
        let profile = folder(root, Folder::Project).profile();
        assert_eq!(profile.parameters, [("PATH0".to_owned(), root.as_os_str().as_encoded_bytes().to_vec())]);
    }

    #[test]
    fn the_keeper_may_remove_its_socket_and_nothing_else() {
        let profile = keeper(Path::new("/private/tmp/run/host.keep")).profile();
        assert_eq!(
            profile.text,
            "(version 1)\n(deny default)\n(allow file-write-unlink (literal (param \"PATH0\")))\n"
        );
        assert_eq!(profile.parameters[0].1, b"/private/tmp/run/host.keep");
    }

    #[test]
    fn pvg_host_allows_metal_and_configured_cache_but_denies_default_and_metadata() {
        let cache = PathBuf::from("/private/tmp/gh (cache) \"1\"");
        let bundle = PathBuf::from("/Applications/Example.app/Contents");
        let plan = pvg_host(
            std::slice::from_ref(&cache),
            std::slice::from_ref(&bundle),
            &["com.ruxn.guesthouse.framesync".into()],
        );
        assert!(plan.metal);
        assert!(!plan.network);
        assert!(!plan.programs);
        assert!(!plan.others);
        let profile = plan.profile();
        assert!(profile.text.starts_with("(version 1)\n(deny default)\n"));
        assert!(!profile.text.contains("gh (cache)"));
        assert!(profile.text.contains(r#"(xpc-service-name "com.apple.MTLCompilerService")"#));
        assert!(profile.text.contains(r#"(global-name "com.apple.bsd.dirhelper")"#));
        assert!(profile.text.contains(r#"(iokit-registry-entry-class-prefix "AGXAccelerator")"#));
        assert!(profile.text.contains(r#""AGXDeviceUserClient""#));
        assert!(profile.text.contains(r#""IOSurfaceRootUserClient""#));
        assert!(profile.text.contains("(allow file-issue-extension (subpath (param \"PATH"));
        assert!(profile.text.contains("(allow file-read-metadata (literal (param \"PATH"));
        assert!(profile.text.contains(
            "(deny file-write-acl file-write-flags file-write-owner file-write-xattr file-write-setugid)\n"
        ));
        assert!(profile.text.ends_with("(allow mach-lookup (global-name (param \"SERVICE0\")))\n"));
        assert_eq!(
            profile.parameters.last(),
            Some(&("SERVICE0".into(), b"com.ruxn.guesthouse.framesync".to_vec()))
        );
        assert!(
            profile
                .parameters
                .iter()
                .any(|(k, v)| k.starts_with("PATH") && v == cache.as_os_str().as_encoded_bytes())
        );
        assert!(
            profile
                .parameters
                .iter()
                .any(|(k, v)| k.starts_with("PATH") && v == bundle.as_os_str().as_encoded_bytes())
        );

        let gpuarch =
            PathBuf::from("/private/var/folders/aa/bb/C/com.ruxn.guesthouse.pvg-host/com.apple.gpuarchiver");
        let ext_profile = pvg_host_with_extension_roots(
            std::slice::from_ref(&cache),
            &[],
            std::slice::from_ref(&gpuarch),
            &["com.ruxn.guesthouse.framesync".into()],
        )
        .profile();
        let g_param = ext_profile
            .parameters
            .iter()
            .find(|(k, v)| k.starts_with("PATH") && v == gpuarch.as_os_str().as_encoded_bytes())
            .map(|(k, _)| k.clone())
            .expect("extension-only gpuarchiver param");
        assert!(
            ext_profile
                .text
                .contains(&format!("(allow file-read-metadata (literal (param \"{g_param}\")))\n"))
        );
        assert!(
            ext_profile
                .text
                .contains(&format!("(allow file-issue-extension (literal (param \"{g_param}\")))\n"))
        );
        assert!(
            !ext_profile.text.contains(&format!("(allow file-read* (subpath (param \"{g_param}\")))")),
            "extension-only dir must never get file-read*"
        );
        assert!(
            !ext_profile.text.contains(&format!("(allow file-write* (subpath (param \"{g_param}\")))")),
            "extension-only dir must never get file-write*"
        );
        assert!(
            !ext_profile
                .text
                .contains(&format!("(allow file-issue-extension (subpath (param \"{g_param}\")))")),
            "extension-only dir must be literal-only, never subpath"
        );
    }

    #[test]
    fn vmm_strict_starts_from_nothing_and_resolves_unlink_paths() {
        let empty = vmm_strict(&[]).unwrap();
        assert_eq!(empty, Plan::nothing());
        assert_eq!(empty.profile().text, "(version 1)\n(deny default)\n");

        let dir = std::env::temp_dir().join(format!("gh-jail-vmm-strict-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real_dir = std::fs::canonicalize(&dir).unwrap();
        let sock = dir.join("vmm.sock");
        let pid = dir.join("vmm.pid");
        let dup_pid = real_dir.join("vmm.pid");

        let plan = vmm_strict(&[sock.as_path(), pid.as_path(), dup_pid.as_path()]).unwrap();
        assert!(!plan.network);
        assert!(!plan.programs);
        assert!(!plan.others);
        assert!(!plan.metal);
        assert!(!plan.video_decode);
        assert_eq!(plan.services, Services::None);
        assert_eq!(plan.rules.len(), 2);

        let profile = plan.profile();
        assert_eq!(
            profile.text,
            "(version 1)\n(deny default)\n\
             (allow file-write-unlink (literal (param \"PATH0\")))\n\
             (allow file-write-unlink (literal (param \"PATH1\")))\n"
        );
        assert_eq!(
            profile.parameters,
            [
                ("PATH0".to_owned(), real_dir.join("vmm.sock").as_os_str().as_encoded_bytes().to_vec()),
                ("PATH1".to_owned(), real_dir.join("vmm.pid").as_os_str().as_encoded_bytes().to_vec()),
            ]
        );
        assert!(vmm_strict(&[Path::new("relative/vmm.sock")]).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn net_helper_confines_unix_sockets_allows_resolv_and_deduplicates_paths() {
        let dir = std::env::temp_dir().join(format!("gh-jail-net-helper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real_dir = std::fs::canonicalize(&dir).unwrap();
        let sup = dir.join("net-sup.sock");
        let dup_sup = real_dir.join("net-sup.sock");
        let share = dir.join("share (\"guestfwd\").sock");
        let dup_share = real_dir.join("share (\"guestfwd\").sock");

        let plan =
            net_helper(&[sup.as_path(), dup_sup.as_path()], &[share.as_path(), dup_share.as_path()]).unwrap();
        assert!(plan.network);
        assert!(plan.net_helper);
        assert!(!plan.net_helper_allow_loopback);
        assert!(!plan.net_helper_allow_loopback_dns);
        assert!(!plan.programs);
        assert!(!plan.others);
        assert!(!plan.metal);
        assert!(!plan.video_decode);
        assert!(!plan.audio);
        assert_eq!(plan.services, Services::None);
        assert_eq!(plan.rules.len(), 3);

        let profile = plan.profile();
        assert!(profile.text.starts_with(
            "(version 1)\n(deny default)\n\
             (allow network-outbound (remote ip4 \"*:*\") (remote ip6 \"*:*\"))\n\
             (allow network-inbound (local udp \"*:*\"))\n(deny network-bind)\n\
             (deny network-outbound (remote ip4 \"localhost:*\") (remote ip6 \"localhost:*\"))\n"
        ));
        assert!(!profile.text.contains("(allow network*)"));
        assert!(!profile.text.contains("localhost:53"));
        assert!(profile.text.contains("(deny network-outbound (remote unix-socket))\n"));
        assert!(profile.text.contains("(deny network-bind (local unix-socket))\n"));
        assert!(profile.text.contains("(deny network-inbound (local unix-socket))\n"));
        assert!(
            profile.text.contains(
                r#"(allow file-read-metadata (literal "/etc") (literal "/private/etc/resolv.conf"))"#
            )
        );
        assert!(profile.text.contains(r#"(allow sysctl-read (sysctl-name-prefix "net.routetable."))"#));
        assert!(
            profile.text.contains("(allow file-read-data file-read-metadata (literal (param \"PATH0\")))\n")
        );
        assert!(profile.text.contains("(allow file-write-unlink (literal (param \"PATH1\")))\n"));
        assert!(profile.text.contains("(allow network-outbound (literal (param \"PATH2\")))\n"));
        assert!(!profile.text.contains("guestfwd"), "paths must stay parameterized");
        assert_eq!(
            profile.parameters[1],
            ("PATH1".to_owned(), real_dir.join("net-sup.sock").as_os_str().as_encoded_bytes().to_vec())
        );
        assert_eq!(
            profile.parameters[2],
            (
                "PATH2".to_owned(),
                real_dir.join("share (\"guestfwd\").sock").as_os_str().as_encoded_bytes().to_vec()
            )
        );

        let dns_plan = net_helper_with_policy(&[sup.as_path()], &[share.as_path()], false, true)
            .unwrap()
            .with_net_helper_udp_hostfwd_ports(&[5353, 5353, 0]);
        let dns_profile = dns_plan.profile();
        let deny_lo = dns_profile
            .text
            .find(r#"(deny network-outbound (remote ip4 "localhost:*") (remote ip6 "localhost:*"))"#);
        let allow_dns = dns_profile
            .text
            .find(r#"(allow network-outbound (remote ip4 "localhost:53") (remote ip6 "localhost:53"))"#);
        assert!(deny_lo.is_some() && allow_dns > deny_lo);
        assert_eq!(
            dns_profile
                .text
                .matches(
                    r#"(allow network-outbound (require-all (local udp "localhost:5353") (remote ip4 "localhost:*")))"#
                )
                .count(),
            1
        );

        let open_lo_plan = net_helper_with_policy(&[sup.as_path()], &[], true, false).unwrap();
        let open_lo_profile = open_lo_plan.profile();
        assert!(!open_lo_profile.text.contains("(allow network*)"));
        assert!(open_lo_profile.text.contains("(deny network-bind)\n"));
        assert!(!open_lo_profile.text.contains("localhost:*"));

        assert!(net_helper(&[Path::new("relative/net-sup.sock")], &[]).is_err());
        assert!(net_helper(&[], &[Path::new("relative/share.sock")]).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn audio_helper_enables_minimal_coreaudio_and_deduplicates_unlink_paths() {
        let dir = std::env::temp_dir().join(format!("gh-jail-audio-helper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real_dir = std::fs::canonicalize(&dir).unwrap();
        let sup = dir.join("audio-sup.sock");
        let mic = dir.join("mic.sock");
        let dup_mic = real_dir.join("mic.sock");

        let plan = audio_helper(&[sup.as_path(), mic.as_path(), dup_mic.as_path()]).unwrap();
        assert!(plan.audio);
        assert!(!plan.network);
        assert!(!plan.net_helper);
        assert!(!plan.programs);
        assert!(!plan.others);
        assert!(!plan.metal);
        assert!(!plan.video_decode);
        assert_eq!(plan.services, Services::None);

        let unlink_rules: Vec<_> = plan.rules.iter().filter(|r| r.access == Access::Unlink).collect();
        assert_eq!(unlink_rules.len(), 2);

        let profile = plan.profile();
        assert!(profile.text.starts_with("(version 1)\n(deny default)\n"));
        assert!(profile.text.contains(r#"(global-name "com.apple.audio.AudioComponentRegistrar")"#));
        assert!(profile.text.contains(r#"(global-name "com.apple.audio.audiohald")"#));
        assert!(profile.text.contains(r#"(global-name "com.apple.audio.coreaudiod")"#));
        assert!(profile.text.contains(r#"(ipc-posix-name-prefix "AudioIO")"#));
        assert!(profile.text.contains(r#"(subpath "/System/Library/Components")"#));
        assert!(profile.text.contains(r#"(subpath "/System/Library/Frameworks")"#));
        assert!(!profile.text.contains("network*"));
        assert!(!profile.text.contains("FSEvents"));
        assert!(profile.parameters.iter().any(|(k, v)| {
            k.starts_with("PATH") && v == real_dir.join("audio-sup.sock").as_os_str().as_encoded_bytes()
        }));
        assert!(profile.parameters.iter().any(|(k, v)| {
            k.starts_with("PATH") && v == real_dir.join("mic.sock").as_os_str().as_encoded_bytes()
        }));

        assert!(audio_helper(&[Path::new("relative/audio-sup.sock")]).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn swtpm_confines_exec_state_socket_log_and_denies_ip_network() {
        let dir = std::env::temp_dir().join(format!("gh-jail-swtpm-{}", std::process::id()));
        let state_dir = dir.join("tpm (\"state\")");
        let lib_dir = dir.join("Frameworks");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();
        let bin = dir.join("swtpm");
        std::fs::write(&bin, b"stub").unwrap();
        let sock = dir.join("tpm.sock");
        let log = dir.join("swtpm.log");

        let plan = swtpm(&bin, &state_dir, &sock, &log, &[lib_dir.as_path(), lib_dir.as_path()]).unwrap();
        assert!(plan.swtpm);
        assert!(!plan.network);
        assert!(!plan.net_helper);
        assert!(!plan.programs);
        assert!(!plan.others);
        assert!(!plan.metal);
        assert!(!plan.audio);
        assert!(!plan.video_decode);
        assert_eq!(plan.services, Services::None);

        let profile = plan.profile();
        assert!(profile.text.starts_with("(version 1)\n(deny default)\n"));
        assert!(!profile.text.contains("tpm (\"state\")"), "paths must stay parameterized");
        assert!(!profile.text.contains("(allow network*)"));
        assert!(!profile.text.contains("process-fork"));
        assert!(profile.text.contains("(allow process-exec (literal (param \"PATH"));
        assert!(profile.text.contains("(allow file-map-executable (literal (param \"PATH"));
        assert!(profile.text.contains("(allow network-bind (local unix-socket (literal (param \"PATH"));
        assert!(profile.text.contains("(allow network-inbound (local unix-socket (literal (param \"PATH"));
        assert!(profile.text.contains("(allow file-write-mode (literal (param \"PATH"));
        assert!(profile.text.contains("(allow file-write-data file-write-create (literal (param \"PATH"));
        assert!(profile.text.contains(
            "(deny file-write-acl file-write-flags file-write-owner file-write-xattr file-write-setugid)\n"
        ));
        assert!(
            profile.text.contains(r#"(allow file-read* (subpath "/System/Library") (subpath "/usr/lib")"#)
        );
        assert!(profile.text.contains(r#"(subpath "/System/Volumes/Preboot/Cryptexes/OS")"#));

        let real_bin = std::fs::canonicalize(&bin).unwrap();
        let real_dir = std::fs::canonicalize(&dir).unwrap();
        assert!(
            profile
                .parameters
                .iter()
                .any(|(k, v)| k.starts_with("PATH") && v == real_bin.as_os_str().as_encoded_bytes())
        );
        assert!(profile.parameters.iter().any(|(k, v)| {
            k.starts_with("PATH") && v == real_dir.join("tpm.sock").as_os_str().as_encoded_bytes()
        }));
        assert!(profile.parameters.iter().any(|(k, v)| {
            k.starts_with("PATH") && v == real_dir.join("swtpm.log").as_os_str().as_encoded_bytes()
        }));

        assert!(swtpm(Path::new("relative/swtpm"), &state_dir, &sock, &log, &[]).is_err());
        assert!(swtpm(&bin, Path::new("relative/tpm"), &sock, &log, &[]).is_err());
        assert!(swtpm(&bin, &state_dir, Path::new("relative/tpm.sock"), &log, &[]).is_err());
        assert!(swtpm(&bin, &state_dir, &sock, Path::new("relative/swtpm.log"), &[]).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
