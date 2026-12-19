// SPDX-License-Identifier: GPL-2.0-or-later
//! ARM PrimeCell PL031 Real-Time Clock (`0x0901_0000`, GIC SPI 34).

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::layout::INTID_PL031;
use crate::traits::{IrqSink, MmioDevice};

const RTCDR: u64 = 0x000;
const RTCMR: u64 = 0x004;
const RTCLR: u64 = 0x008;
const RTCCR: u64 = 0x00c;
const RTCIMSC: u64 = 0x010;
const RTCRIS: u64 = 0x014;
const RTCMIS: u64 = 0x018;
const RTCICR: u64 = 0x01c;

/// ARM PrimeCell Peripheral ID and PrimeCell ID bytes for PL031.
const PL031_IDS: [u8; 8] = [0x31, 0x10, 0x14, 0x00, 0x0d, 0xf0, 0x05, 0xb1];

struct Pl031State {
    /// Signed offset in seconds added to host `UNIX_EPOCH` seconds after a guest `RTCLR` write.
    offset_secs: i64,
    mr: u32,
    lr: u32,
    cr: u32,
    imsc: u32,
    ris: u32,
    irq_level: bool,
}

impl Pl031State {
    fn update_irq(&mut self, irq_sink: &dyn IrqSink) {
        let level = (self.ris & self.imsc) != 0;
        if level != self.irq_level {
            self.irq_level = level;
            let _ = irq_sink.set_spi(INTID_PL031, level);
        }
    }
}

/// ARM PrimeCell PL031 RTC device backed by host UTC `SystemTime`.
pub struct Pl031 {
    irq_sink: Arc<dyn IrqSink>,
    state: Mutex<Pl031State>,
}

impl Pl031 {
    pub fn new(irq_sink: Arc<dyn IrqSink>) -> Self {
        Self {
            irq_sink,
            state: Mutex::new(Pl031State {
                offset_secs: 0,
                mr: 0,
                lr: 0,
                cr: 1, // RTC starts enabled
                imsc: 0,
                ris: 0,
                irq_level: false,
            }),
        }
    }

    fn host_unix_secs() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}

impl MmioDevice for Pl031 {
    fn read(&self, offset: u64, _size: usize) -> u64 {
        let st = self.state.lock().unwrap();
        let val: u32 = match offset {
            RTCDR => {
                let now = Self::host_unix_secs().wrapping_add(st.offset_secs);
                now as u32
            }
            RTCMR => st.mr,
            RTCLR => st.lr,
            RTCCR => st.cr,
            RTCIMSC => st.imsc,
            RTCRIS => st.ris,
            RTCMIS => st.ris & st.imsc,
            0xfe0..=0xffc if offset.is_multiple_of(4) => {
                let idx = ((offset - 0xfe0) >> 2) as usize;
                u32::from(PL031_IDS[idx])
            }
            _ => 0,
        };
        u64::from(val)
    }

    fn write(&self, offset: u64, _size: usize, value: u64) {
        let mut st = self.state.lock().unwrap();
        let v = value as u32;
        match offset {
            RTCMR => {
                st.mr = v;
            }
            RTCLR => {
                st.lr = v;
                let host = Self::host_unix_secs();
                st.offset_secs = i64::from(v) - host;
            }
            RTCCR => {
                // Bit 0 enables the RTC; keep enabled when set.
                st.cr = v & 1;
            }
            RTCIMSC => {
                st.imsc = v & 1;
                st.update_irq(self.irq_sink.as_ref());
            }
            RTCICR if (v & 1) != 0 => {
                st.ris = 0;
                st.update_irq(self.irq_sink.as_ref());
            }
            _ => {}
        }
    }

    fn name(&self) -> &'static str {
        "pl031"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gic::FakeIrqSink;

    #[test]
    fn pl031_reads_host_epoch_applies_load_offset_and_reports_ids() {
        let irq = Arc::new(FakeIrqSink::new());
        let rtc = Pl031::new(irq);

        for (i, &expected) in PL031_IDS.iter().enumerate() {
            assert_eq!(rtc.read(0xfe0 + (i as u64) * 4, 4), u64::from(expected));
        }

        let host_now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as u32;
        let dr = rtc.read(RTCDR, 4) as u32;
        assert!(dr.abs_diff(host_now) <= 2, "RTCDR {dr} far from host epoch {host_now}");

        // Write RTCLR to set clock to an explicit timestamp and verify RTCDR reflects it.
        let target: u32 = 1_700_000_000;
        rtc.write(RTCLR, 4, u64::from(target));
        assert_eq!(rtc.read(RTCLR, 4) as u32, target);
        let dr2 = rtc.read(RTCDR, 4) as u32;
        assert!(dr2.abs_diff(target) <= 2, "RTCDR {dr2} did not track RTCLR {target}");
        assert_eq!(rtc.read(RTCCR, 4), 1);
    }
}
