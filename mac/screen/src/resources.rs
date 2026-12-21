// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Resource card samples. The screen ticker reads macOS counters. A separate worker
//! waits for the guest agent so a slow guest cannot stall input or host readings.

use crate::ffi::{GHScreenUIPtr, cstr};
use guesthouse_core::{store, telemetry};
use libc::c_int;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

const UNAVAILABLE: &str = "—";

#[repr(C)]
#[derive(Default)]
pub struct HostSample {
    cpu_busy: u64,
    cpu_total: u64,
    memory_used: u64,
    memory_total: u64,
    gpu_percent: f64,
}

unsafe extern "C" {
    fn gh_screen_host_resources(out: *mut HostSample);
}

impl HostSample {
    pub fn read() -> Self {
        let mut sample = Self::default();
        unsafe { gh_screen_host_resources(&mut sample) }
        sample
    }
}

#[derive(Clone, Copy)]
struct Ticks {
    busy: u64,
    total: u64,
}

fn cpu_percent(previous: &mut Option<Ticks>, current: Option<Ticks>) -> Option<f64> {
    let old = std::mem::replace(previous, current)?;
    let new = current?;
    let total = new.total.checked_sub(old.total)?;
    let busy = new.busy.checked_sub(old.busy)?;
    (total > 0 && busy <= total).then(|| 100.0 * busy as f64 / total as f64)
}

fn valid_percent(value: Option<f64>) -> Option<f64> {
    value.filter(|v| (0.0..=100.0).contains(v))
}

fn percent(value: Option<f64>) -> String {
    valid_percent(value).map_or_else(|| UNAVAILABLE.to_owned(), |v| format!("{v:.0}%"))
}

