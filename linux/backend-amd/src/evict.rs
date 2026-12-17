//! Moving guest video memory off an AMD card while the VM is paused, without root privileges.
//!
//! `AMDGPU_GEM_OP_SET_PLACEMENT` sets each unexported VRAM buffer's preferred and allowed domains
//! to `DOMAIN_GTT` (host RAM), and an SDMA NOP submission on the owning render-node file makes
//! `amdgpu` validate and migrate those buffers out of VRAM. On resume, placement is set back to
//! `DOMAIN_VRAM` (for which `amdgpu` automatically keeps `DOMAIN_GTT` as a fallback when the card
//! is full), so the guest's next submission brings its buffers back to VRAM seamlessly.

use crate::copy_ib::{self, CopyIb};
use crate::info::HW_IP_DMA;
use crate::memory::{self, DOMAIN_GTT, DOMAIN_VRAM, GemHandle, MapFlags, MemoryType};
use crate::space_vm::{Origin, always_valid_handle};
use crate::submit::{self, Context, Ib, Syncobj, wait_eventfd};
use crate::{AmdBackend, Bo};
use guesthouse_backend::{MemoryId, SpaceId};
use std::collections::BTreeMap;
use std::io;

/// Eight zero dwords: an SDMA NOP packet aligned to the engine's 8-dword fetch block.
const SDMA_NOP_IB: [u32; 8] = [0; 8];
/// Maximum plain handles listed per eviction submission (well under kernel's 131072 BO-list cap).
const EVICT_BO_CHUNK: usize = 4096;
/// How long to wait for one eviction submission to finish migrating buffers to GTT.
const EVICT_WAIT_MS: i32 = 30_000;

/// Buffers whose placement was moved to GTT for the current pause, and the primary-open context
/// used to submit the plain-buffer eviction NOP.
#[derive(Debug, Default)]
pub(crate) struct EvictedBuffers {
    items: Vec<(MemoryId, u64)>,
    device_ctx: Option<Context>,
    device_ib_mapped: bool,
}

impl EvictedBuffers {
    pub(crate) fn destroy(&mut self, device: &crate::device::Device) {
        if let Some(ctx) = self.device_ctx.take() {
            ctx.destroy(device);
        }
    }
}

/// Partitioned eviction plan: plain buffers on the primary open, and always-valid buffers per space.
struct Plan {
    plain: Vec<(MemoryId, GemHandle, u64)>,
    by_space: BTreeMap<SpaceId, Vec<(MemoryId, GemHandle, u64)>>,
    total_bytes: u64,
}

impl AmdBackend {
    /// Moves eligible VRAM allocations to GTT within `host_ram_budget`, returning moved bytes.
    pub(crate) fn release_vram(&mut self, host_ram_budget: u64) -> u64 {
        self.finish_copy_on_card();
        let plan = self.build_evict_plan();
        if plan.total_bytes == 0 || plan.total_bytes > host_ram_budget {
            return 0;
        }
        if let Err(error) = self.ensure_copy_ib() {
            log::warn!("skipping VRAM release while paused: {error}");
            return 0;
        }

        // Update placement on every candidate buffer first so no submission pulls an imported
        // buffer back into VRAM while another open is evicting.
        let mut moved_records: Vec<(MemoryId, u64)> = Vec::new();
        let mut plain_handles: Vec<GemHandle> = Vec::with_capacity(plan.plain.len());
        let mut moved_bytes: u64 = 0;

        for (id, handle, size) in plan.plain {
            match memory::set_placement(&self.device, handle, DOMAIN_GTT) {
                Ok(()) => {
                    moved_records.push((id, DOMAIN_VRAM));
                    plain_handles.push(handle);
                    moved_bytes = moved_bytes.saturating_add(size);
                }
                Err(error) => {
                    log::debug!("skipping VRAM eviction of plain buffer {}: {error}", id.0);
                }
            }
        }

        let mut spaces_to_submit: Vec<SpaceId> = Vec::new();
        for (space_id, list) in plan.by_space {
            let Some(space) = self.spaces.get(&space_id) else { continue };
            let mut any_in_space = false;
            for (id, real_handle, size) in list {
                match memory::set_placement(space.vm.file(), real_handle, DOMAIN_GTT) {
                    Ok(()) => {
                        moved_records.push((id, DOMAIN_VRAM));
                        moved_bytes = moved_bytes.saturating_add(size);
                        any_in_space = true;
                    }
                    Err(error) => {
                        log::debug!(
                            "skipping VRAM eviction of space {} buffer {}: {error}",
                            space_id.0,
                            id.0
                        );
                    }
                }
            }
            if any_in_space {
                spaces_to_submit.push(space_id);
            }
        }

        if moved_records.is_empty() {
            return 0;
        }

        // Trigger the actual TTM migrations via SDMA NOP submissions.
        if !plain_handles.is_empty()
            && let Err(error) = self.submit_device_evict(&plain_handles)
        {
            log::warn!("VRAM release on primary open failed, restoring placement: {error}");
            self.evicted.items = moved_records;
            self.restore_vram();
            return 0;
        }

        for space_id in spaces_to_submit {
            if let Err(error) = self.run_dma(space_id, &[], &SDMA_NOP_IB) {
                log::warn!("VRAM release in space {} failed, restoring placement: {error}", space_id.0);
                self.evicted.items = moved_records;
                self.restore_vram();
                return 0;
            }
        }

        self.evicted.items = moved_records;
        moved_bytes
    }

