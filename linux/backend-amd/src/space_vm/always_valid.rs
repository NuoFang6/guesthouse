//! A space's buffers made always valid on its own open, which no submission lists: see
//! [`crate::AmdBackend::make_always_valid`].

use super::{ALWAYS_VALID_BIT, SpaceVm, step};
use crate::device::Device;
use crate::memory::{self, GemHandle, MapFlags};
use std::io;

/// One mapping of a buffer here: its address, its place in the buffer, its length, and how it was
/// mapped.
pub type OwnMapping = (u64, u64, u64, MapFlags);

impl SpaceVm {
    /// Notes a buffer made always valid on this open, by its handle here.
    pub fn adopt_own(&mut self, handle: GemHandle) {
        self.own_handles.insert(handle);
    }

    /// Every mapping here of the always-valid buffer `key`: address, place, length and
    /// how it was mapped.
    pub fn own_mappings(&self, key: GemHandle) -> Vec<OwnMapping> {
        let placed = self.books.placed_of(key).into_iter();
        placed
            .filter_map(|(address, offset, length)| {
                self.own_flags.get(&address).map(|&flags| (address, offset, length, flags))
            })
            .collect()
    }

    /// Takes back every mapping of the always-valid buffer `key` and lets it go.
    pub fn close_own(&mut self, key: GemHandle) {
        for address in self.forget(key) {
            log::debug!("unmapped {address:#x} of an always-valid buffer");
        }
        let handle = GemHandle(key.0 & !ALWAYS_VALID_BIT);
        if self.own_handles.remove(&handle) {
            memory::close(&self.file, handle);
        }
    }

    /// Moves every mapping here of the always-valid buffer `key` onto `plain`, a buffer on `device`
    /// with the same content, at the same addresses, and lets the always-valid buffer go. Each
    /// mapping moves in one GEM_VA replace, so its range is never left unmapped. If one fails, those
    /// already moved go back and `plain` isn't kept here, so the space is as it was.
    pub fn move_own_to(&mut self, device: &Device, key: GemHandle, plain: GemHandle) -> io::Result<()> {
        let own = GemHandle(key.0 & !ALWAYS_VALID_BIT);
        let mappings = self.own_mappings(key);
        if !mappings.is_empty() {
            let shared =
                memory::export(device, plain).map_err(|error| step("handing the buffer over", error))?;
            let taken =
                memory::import(&self.file, &shared).map_err(|error| step("taking the buffer in", error))?;
            let file = &self.file;
            let moved = replace_all(&mappings, own, taken, |handle, &(address, offset, length, flags)| {
                memory::replace(file, handle, address, offset, length, flags)
            });
            if let Err(error) = moved {
                memory::close(&self.file, taken);
                return Err(step("moving a mapping", error));
            }
            self.note_moved(plain, taken, &mappings);
        }
        if self.own_handles.remove(&own) {
            memory::close(&self.file, own);
        }
        Ok(())
    }

    /// Notes that `mappings`, of an always-valid buffer, are now of `plain`, a buffer on the first
    /// open taken in here as `taken`. The next submission lists it.
    fn note_moved(&mut self, plain: GemHandle, taken: GemHandle, mappings: &[OwnMapping]) {
        for &(address, offset, length, _) in mappings {
            self.books.remove(address);
            self.own_flags.remove(&address);
            self.books.add(plain, taken, address, offset, length);
        }
        self.lists.mark_stale();
    }
}

/// Maps `to` over each of `mappings`, which are of `from`, with `replace`. If one fails, those
/// already done are mapped back to `from`, so all of them move or none do.
pub(super) fn replace_all(
    mappings: &[OwnMapping],
    from: GemHandle,
    to: GemHandle,
    mut replace: impl FnMut(GemHandle, &OwnMapping) -> io::Result<()>,
) -> io::Result<()> {
    for (done, mapping) in mappings.iter().enumerate() {
        if let Err(error) = replace(to, mapping) {
            for back in &mappings[..done] {
                if let Err(undo) = replace(from, back) {
                    log::warn!("GEM_VA replace back at {:#x}: {undo}", back.0);
                }
            }
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
