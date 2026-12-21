//! Memory one space alone uses, made always valid on that space's own open: see
//! [`AmdBackend::make_always_valid`].

use crate::space_vm::{Origin, always_valid_key};
use crate::{ALWAYS_VALID_VARIABLE, AmdBackend, Bo, memory, protocol};
use guesthouse_backend::{Backend, BackendError, MemoryId, MemoryKind, SpaceId};

/// What an always-valid buffer is, to make a plain one like it when it has to move.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AlwaysValidBuffer {
    pub(crate) space: SpaceId,
    pub(crate) size: u64,
    pub(crate) alignment: u64,
    pub(crate) buffer: protocol::tiling::HostBuffer,
}

/// An always-valid buffer becomes a plain one on the first open, its content copied and
/// its mappings made again at the same addresses, before anything outside its space reaches it.
impl AmdBackend {
    /// Makes memory that one process's space alone is expected to use always valid in that space's
    /// own open of the card, so its submissions needn't list it: amdgpu walks every listed buffer at
    /// each submission, and a game lists hundreds. The daemon calls this unless it was started with
    /// [`ALWAYS_VALID_VARIABLE`] off. Such a buffer can't be exported or reached from another open, so
    /// the first time anything else needs it (another space maps it, the CPU reads or moves it, or it
    /// is exported) it is copied by the DMA engine into a plain buffer on the first open, and its
    /// mappings are made again at the same addresses.
    pub fn make_always_valid(&mut self) {
        log::info!(
            "memory one space alone uses is made always valid there ({ALWAYS_VALID_VARIABLE}=0 turns it off)"
        );
        self.always_valid = true;
    }

    /// Makes memory only `space` uses always valid on that space's own open, or as before if it can't.
    pub(crate) fn allocate_always_valid(
        &mut self,
        size: u64,
        kind: MemoryKind,
        space: SpaceId,
    ) -> Result<(MemoryId, u64), BackendError> {
        // A buffer made here must be able to move to the first open later, which only the DMA
        // engine does, so without it memory is made as before.
        if !self.always_valid || self.dma_form().is_none() || !self.spaces.contains_key(&space) {
            return self.allocate_video_memory(size, kind);
        }
        let buffer = protocol::tiling::host_buffer(kind.0, self.device.info().details.gfx_version);
        let alignment = self.device.info().va_alignment;
        let vm = &mut self.spaces.get_mut(&space).ok_or_else(|| BackendError::new("no such space"))?.vm;
        let made = memory::create_with(
            vm.file(),
            size,
            alignment,
            buffer.domain,
            buffer.cpu_access,
            memory::CREATE_VM_ALWAYS_VALID,
        );
        let handle = match made {
            Ok(handle) => handle,
            Err(error) => {
                log::debug!("an always-valid buffer was refused ({error}), so this one is made as before");
                return self.allocate_video_memory(size, kind);
            }
        };
        if buffer.tiling_info != 0
            && let Err(error) = memory::set_tiling(vm.file(), handle, buffer.tiling_info)
        {
            memory::close(vm.file(), handle);
            return Err(BackendError::new(format!("GEM_METADATA: {error}")));
        }
        vm.adopt_own(handle);
        let id = MemoryId(self.new_id());
        let vram_bytes = if buffer.domain & memory::DOMAIN_VRAM != 0 { size } else { 0 };
        self.memory.insert(
            id,
            Bo { handle: always_valid_key(handle), origin: Origin::AlwaysValid, vram_bytes, exported: false },
        );
        self.always_valid_buffers.insert(id, AlwaysValidBuffer { space, size, alignment, buffer });
        Ok((id, size))
    }

    pub(crate) fn make_plain(&mut self, id: MemoryId, why: &str) -> Result<(), String> {
        let Some(made) = self.always_valid_buffers.get(&id).copied() else { return Ok(()) };
        let key = self.memory.get(&id).ok_or("no such memory")?.handle;
        // Work of the space's own that is still on the card may use the buffer.
        let waited = std::time::Instant::now();
        loop {
            let vm = &mut self.spaces.get_mut(&made.space).ok_or("the buffer's space has closed")?.vm;
            if vm.oldest_on_card().is_none() {
                break;
            }
            if waited.elapsed() > std::time::Duration::from_secs(2) {
                return Err(format!("an always-valid buffer couldn't move ({why}): its space stayed busy"));
            }
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        let plain = memory::create(
            &self.device,
            made.size,
            made.alignment,
            made.buffer.domain,
            made.buffer.cpu_access,
        )
        .map_err(|error| format!("GEM_CREATE: {error}"))?;
        if made.buffer.tiling_info != 0
            && let Err(error) = memory::set_tiling(&self.device, plain, made.buffer.tiling_info)
        {
            memory::close(&self.device, plain);
            return Err(format!("GEM_METADATA: {error}"));
        }
        let vram_bytes = if made.buffer.domain & memory::DOMAIN_VRAM != 0 { made.size } else { 0 };
        let from = Bo { handle: key, origin: Origin::AlwaysValid, vram_bytes, exported: false };
        let to = Bo { handle: plain, origin: Origin::Made, vram_bytes, exported: false };
        if self.dma_form().is_none() {
            memory::close(&self.device, plain);
            return Err("an always-valid buffer can't move without the DMA engine".into());
        }
        if let Err(reason) = self.move_with_dma(made.space, from, to, made.size) {
            memory::close(&self.device, plain);
            return Err(format!("moving an always-valid buffer ({why}): {reason}"));
        }
        let Some(space) = self.spaces.get_mut(&made.space) else {
            memory::close(&self.device, plain);
            return Err("the buffer's space has closed".into());
        };
        if let Err(error) = space.vm.move_own_to(&self.device, key, plain) {
            memory::close(&self.device, plain);
            return Err(format!("moving an always-valid buffer's mappings ({why}): {error}"));
        }
        self.memory.insert(id, to);
        self.always_valid_buffers.remove(&id);
        log::debug!(
            "an always-valid buffer of {:#x} bytes in space {} made plain, as it was {why}",
            made.size,
            made.space.0
        );
        Ok(())
    }
}