fn decimal(n: f64, precision: usize) -> String {
    format!("{n:.precision$}").trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn gib(bytes: u64) -> String {
    decimal(bytes as f64 / (1_u64 << 30) as f64, 1)
}

fn memory(used: Option<u64>, total: Option<u64>) -> Option<String> {
    let (used, total) = (used?, total?);
    (total > 0 && used <= total).then(|| format!("{} / {} GiB", gib(used), gib(total)))
}

pub struct Readings {
    pub gpu: String,
    pub cpu: String,
    pub ram: String,
}

impl Readings {
    fn host(sample: HostSample, prev: &mut Option<Ticks>) -> Self {
        let ticks =
            (sample.cpu_total > 0).then_some(Ticks { busy: sample.cpu_busy, total: sample.cpu_total });
        Self {
            gpu: percent(Some(sample.gpu_percent)),
            cpu: percent(cpu_percent(prev, ticks)),
            ram: memory(Some(sample.memory_used), Some(sample.memory_total))
                .unwrap_or_else(|| UNAVAILABLE.to_owned()),
        }
    }

    fn guest(vm: &Value, prev: &mut Option<Ticks>, assigned_mb: u64) -> Self {
        let guest = &vm["guest"];
        let ticks = guest["cpu_busy_ticks"]
            .as_u64()
            .zip(guest["cpu_total_ticks"].as_u64())
            .map(|(busy, total)| Ticks { busy, total });
        let delta = cpu_percent(prev, ticks);
        let cpu = valid_percent(guest["cpu_percent"].as_f64()).or(delta);
        let metal = valid_percent(vm["metal_gpu_percent"].as_f64());
        Self {
            gpu: metal.map_or_else(
                || percent(guest["gpu_percent"].as_f64()),
                |v| format!("{}% · Metal", decimal(v, 2)),
            ),
            cpu: cpu.map_or_else(
                || {
                    vm["qemu_cpu_cores"]
                        .as_f64()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map_or_else(|| UNAVAILABLE.to_owned(), |v| format!("{v:.2} cores · QEMU"))
                },
                |v| percent(Some(v)),
            ),
            ram: memory(guest["memory_used_bytes"].as_u64(), guest["memory_total_bytes"].as_u64())
                .or_else(|| vm["qemu_memory_bytes"].as_u64().map(|b| format!("{} GiB · QEMU", gib(b))))
                .unwrap_or_else(|| format!("{} GiB assigned", gib(assigned_mb.saturating_mul(1 << 20)))),
        }
    }
}

pub struct ResourceMonitor {
    visible: bool,
    generation: u64,
    previous_host: Option<Ticks>,
    guest: Readings,
    assigned_mb: u64,
    next_sample: Instant,
    requests: Option<SyncSender<u64>>,
    replies: Receiver<(u64, Readings)>,
}

impl ResourceMonitor {
    pub fn new(machine: &store::Machine) -> Self {
        let (requests, worker) = mpsc::sync_channel(0);
        let (sender, replies) = mpsc::channel();
        let assigned_mb = machine.memory_mb;
        let has_agent = machine.guest_agent.is_some();
        let id = machine.id.clone();
        let machines = PathBuf::from(&machine.folder);
        thread::Builder::new()
            .name("guesthouse-screen-resources".into())
            .spawn(move || {
                let Some(machines) = machines.parent() else { return };
                let mut last_generation = None;
                let mut previous = None;
                let mut retry_guest = Instant::now();
                while let Ok(generation) = worker.recv() {
                    if last_generation != Some(generation) {
                        previous = None;
                        retry_guest = Instant::now();
                        last_generation = Some(generation);
                    }
                    let ask = has_agent && Instant::now() >= retry_guest;
                    let sample = telemetry::screen_resources(machines, &id, ask).unwrap_or(Value::Null);
                    if ask && sample["guest"].is_null() {
                        retry_guest = Instant::now() + Duration::from_secs(30);
                    }
                    if sender
                        .send((generation, Readings::guest(&sample, &mut previous, assigned_mb)))
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .ok();
        Self {
            visible: false,
            generation: 0,
            previous_host: None,
            guest: Readings::guest(&Value::Null, &mut None, assigned_mb),
            assigned_mb,
            next_sample: Instant::now(),
            requests: Some(requests),
            replies,
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.generation = self.generation.wrapping_add(1);
        self.previous_host = None;
        self.guest = Readings::guest(&Value::Null, &mut None, self.assigned_mb);
        self.next_sample = Instant::now();
        if visible {
            self.request_guest();
        }
    }

    pub fn active_generation(&self) -> Option<u64> {
        self.visible.then_some(self.generation)
    }

    fn request_guest(&mut self) {
        if Instant::now() >= self.next_sample
            && self.requests.as_ref().is_some_and(|s| s.try_send(self.generation).is_ok())
        {
            self.next_sample = Instant::now() + Duration::from_secs(2);
        }
    }

    pub fn update(&mut self, generation: u64, sample: HostSample) -> Option<(Readings, &Readings)> {
        if self.active_generation() != Some(generation) {
            return None;
        }
        for (generation, guest) in self.replies.try_iter() {
            if generation == self.generation {
                self.guest = guest;
            }
        }
        self.request_guest();
        Some((Readings::host(sample, &mut self.previous_host), &self.guest))
    }

    pub fn stop(&mut self) {
        self.set_visible(false);
        self.requests.take();
    }
}

pub fn refresh(monitor: &Mutex<ResourceMonitor>, ui: GHScreenUIPtr, fps: c_int) {
    let Some(generation) = monitor.lock().unwrap().active_generation() else { return };
    let host = HostSample::read();
    let fields = {
        let mut monitor = monitor.lock().unwrap();
        let Some((mac, guest)) = monitor.update(generation, host) else { return };
        [cstr(&mac.gpu), cstr(&guest.gpu), cstr(&mac.cpu), cstr(&guest.cpu), cstr(&mac.ram), cstr(&guest.ram)]
    };
    unsafe {
        crate::ffi::gh_screen_ui_set_resource_readings(
            ui,
            fields[0].as_ptr(),
            fields[1].as_ptr(),
            fields[2].as_ptr(),
            fields[3].as_ptr(),
            fields[4].as_ptr(),
            fields[5].as_ptr(),
            fps,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interval_cpu_and_memory_reject_reset_or_invalid_counters() {
        let mut ticks = None;
        let mut sample = |busy, total| cpu_percent(&mut ticks, Some(Ticks { busy, total }));
        assert_eq!(sample(10, 20), None);
        assert_eq!(sample(15, 40), Some(25.0));
        assert_eq!(sample(2, 4), None);
        assert_eq!(sample(20, 5), None);
        assert_eq!(memory(Some(20), Some(2)), None);
        assert_eq!(percent(Some(110.0)), UNAVAILABLE);
    }

    #[test]
    fn guest_and_process_fallbacks_have_distinct_units() {
        let mut v = json!({"guest": {"cpu_percent": 20, "gpu_percent": 13,
            "memory_used_bytes": 1073741824u64, "memory_total_bytes": 2147483648u64},
            "metal_gpu_percent": 0.08, "qemu_cpu_cores": 1.25, "qemu_memory_bytes": 536870912});
        let rows = Readings::guest(&v, &mut None, 2048);
        assert_eq!(rows.gpu, "0.08% · Metal");
        assert_eq!(rows.cpu, "20%");
        assert_eq!(rows.ram, "1 / 2 GiB");
        v["guest"] = Value::Null;
        v["metal_gpu_percent"] = Value::Null;
        let rows = Readings::guest(&v, &mut None, 2048);
        assert_eq!(rows.gpu, UNAVAILABLE);
        assert_eq!(rows.cpu, "1.25 cores · QEMU");
        assert_eq!(rows.ram, "0.5 GiB · QEMU");
        assert_eq!(Readings::guest(&Value::Null, &mut None, 2048).ram, "2 GiB assigned");
    }
}
