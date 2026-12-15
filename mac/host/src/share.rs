// SPDX-License-Identifier: GPL-2.0-or-later
//! Shared folder keys, path validation, and per-start Windows drive-mapping sticks.

use crate::driver_update::carrier::{self, RUN_FILE, SHARED_FOLDER};
use crate::install::windows::{STATUS_BYTES, STATUS_FILE};
use crate::store;
use guesthouse_share_core::{SHARE_ADDRESS, SHARE_KEY_FILE};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const KEY_BYTES: usize = 24;
const EXPLORER_WAIT_SECONDS: u32 = 90;

/// Returns whether `key` is safe to put in a WebDAV URL path (`1..=128` ASCII alphanumerics).
pub fn is_valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 128 && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Reads an existing valid `share.key` in `machine_folder`, if present.
pub fn existing_share_key(machine_folder: &Path) -> Option<String> {
    let key = fs::read_to_string(machine_folder.join(SHARE_KEY_FILE)).ok()?;
    let trimmed = key.trim();
    is_valid_key(trimmed).then(|| trimmed.to_owned())
}

/// Returns `machine_folder`'s persistent `share.key`, creating it (`0o600`) on first use.
pub fn share_key(machine_folder: &Path) -> io::Result<String> {
    let path = machine_folder.join(SHARE_KEY_FILE);
    if let Some(existing) = existing_share_key(machine_folder) {
        return Ok(existing);
    }
    let mut raw = [0u8; KEY_BYTES];
    File::open("/dev/urandom")?.read_exact(&mut raw)?;
    let key: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
        Ok(mut file) => {
            file.write_all(format!("{key}\n").as_bytes())?;
            Ok(key)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => existing_share_key(machine_folder)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid existing share.key")),
        Err(err) => Err(err),
    }
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Returns a user-facing refusal message if `folder` cannot be safely shared with a guest.
pub fn share_problem(
    support_dir: Option<&Path>,
    machines: &[store::Machine],
    folder: &str,
) -> Option<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    share_problem_with_home(home.as_deref(), support_dir, machines, folder)
}

pub(crate) fn share_problem_with_home(
    home: Option<&Path>,
    support_dir: Option<&Path>,
    machines: &[store::Machine],
    folder: &str,
) -> Option<String> {
    let candidate = Path::new(folder);
    if folder.is_empty() || !candidate.is_dir() {
        return Some(format!("{folder} is missing. Choose another shared folder in the settings."));
    }
    let folder_real = real(candidate);
    if folder_real == Path::new("/") {
        return Some("Cannot share the Mac's root folder with a guest.".to_owned());
    }
    if let Some(home_real) = home.map(real) {
        if folder_real == home_real || home_real.starts_with(&folder_real) {
            return Some(
                "A guest can change anything inside its shared folder, so it cannot be your home folder or contain it."
                    .to_owned(),
            );
        }
        if let Ok(rel) = folder_real.strip_prefix(&home_real)
            && let Some(first) = rel.components().next()
        {
            let name = first.as_os_str().to_string_lossy();
            if name.starts_with('.') || name == "Library" {
                return Some("Cannot share a hidden folder or your Library folder with a guest.".to_owned());
            }
        }
    }
    if let Some(support_real) = support_dir.map(real)
        && (folder_real.starts_with(&support_real) || support_real.starts_with(&folder_real))
    {
        return Some(
            "The shared folder cannot overlap Guesthouse's own application support folder.".to_owned(),
        );
    }
    for machine in machines {
        let mut protected = vec![PathBuf::from(&machine.disk)];
        for extra in &machine.extra_disks {
            protected.push(PathBuf::from(&extra.path));
        }
        if let Some(launch) = &machine.launch {
            protected.push(launch.firmware_vars.clone());
            protected.push(launch.firmware_code.clone());
        }
        for file in protected {
            if !file.as_os_str().is_empty() && real(&file).starts_with(&folder_real) {
                return Some(format!(
                    "The shared folder holds {}, which {} starts from. Choose a folder that holds no machine's disk or firmware files.",
                    file.display(),
                    machine.name
                ));
            }
        }
    }
    None
}

