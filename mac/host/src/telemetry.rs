// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Host memory, graphics process metrics, and per-VM resident memory telemetry.

use crate::{probe, process, store};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

const HOST_PID_FILE: &str = "host.pid";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MachineTelemetry {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub running: bool,
    pub allocated_memory_mb: u64,
    pub resident_memory_bytes: Option<u64>,
    pub graphics_memory_bytes: Option<u64>,
    pub frames_published: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TelemetrySnapshot {
    pub host_total_memory_bytes: u64,
    pub host_available_memory_bytes: u64,
    pub host_cpu_count: u32,
    pub total_guest_allocated_mb: u64,
    pub total_guest_resident_bytes: u64,
    pub machines: Vec<MachineTelemetry>,
}

fn sysctl_u64(name: &std::ffi::CStr) -> Option<u64> {
    let mut val = 0u64;
    let mut len = std::mem::size_of::<u64>();
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut val as *mut u64).cast::<libc::c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0).then_some(val)
}

fn sysctl_u32(name: &std::ffi::CStr) -> Option<u32> {
    let mut val = 0u32;
    let mut len = std::mem::size_of::<u32>();
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut val as *mut u32).cast::<libc::c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0).then_some(val)
}

/// The Mac's memory, in bytes; 0 when the system will not say.
pub fn host_total_memory_bytes() -> u64 {
    sysctl_u64(c"hw.memsize").unwrap_or(0)
}

pub fn host_available_memory_bytes() -> u64 {
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = (std::mem::size_of::<libc::vm_statistics64>() / std::mem::size_of::<libc::integer_t>())
        as libc::mach_msg_type_number_t;
    #[allow(deprecated)]
    let host = unsafe { libc::mach_host_self() };
    let rc = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            (&mut stats as *mut libc::vm_statistics64).cast::<libc::integer_t>(),
            &mut count,
        )
    };
    if rc != libc::KERN_SUCCESS {
        return 0;
    }
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    let pages = u64::from(stats.free_count)
        + u64::from(stats.inactive_count)
        + u64::from(stats.purgeable_count)
        + u64::from(stats.speculative_count);
    pages.saturating_mul(page_size)
}

pub fn process_phys_footprint(pid: i32) -> Option<u64> {
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            (&mut info as *mut libc::rusage_info_v2).cast::<libc::rusage_info_t>(),
        )
    };
    (rc == 0).then_some(info.ri_phys_footprint)
}

fn live_pid(path: &Path) -> Option<i32> {
    let pid = process::read_file(path)?;
    process::is_running(&pid).then_some(pid.pid)
}

/// Collects a snapshot of host memory pressure and per-VM memory and graphics process frame counts.
pub fn collect(machines_dir: &Path) -> Result<TelemetrySnapshot, String> {
    collect_except(machines_dir, &[])
}

/// A paused guest still holds its memory. Skip its graphics query.
pub fn collect_except(machines_dir: &Path, paused: &[String]) -> Result<TelemetrySnapshot, String> {
    let listing = store::list(machines_dir)
        .map_err(|e| format!("Cannot list machines in {}: {e}", machines_dir.display()))?;
    let host_total_memory_bytes = host_total_memory_bytes();
    let host_cpu_count = sysctl_u32(c"hw.ncpu").unwrap_or(1);
    let host_available_memory_bytes = host_available_memory_bytes();

    let mut total_guest_allocated_mb = 0u64;
    let mut total_guest_resident_bytes = 0u64;
    let mut machines = Vec::with_capacity(listing.machines.len());

    for m in listing.machines {
        let run_dir = store::run_folder(machines_dir, &m.id);
        let vm_pid = crate::vmm::live_pid(&run_dir).map(|pid| pid.pid);
        let running = vm_pid.is_some();
        let resident_memory_bytes = vm_pid.and_then(process_phys_footprint);
        let graphics_memory_bytes = running
            .then(|| live_pid(&run_dir.join(HOST_PID_FILE)).and_then(process_phys_footprint))
            .flatten();

        let control = run_dir.join("control.sock");
        let frames_published = (running && !paused.contains(&m.id) && control.exists())
            .then(|| probe::graphics_status(&control).ok())
            .flatten()
            .and_then(|stats| stats.get("published").and_then(Value::as_u64));

        if running {
            total_guest_allocated_mb = total_guest_allocated_mb.saturating_add(m.memory_mb);
            total_guest_resident_bytes = total_guest_resident_bytes
                .saturating_add(resident_memory_bytes.unwrap_or(0))
                .saturating_add(graphics_memory_bytes.unwrap_or(0));
        }

        machines.push(MachineTelemetry {
            id: m.id,
            name: m.name,
            kind: m.kind,
            running,
            allocated_memory_mb: m.memory_mb,
            resident_memory_bytes,
            graphics_memory_bytes,
            frames_published,
        });
    }

    Ok(TelemetrySnapshot {
        host_total_memory_bytes,
        host_available_memory_bytes,
        host_cpu_count,
        total_guest_allocated_mb,
        total_guest_resident_bytes,
        machines,
    })
}

