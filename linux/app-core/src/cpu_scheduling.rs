//! Optional per-VM scheduling. Keep affinity, nice values and helper threads unchanged.
use crate::context::Context;
use crate::machine::Machine;
use crate::vcpu_control::{self, Policy, Thread};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const WATCH: &str = "cpu-scheduling-watch";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scheduling {
    #[default]
    Default,
    Background,
    Automatic,
}

impl Scheduling {
    pub const ALL: [Self; 3] = [Self::Default, Self::Background, Self::Automatic];
    pub fn is_default(&self) -> bool {
        *self == Self::Default
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Facts {
    pub effective: Option<String>,
    pub pressure: bool,
}

pub fn facts(context: &Context, machine: &Machine) -> Facts {
    Facts {
        effective: if machine.cpu_scheduling.is_default() {
            None
        } else {
            vcpu_control::status::<Controller>(context, machine)
        },
        pressure: pressure(context).is_some(),
    }
}

pub fn start(context: &Context, machine: &Machine) {
    vcpu_control::start::<Controller>(context, machine);
}

pub fn run(context: &Context, id: &str, args: &[String]) -> Result<(), String> {
    vcpu_control::watch::<Controller>(context, id, args)
}

fn pressure(context: &Context) -> Option<f64> {
    parse_pressure(&fs::read_to_string(context.processes.join("pressure/cpu")).ok()?)
}

fn parse_pressure(text: &str) -> Option<f64> {
    let line = text.lines().find(|line| line.starts_with("some "))?;
    let value = line.split_whitespace().find_map(|word| word.strip_prefix("avg10="))?.parse().ok()?;
    (0.0..=100.0).contains(&value).then_some(value)
}

/// Linux /proc/PID/stat field 41, counted from state (field 3) after the command.
fn policy(stat: &str) -> Option<u32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(38)?.parse().ok()
}

const OTHER: u32 = 0;
const BATCH: u32 = 3;

#[derive(Default)]
struct Controller {
    high: u8,
    low: u8,
    background: bool,
}
impl Controller {
    fn automatic(&mut self, sample: Option<f64>) -> bool {
        let Some(value) = sample else {
            *self = Self::default();
            return false;
        };
        self.high = if value >= 8.0 { self.high.saturating_add(1) } else { 0 };
        self.low = if value < 2.0 { self.low.saturating_add(1) } else { 0 };
        if self.high >= 3 {
            self.background = true
        }
        if self.low >= 15 {
            self.background = false
        }
        self.background
    }
}

impl Policy for Controller {
    type Value = u32;
    const NAME: &'static str = WATCH;
    fn enabled(machine: &Machine) -> bool {
        !machine.cpu_scheduling.is_default()
    }
    fn read(path: &Path) -> Option<u32> {
        policy(&fs::read_to_string(path.join("stat")).ok()?)
    }
    fn write(tid: u64, value: &u32) -> bool {
        let option = match *value {
            OTHER => "--other",
            BATCH => "--batch",
            _ => return false,
        };
        Command::new("chrt")
            .args([option, "--pid", "0", &tid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    fn targets(
        &mut self,
        context: &Context,
        machine: &Machine,
        threads: &[Thread<u32>],
        elapsed: Duration,
    ) -> Result<(Vec<u32>, String), String> {
        if elapsed > Duration::from_secs(3) {
            *self = Self::default()
        }
        let (batch, why) = match machine.cpu_scheduling {
            Scheduling::Automatic => {
                let sample = pressure(context);
                let active = self.automatic(sample);
                (
                    active,
                    match sample {
                        None => "CPU pressure unavailable",
                        Some(_) if active => "Sustained host pressure",
                        Some(_) => "Waiting for host pressure",
                    },
                )
            }
            mode => {
                *self = Self::default();
                (mode == Scheduling::Background, "Manual selection")
            }
        };
        let eligible = threads.iter().filter(|t| t.original == OTHER).count();
        if eligible == 0 {
            return Err("No standard vCPU threads to manage".into());
        }
        let label = if batch { "SCHED_BATCH" } else { "SCHED_OTHER" };
        let targets =
            threads.iter().map(|t| if batch && t.original == OTHER { BATCH } else { t.original }).collect();
        Ok((targets, format!("{label} on {eligible}/{} vCPUs · {why}", threads.len())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_only_the_short_some_average() {
        assert_eq!(parse_pressure("some avg10=8.50 avg60=1.20\nfull avg10=3.00"), Some(8.5));
        for invalid in ["full avg10=8.5", "some avg10=NaN", "some avg10=-1", "some avg10=101", "some avg60=0"]
        {
            assert_eq!(parse_pressure(invalid), None);
        }
    }
    #[test]
    fn transitions_require_consecutive_samples_and_release_on_missing_data() {
        let mut control = Controller::default();
        for v in [9., 9., 7., 8., 8.] {
            assert!(!control.automatic(Some(v)))
        }
        assert!(control.automatic(Some(8.)));
        for _ in 0..14 {
            assert!(control.automatic(Some(0.)))
        }
        assert!(control.automatic(Some(2.)));
        for _ in 0..14 {
            assert!(control.automatic(Some(1.)))
        }
        assert!(!control.automatic(Some(1.)));
        for _ in 0..3 {
            control.automatic(Some(9.));
        }
        assert!(!control.automatic(None));
    }
    #[test]
    fn field_41_with_parentheses_in_the_command() {
        let stat = format!("22 (a (name)) S {} 3 0", "0 ".repeat(37));
        assert_eq!(policy(&stat), Some(BATCH));
        assert_eq!(policy("22 (bad)"), None);
    }
}