/// Builds the PowerShell script run by `GuesthouseStart` to raise WebDAV's 50 MB default limit and
/// map `http://10.0.2.4/<key>/` as a network drive for the active Explorer user.
pub fn windows_share_script(key: &str) -> Result<String, String> {
    if !is_valid_key(key) {
        return Err("Invalid share key.".to_owned());
    }
    let address = guesthouse_share_core::share_address(key);
    let result = SHARED_FOLDER.result_line();
    Ok(r#"# Guesthouse: maps the shared WebDAV folder for the signed-in user on Windows.
param([string]$Drive)
$Address = '@ADDRESS@'
$Key = '@KEY@'
$Result = '@RESULT@'
$Params = 'HKLM:\SYSTEM\CurrentControlSet\Services\WebClient\Parameters'
try {
  if ((Get-ItemProperty $Params -ErrorAction SilentlyContinue).FileSizeLimitInBytes -ne -1) {
    Set-ItemProperty $Params FileSizeLimitInBytes -1 -Type DWord
    Stop-Service WebClient -Force -ErrorAction SilentlyContinue
  }
  Start-Service WebClient -ErrorAction SilentlyContinue
} catch {}

$User = ''
for ($i = 0; $i -lt @WAIT@; $i++) {
  $User = (Get-Process explorer -IncludeUserName -ErrorAction SilentlyContinue | Select-Object -First 1).UserName
  if ($User) { break }
  Start-Sleep -Seconds 1
}
if (-not $User) {
  "$Result failed 0xnouser"
  exit 0
}

$Map = "if (-not (net use | Select-String -SimpleMatch '$Key')) { net use * $Address /persistent:no }"
$Action = New-ScheduledTaskAction -Execute conhost.exe -Argument "--headless powershell.exe -NoProfile -Command `"$Map`""
$Principal = New-ScheduledTaskPrincipal -UserId $User -LogonType Interactive
Register-ScheduledTask -TaskName gpupv-share -Action $Action -Principal $Principal -Force | Out-Null
Start-ScheduledTask -TaskName gpupv-share
for ($i = 0; $i -lt 40 -and (Get-ScheduledTask gpupv-share).State -ne 'Ready'; $i++) {
  Start-Sleep -Milliseconds 500
}
$Code = (Get-ScheduledTaskInfo gpupv-share).LastTaskResult
Unregister-ScheduledTask -TaskName gpupv-share -Confirm:$false -ErrorAction SilentlyContinue
if ($Code -eq 0) { "$Result ok" } else { "$Result failed $Code" }
"#
    .replace("@ADDRESS@", &address)
    .replace("@KEY@", key)
    .replace("@RESULT@", &result)
    .replace("@WAIT@", &EXPLORER_WAIT_SECONDS.to_string()))
}

/// Builds a fresh `share-stick.img` inside `run_dir` so `GuesthouseStart` maps the Windows share
/// once for this boot. Never reuse across boots (`GHSTAT.TXT` must start empty).
pub fn prepare_windows_share_stick(run_dir: &Path, key: &str, now_seconds: u64) -> Result<PathBuf, String> {
    let script = windows_share_script(key)?;
    let run_txt = carrier::text(&carrier::request_id(now_seconds, "share"), &[SHARED_FOLDER])?;
    fs::create_dir_all(run_dir).map_err(|e| format!("Cannot make run folder: {e}"))?;
    let staging = run_dir.join("share-stick-files");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("Cannot stage share stick: {e}"))?;

    let status_path = staging.join(STATUS_FILE);
    let run_path = staging.join(RUN_FILE);
    let script_path = staging.join(SHARED_FOLDER.file);
    let write_res = fs::write(&status_path, vec![0u8; STATUS_BYTES])
        .and_then(|()| fs::write(&run_path, run_txt.as_bytes()))
        .and_then(|()| fs::write(&script_path, script.as_bytes()))
        .map_err(|e| format!("Cannot write share stick files: {e}"));
    if let Err(err) = write_res {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let image = run_dir.join("share-stick.img");
    let files = [status_path, run_path, script_path];
    let made = crate::install::stick::make(&image, &files);
    let _ = fs::remove_dir_all(&staging);
    made.map(|()| image)
}

/// Returns the WebDAV URL base (`10.0.2.4`) re-exported for convenience.
pub const fn webdav_host() -> &'static str {
    SHARE_ADDRESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_state_core::common::State;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("gh-mac-share-{name}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn share_key_is_created_once_and_kept_across_calls() {
        let dir = Scratch::new("key");
        let first = share_key(&dir.0).unwrap();
        assert!(is_valid_key(&first));
        assert!(first.len() >= 32);
        let second = share_key(&dir.0).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn share_problem_refuses_home_hidden_library_support_and_machine_files() {
        let dir = Scratch::new("rules");
        let home = dir.0.join("user");
        let docs = home.join("Documents/Shared");
        let hidden = home.join(".ssh");
        let library = home.join("Library/Caches");
        let support = dir.0.join("Support");
        let outside = dir.0.join("Games");
        let machine_dir = support.join("Machines/win");
        for p in [&docs, &hidden, &library, &outside, &machine_dir] {
            fs::create_dir_all(p).unwrap();
        }
        let ext_disk = outside.join("win.img");
        fs::write(&ext_disk, "").unwrap();
        let machines = vec![store::Machine {
            id: "win".into(),
            name: "Windows 11".into(),
            kind: "windows".into(),
            cores: 4,
            memory_mb: 8192,
            disk: ext_disk.display().to_string(),
            disk_flush: Default::default(),
            frames: None,
            qmp: None,
            clipboard: None,
            guest_agent: None,
            state: State::Off,
            folder: machine_dir.display().to_string(),
            startable: false,
            modes: vec![],
            remote_view: false,
            clipboard_shared: false,
            sound: true,
            start_with_pc: false,
            memory_give_back: false,
            tso: false,
            pause_on_sleep: false,
            remote_port: None,
            shared_folder: None,
            shared_folder_read_only: false,
            shared_folder_virtiofs: false,
            shared_folder_project_files: false,
            virtiofs_folder: None,
            share_address: None,
            throwaway: false,
            delete_when_stopped: false,
            auto_snapshot: false,
            disk_folder: None,
            extra_disks: vec![],
            network: Default::default(),
            remote_desktop: None,
            ssh: None,
            tpm: false,
            secure_boot: false,
            allow_mcp: false,
            launch: None,
        }];

        let check = |p: &Path| {
            share_problem_with_home(Some(&home), Some(&support), &machines, &p.display().to_string())
        };
        assert!(check(&dir.0.join("missing")).is_some());
        assert!(check(Path::new("/")).is_some());
        assert!(check(&home).is_some());
        assert!(check(&dir.0).is_some(), "contains home");
        assert!(check(&hidden).is_some());
        assert!(check(&library).is_some());
        assert!(check(&support).is_some());
        assert!(check(&outside).is_some(), "contains win.img");
        assert_eq!(check(&docs), None);
    }

    #[test]
    fn windows_share_script_embeds_key_and_webdav_address() {
        let script = windows_share_script("abc123").unwrap();
        assert!(script.contains("http://10.0.2.4/abc123/"));
        assert!(script.contains("FileSizeLimitInBytes"));
        assert!(script.contains("guesthouse: shared-folder"));
        assert!(script.contains("\"$Result ok\""));
        assert!(windows_share_script("").is_err());
        assert!(windows_share_script("bad/key").is_err());
    }
}