/// Only the selected VM is touched, and a guest receives just the fixed read-only request.
/// The client backs off after a timeout or an older agent's "unknown operation" reply.
pub fn screen_resources(machines: &Path, id: &str, query_guest: bool) -> Result<Value, String> {
    let machine = store::find(machines, id)?;
    let run = store::run_folder(machines, id);
    let guest = if query_guest {
        machine.guest_agent.as_deref().and_then(|path| {
            crate::guest_channel::call(
                Path::new(path),
                &serde_json::json!({ "op": "resources" }),
                std::time::Duration::from_secs(3),
            )
            .ok()
        })
    } else {
        None
    };
    // The Metal timestamp counter describes the entire guest GPU on Kosmodrom's device.
    let metal_gpu_percent = (machine.kind == crate::launch::WINDOWS && machine.launch.is_some())
        .then(|| probe::graphics_gpu_busy_percent(&run.join("control.sock")))
        .flatten();
    let vmm_memory = crate::vmm::live_pid(&run).map(|pid| pid.pid).and_then(process_phys_footprint);
    let vmm_cpu_cores = if vmm_memory.is_some()
        && guest
            .as_ref()
            .is_none_or(|g| g["cpu_percent"].as_f64().is_none() && g["cpu_total_ticks"].as_u64().is_none())
    {
        crate::idle::sample_vmm_cpu_cores(machines, id, std::time::Duration::from_millis(200)).ok()
    } else {
        None
    };
    let vmm_backend = crate::vmm::detect_kind(&run).marker_name();
    Ok(serde_json::json!({
        "guest": guest, "metal_gpu_percent": metal_gpu_percent,
        "qemu_memory_bytes": vmm_memory, "qemu_cpu_cores": vmm_cpu_cores,
        "vmm_backend": vmm_backend
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::PID_FILE;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gh-telem-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    #[test]
    fn screen_reads_guest_counters_or_labels_older_agents_as_process_only() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run = store::run_folder(&machines, "win");
        fs::create_dir_all(machines.join("win")).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            machines.join("win/machine.json"),
            r#"{"name":"Windows","kind":"windows","cores":2,"memory_mb":2048,"disk":"d","firmware_code":"c","firmware_vars":"v"}"#,
        )
        .unwrap();
        let me = process::identify(std::process::id() as i32).unwrap();
        process::write_file(&run.join(PID_FILE), &me).unwrap();
        let listener = UnixListener::bind(run.join("agent.sock")).unwrap();
        let peer = std::thread::spawn(move || {
            for reply in [
                serde_json::json!({"ok":true,"cpu_percent":17,"gpu_percent":0,"memory_used_bytes":123}),
                serde_json::json!({"ok":false,"error":"Unknown operation: resources"}),
            ] {
                let (mut client, _) = listener.accept().unwrap();
                let mut request = String::new();
                BufReader::new(&client).read_line(&mut request).unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&request).unwrap(),
                    serde_json::json!({"op":"resources"})
                );
                writeln!(client, "{reply}").unwrap();
            }
        });
        let reading = screen_resources(&machines, "win", true).unwrap();
        assert_eq!(reading["guest"]["cpu_percent"], 17);
        assert_eq!(reading["guest"]["gpu_percent"], 0);
        assert_eq!(reading["guest"]["memory_used_bytes"], 123);
        assert!(reading["qemu_cpu_cores"].is_null());
        let fallback = screen_resources(&machines, "win", true).unwrap();
        assert!(fallback["guest"].is_null());
        assert!(fallback["qemu_cpu_cores"].as_f64().unwrap() >= 0.0);
        assert!(fallback["qemu_memory_bytes"].as_u64().unwrap() > 0);
        peer.join().unwrap();
    }

    #[test]
    fn reads_host_memory_and_running_vs_stopped_machine_footprints() {
        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run_win = store::run_folder(&machines, "win");
        fs::create_dir_all(machines.join("win")).unwrap();
        fs::create_dir_all(machines.join("lin")).unwrap();
        fs::create_dir_all(&run_win).unwrap();
        fs::write(
            machines.join("win/machine.json"),
            r#"{"name":"Windows 11","kind":"windows","cores":4,"memory_mb":4096,"disk":"win.img"}"#,
        )
        .unwrap();
        fs::write(
            machines.join("lin/machine.json"),
            r#"{"name":"Ubuntu","kind":"ubuntu","cores":2,"memory_mb":2048,"disk":"lin.img"}"#,
        )
        .unwrap();

        let me = process::identify(std::process::id() as i32).unwrap();
        process::write_file(&run_win.join(PID_FILE), &me).unwrap();

        let snap = collect(&machines).unwrap();
        assert!(snap.host_total_memory_bytes > 0);
        assert!(snap.host_available_memory_bytes > 0);
        assert!(snap.host_cpu_count >= 1);
        assert_eq!(snap.total_guest_allocated_mb, 4096);
        assert!(snap.total_guest_resident_bytes > 0);

        let win = snap.machines.iter().find(|m| m.id == "win").unwrap();
        assert!(win.running);
        assert!(win.resident_memory_bytes.unwrap_or(0) > 0);

        let lin = snap.machines.iter().find(|m| m.id == "lin").unwrap();
        assert!(!lin.running);
        assert_eq!(lin.resident_memory_bytes, None);
    }

    #[test]
    fn collect_and_screen_resources_sample_standalone_native_vmm() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = scratch();
        let machines = dir.0.join("Machines");
        let run = store::run_folder(&machines, "native");
        fs::create_dir_all(machines.join("native")).unwrap();
        fs::create_dir_all(&run).unwrap();
        fs::write(
            machines.join("native/machine.json"),
            r#"{"name":"Native Linux","kind":"linux","cores":4,"memory_mb":4096,"disk":"lin.img","firmware_code":"c","firmware_vars":"v"}"#,
        )
        .unwrap();
        fs::write(run.join(crate::vmm::BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();
        fs::write(run.join(crate::vmm::NATIVE_PID_FILE), format!("{}\n", std::process::id())).unwrap();

        let listener = UnixListener::bind(run.join(crate::vmm::NATIVE_CONTROL_SOCKET)).unwrap();
        let server = std::thread::spawn(move || {
            // 1 ping for collect(), 1 for screen_resources memory, 1 for sample_vmm_cpu_cores
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
                writeln!(stream, r#"{{"ok":true,"running":true}}"#).unwrap();
            }
        });

        let snap = collect(&machines).unwrap();
        let vm = snap.machines.iter().find(|m| m.id == "native").unwrap();
        assert!(vm.running);
        assert!(vm.resident_memory_bytes.unwrap_or(0) > 0);
        assert!(snap.total_guest_resident_bytes > 0);

        let resources = screen_resources(&machines, "native", false).unwrap();
        assert_eq!(resources["vmm_backend"], "guesthouse-vmm");
        assert!(resources["qemu_memory_bytes"].as_u64().unwrap() > 0);
        assert!(resources["qemu_cpu_cores"].as_f64().unwrap() >= 0.0);
        server.join().unwrap();
    }
}
