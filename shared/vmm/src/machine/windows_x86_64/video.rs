// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A Windows host's screen for the guest beside the firmware's framebuffer: Hyper-V's, with `--video hyperv`.

use std::io;
use std::sync::Arc;

use super::address_leaves;
use super::vmbus::Vmbus;
use crate::devices::ramfb::RamFb;
use crate::devices::vmbus::hvvideo::HvVideo;
use crate::hypervisor::whp::WhpStage2Mapper;
use crate::machine::{MachineConfig, VideoCard};
use crate::mem::GuestMemory;

/// Puts the screen on the VMBus and starts its thread, if the machine is to have one. A process that confines itself
/// has to do this before, as the video memory is made here.
pub(super) fn add(
    cfg: &MachineConfig,
    mem: &GuestMemory,
    mapper: &Arc<WhpStage2Mapper>,
    vmbus: Option<&Vmbus>,
    ramfb: Option<&Arc<RamFb>>,
) -> Result<(), String> {
    if cfg.video != VideoCard::HyperV {
        return Ok(());
    }
    let vmbus = vmbus.ok_or("--video hyperv needs --hyperv on")?;
    let ramfb = ramfb.ok_or("--video hyperv needs --frame-sock")?;
    // The guest puts the video memory there, and has the PC's own addresses. The part above 4 GiB may be past the last
    // of them.
    let [_, widths] = address_leaves();
    let limit = 1u64.checked_shl(widths.eax & 0xff).unwrap_or(u64::MAX);
    let windows = vmbus.windows().into_iter().filter(|window| window.end <= limit).collect();
    let failed = |e: io::Error| format!("make the screen: {e}");
    let video = HvVideo::new(Arc::clone(ramfb), mem, Arc::clone(mapper) as _, windows).map_err(failed)?;
    video.start_worker().map_err(failed)?;
    // The bus keeps it from here on, and closes it before the guest's memory goes.
    vmbus.add(video).map_err(|e| format!("put the screen on the VMBus: {e}"))
}