    /// Restores `DOMAIN_VRAM` preference on every still-live buffer moved by [`Self::release_vram`].
    pub(crate) fn restore_vram(&mut self) {
        let items = std::mem::take(&mut self.evicted.items);
        for (id, domain) in items {
            let Some(&bo) = self.memory.get(&id) else { continue };
            let result = match bo.origin {
                Origin::Made => memory::set_placement(&self.device, bo.handle, domain),
                Origin::AlwaysValid => {
                    let Some(av) = self.always_valid_buffers.get(&id) else { continue };
                    let Some(space) = self.spaces.get(&av.space) else { continue };
                    memory::set_placement(space.vm.file(), always_valid_handle(bo.handle), domain)
                }
                Origin::HostPages { .. } => continue,
            };
            if let Err(error) = result {
                log::warn!("restoring VRAM placement for buffer {}: {error}", id.0);
            }
        }
    }

    fn build_evict_plan(&self) -> Plan {
        let mut plain = Vec::new();
        let mut by_space: BTreeMap<SpaceId, Vec<(MemoryId, GemHandle, u64)>> = BTreeMap::new();
        let mut total_bytes: u64 = 0;

        for (&id, &Bo { handle, origin, vram_bytes, exported }) in &self.memory {
            if vram_bytes == 0 || exported {
                continue;
            }
            match origin {
                Origin::Made => {
                    plain.push((id, handle, vram_bytes));
                    total_bytes = total_bytes.saturating_add(vram_bytes);
                }
                Origin::AlwaysValid => {
                    let Some(av) = self.always_valid_buffers.get(&id) else { continue };
                    let Some(space) = self.spaces.get(&av.space) else { continue };
                    if space.vm.faulted().is_some() {
                        continue;
                    }
                    by_space.entry(av.space).or_default().push((id, always_valid_handle(handle), vram_bytes));
                    total_bytes = total_bytes.saturating_add(vram_bytes);
                }
                Origin::HostPages { .. } => {}
            }
        }
        Plan { plain, by_space, total_bytes }
    }

    fn ensure_copy_ib(&mut self) -> io::Result<()> {
        if self.copy_ib.is_none() {
            let alignment = self.device.info().va_alignment;
            self.copy_ib = Some(CopyIb::make(&self.device, alignment)?);
        }
        Ok(())
    }

    fn submit_device_evict(&mut self, handles: &[GemHandle]) -> io::Result<()> {
        if self.evicted.device_ctx.is_none() {
            self.evicted.device_ctx = Some(Context::create(&self.device)?);
        }
        let ib = self.copy_ib.as_mut().expect("ensured above");
        let ib_handle = ib.handle();
        if !self.evicted.device_ib_mapped {
            let flags = MapFlags {
                readable: true,
                writable: false,
                executable: true,
                memory_type: MemoryType::Uncached,
            };
            memory::map(&self.device, ib_handle, copy_ib::ADDRESS, 0, ib.size(), flags)?;
            self.evicted.device_ib_mapped = true;
        }
        let bytes = ib.write(&SDMA_NOP_IB)?;
        let ib_desc = Ib { address: copy_ib::ADDRESS, bytes };
        let ctx = self.evicted.device_ctx.as_ref().expect("created above");

        for chunk in handles.chunks(EVICT_BO_CHUNK) {
            let mut list = Vec::with_capacity(chunk.len() + 1);
            list.extend_from_slice(chunk);
            list.push(ib_handle);
            let sync = Syncobj::create(&self.device)?;
            let run = (|| -> io::Result<()> {
                let event = sync.arm_eventfd(&self.device)?;
                submit::submit_all(&self.device, ctx, HW_IP_DMA, &[ib_desc], &list, None, &sync)?;
                if !wait_eventfd(&event, EVICT_WAIT_MS)? {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for eviction submission",
                    ));
                }
                Ok(())
            })();
            sync.destroy(&self.device);
            run?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdma_nop_ib_is_eight_zero_dwords() {
        assert_eq!(SDMA_NOP_IB.len(), 8);
        assert!(SDMA_NOP_IB.iter().all(|&word| word == 0));
    }

    const _: () = {
        assert!(EVICT_BO_CHUNK + 1 < 131_072);
    };
}
