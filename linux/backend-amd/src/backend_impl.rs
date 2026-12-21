use super::*;

impl Backend for AmdBackend {
    fn supports(card: &PciCard) -> bool {
        card.vendor == AMD_VENDOR
    }

    fn hold_freed_gpu_addresses(&self) -> Option<Duration> {
        self.hold_freed
    }

    fn survey(setup: &Setup) -> Result<DriverSurvey, Refusal> {
        // The host is the Linux kernel's amdgpu and the guest is one Adrenalin release. Those are
        // different drivers on purpose, so the pair is allowed through even though the branch names
        // differ. Any other guest release has no profile and is refused before the card is opened.
        let version = setup.guest_driver_version.to_string();
        let matches = protocol::guest_driver::GUEST_RELEASES.contains(&version.as_str());
        let host = DriverFound { version: "kernel".into(), branch: HOST_BRANCH.into() };
        let guest = DriverFound { version, branch: setup.guest_branch.clone() };
        Ok(DriverSurvey {
            host,
            guest,
            host_branch_known: true,
            guest_branch_known: matches,
            host_version_tested: matches,
            mixed_branches_tested: matches,
            card: CardLabel::Tested,
        })
    }

    fn open(setup: &Setup, _survey: &DriverSurvey) -> Result<Self, Refusal> {
        let address = setup.card_address.as_ref().map(|address| address.to_string());
        let mut backend = Self::open_card(address.as_deref())?;
        backend.facts.guest_driver_version = setup.guest_driver_version.packed();
        Ok(backend)
    }

    /// The eventfd video runs post to when they retire, when the guest is offered video.
    fn wake_descriptor(&self) -> Option<std::os::fd::RawFd> {
        self.video_wake.as_ref().map(AsRawFd::as_raw_fd)
    }

    /// A video run has retired: its fence is written now. The eventfd is emptied first, so a run
    /// that retires after the look below posts again and wakes the daemon.
    fn gpu_woke(&mut self, host: &mut dyn HostServices, now: Instant) {
        if let Some(event) = &self.video_wake {
            drain_wake(event);
        }
        self.write_video_fences(host, now);
    }

    fn facts(&self) -> &AdapterFacts {
        &self.facts
    }

    /// A card with memory of its own says what is free of it. An APU's is a small carve-out with
    /// the rest in system RAM, so what is free of the carve-out says nothing of the guest's room.
    fn card_memory_free(&self) -> Option<u64> {
        let own_memory = !self.device.info().is_apu;
        own_memory.then(|| info::read_vram_free(self.device.file()).ok()).flatten()
    }

    fn engine_time(&mut self, space: Option<SpaceId>, node: u32) -> Option<u64> {
        let node = *nodes(&self.device.info().engines).get(node as usize)?;
        let asked = self.spaces.iter().filter(|(id, _)| space.is_none_or(|space| space == **id));
        engine_time::of_files(node.ip_type, asked.map(|(_, space)| space.vm.file()))
    }

    /// The kind is the swizzle mode the guest's surface descriptor gave, so a tiled surface gets a
    /// buffer that carries the same tiling for whoever imports it.
    fn allocate_video_memory(
        &mut self,
        size: u64,
        kind: MemoryKind,
    ) -> Result<(MemoryId, u64), BackendError> {
        let buffer = protocol::tiling::host_buffer(kind.0, self.device.info().details.gfx_version);
        let alignment = self.device.info().va_alignment;
        let handle = memory::create(&self.device, size, alignment, buffer.domain, buffer.cpu_access)
            .map_err(|error| BackendError::new(format!("GEM_CREATE: {error}")))?;
        if buffer.tiling_info != 0
            && let Err(error) = memory::set_tiling(&self.device, handle, buffer.tiling_info)
        {
            memory::close(&self.device, handle);
            return Err(BackendError::new(format!("GEM_METADATA: {error}")));
        }
        let id = MemoryId(self.new_id());
        let vram_bytes = if buffer.domain & DOMAIN_VRAM != 0 { size } else { 0 };
        self.memory.insert(id, Bo { handle, origin: Origin::Made, vram_bytes, exported: false });
        Ok((id, size))
    }

    /// With [`Self::make_always_valid`] on, memory only `space` uses is made always valid on that
    /// space's own open, so its submissions needn't name it. Anything else uses the first open as
    /// before.
    fn allocate_video_memory_in(
        &mut self,
        size: u64,
        kind: MemoryKind,
        space: SpaceId,
    ) -> Result<(MemoryId, u64), BackendError> {
        self.allocate_always_valid(size, kind, space)
    }

    fn adopt_host_pages(&mut self, host_address: u64, size: u64) -> Result<MemoryId, BackendError> {
        let handle = memory::adopt_userptr(&self.device, host_address, size, false)
            .map_err(|error| BackendError::new(format!("GEM_USERPTR: {error}")))?;
        let id = MemoryId(self.new_id());
        self.memory.insert(
            id,
            Bo {
                handle,
                origin: Origin::HostPages { address: host_address, size, as_dma_buf: false },
                vram_bytes: 0,
                exported: false,
            },
        );
        Ok(id)
    }

    fn adopt_file_pages(
        &mut self,
        host_address: u64,
        size: u64,
        pages: &FilePages<'_>,
    ) -> Result<MemoryId, BackendError> {
        let Some(handle) = self.file_pages_buffer(size, pages) else {
            return self.adopt_host_pages(host_address, size);
        };
        let id = MemoryId(self.new_id());
        let origin = Origin::HostPages { address: host_address, size, as_dma_buf: true };
        self.memory.insert(id, Bo { handle, origin, vram_bytes: 0, exported: false });
        Ok(id)
    }

    fn adopt_file_pages_for_every_space(
        &mut self,
        host_address: u64,
        size: u64,
        pages: &FilePages<'_>,
    ) -> Result<MemoryId, BackendError> {
        let id = self.adopt_file_pages(host_address, size, pages)?;
        let bo = self.memory[&id];
        if let Origin::HostPages { as_dma_buf: true, .. } = bo.origin {
            match pages.file.try_clone_to_owned() {
                Ok(file) => {
                    self.pages_for_each_space.insert(bo.handle, (file, pages.ranges.clone()));
                }
                Err(error) => {
                    // Shared, every space's work would wait for the others' through it.
                    self.release_memory(id);
                    log::debug!("the pages' file couldn't be kept ({error}), so they go by their address");
                    return self.adopt_host_pages(host_address, size);
                }
            }
        }
        Ok(id)
    }

    fn release_video_memory(&mut self, host_ram_budget: u64) -> u64 {
        self.release_vram(host_ram_budget)
    }

    fn restore_video_memory(&mut self) {
        self.restore_vram();
    }

    fn release_memory(&mut self, memory: MemoryId) {
        if let Some(made) = self.always_valid_buffers.remove(&memory) {
            if let Some(bo) = self.memory.remove(&memory)
                && let Some(space) = self.spaces.get_mut(&made.space)
            {
                for address in space.vm.own_mappings(bo.handle).iter().map(|mapping| mapping.0) {
                    space.mappings.remove(&address);
                }
                space.vm.close_own(bo.handle);
            }
            return;
        }
        if let Some(bo) = self.memory.remove(&memory) {
            self.pages_for_each_space.remove(&bo.handle);
            self.cpu_views.remove(&bo.handle);
            for space in self.spaces.values_mut() {
                for address in space.vm.forget(bo.handle) {
                    log::debug!("unmapped {address:#x} as its memory was freed");
                    space.mappings.remove(&address);
                }
            }
            memory::close(&self.device, bo.handle);
        }
    }

    fn preserve_contents(
        &mut self,
        _host: &mut dyn HostServices,
        own_space: SpaceId,
        from: MemoryId,
        to: MemoryId,
        size: u64,
    ) -> Result<(), BackendError> {
        for id in [from, to] {
            self.make_plain(id, "moved at a first CPU lock").map_err(BackendError::new)?;
        }
        let buffer = |id| self.memory.get(&id).copied().ok_or_else(|| BackendError::new("no such memory"));
        let (from, to) = (buffer(from)?, buffer(to)?);
        // Once the daemon's own space has faulted nothing more is run there, so the CPU moves it.
        let dma_stopped = self.spaces.get(&own_space).is_some_and(|space| space.vm.faulted().is_some());
        let moved = if self.dma_form().is_some() && !dma_stopped {
            // A lock that fails is worse for the guest than a slow one, so the CPU has a go when the
            // engine refuses.
            self.move_with_dma(own_space, from, to, size).or_else(|reason| {
                log::warn!("the DMA engine didn't move {size:#x} bytes ({reason}), so the CPU does");
                self.move_with_cpu(from, to, size)
            })
        } else {
            self.move_with_cpu(from, to, size)
        };
        moved.map_err(|reason| BackendError::new(format!("moving {size:#x} bytes: {reason}")))
    }

    /// Linear buffers are made with CPU access, so the CPU reads them, on a discrete card too. A tiled
    /// one starts with a tile rather than its first bytes, which no caller wants.
    fn read_memory_start(
        &mut self,
        _host: &mut dyn HostServices,
        _own_space: SpaceId,
        memory: MemoryId,
        out: &mut [u8],
    ) -> Result<(), BackendError> {
        if out.len() > PAGE_BYTES {
            return Err(BackendError::new("more than a page asked for"));
        }
        self.make_plain(memory, "read by the CPU").map_err(BackendError::new)?;
        let bo = self.memory.get(&memory).ok_or_else(|| BackendError::new("no such memory"))?;
        let (handle, origin) = (bo.handle, bo.origin);
        let start = self.cpu_reach(handle, origin, 0, out.len() as u64).map_err(BackendError::new)?;
        // SAFETY: `cpu_reach` gave an address good for `out.len()` bytes, and the GPU work that wrote
        // them has retired, as the caller waited for its queues.
        unsafe { std::ptr::copy_nonoverlapping(start.cast_const(), out.as_mut_ptr(), out.len()) };
        Ok(())
    }

    /// The core's ranges are its own, not the card's. amdgpu keeps the bottom and top of its address
    /// range, so a space reaching into either is refused here rather than failing at the first map.
    fn create_address_space(&mut self, ranges: &[GpuRange]) -> Result<SpaceId, BackendError> {
        let info = self.device.info();
        if !ranges_fit(ranges, info.va_start, info.va_end) {
            return Err(BackendError::new(format!(
                "these GPU ranges reach past what the card offers, {:#x}..{:#x}",
                info.va_start, info.va_end
            )));
        }
        let space = SpaceId(self.new_id());
        let mut vm = SpaceVm::open(&self.device)
            .map_err(|error| BackendError::new(format!("opening the card for an address space: {error}")))?;
        if self.gives_way {
            vm.keep_finished();
        }
        self.spaces.insert(space, Space { ranges: ranges.to_vec(), mappings: BTreeMap::new(), vm });
        log::debug!("address space {space:?} opened");
        Ok(space)
    }

    fn destroy_address_space(&mut self, space: SpaceId) {
        // An always-valid buffer goes with its space's open.
        let gone: Vec<MemoryId> = self
            .always_valid_buffers
            .iter()
            .filter(|(_, made)| made.space == space)
            .map(|(&id, _)| id)
            .collect();
        for id in gone {
            self.always_valid_buffers.remove(&id);
            self.memory.remove(&id);
        }
        // Closing the space's open takes its VM, and all that was mapped in it, with it. While a run
        // of it is still on the card the open is kept, so that run keeps counting.
        if let Some(mut gone) = self.spaces.remove(&space)
            && gone.vm.oldest_on_card().is_some()
        {
            self.closing_vms.push(gone.vm);
        }
        if let Some(ib) = &mut self.copy_ib {
            ib.mapped_in.remove(&space);
        }
        self.prepared.retain(|_, run| run.space != space);
        self.prepared_video.retain(|_, run| run.space != space);
        self.video_starts.space_gone(space);
        if let Some(watch) = &mut self.video_close {
            watch.space_gone(space);
        }
        log::debug!("address space {space:?} closed");
    }

    fn map(&mut self, request: &MapRequest) -> Result<(), BackendError> {
        if self.always_valid_buffers.get(&request.memory).is_some_and(|made| made.space != request.space) {
            self.make_plain(request.memory, "mapped in another space").map_err(BackendError::new)?;
        }
        let Some(space) = self.spaces.get_mut(&request.space) else {
            return Err(BackendError::new("this address space is closed"));
        };
        if !space.ranges.iter().any(|range| range.contains(request.address)) {
            return Err(BackendError::new("no range holds this address"));
        }
        let overlaps = {
            let before = space.mappings.range(..request.address.saturating_add(request.length)).next_back();
            before.is_some_and(|(&start, &size)| start.saturating_add(size) > request.address)
        };
        if overlaps {
            return Err(BackendError::new("these addresses are taken"));
        }
        let Some(bo) = self.memory.get_mut(&request.memory) else {
            return Err(BackendError::new("mapping memory that does not exist"));
        };
        // Honour the request's read/write/execute and memory type, which the core now carries. When
        // the memory type is left to the backend, the older gpu_cached hint still decides caching.
        let memory_type = match request.memory_type {
            guesthouse_backend::MapMemoryType::Default => {
                if request.gpu_cached {
                    MemoryType::NonCoherent
                } else {
                    MemoryType::Uncached
                }
            }
            guesthouse_backend::MapMemoryType::NonCoherent => MemoryType::NonCoherent,
            guesthouse_backend::MapMemoryType::Coherent => MemoryType::CacheCoherent,
            guesthouse_backend::MapMemoryType::Uncached => MemoryType::Uncached,
        };
        let flags = MapFlags {
            readable: request.readable,
            writable: request.writable,
            // The command processor fetches command buffers through the guest's own mappings, and
            // amdgpu won't let it without this. The guest never asks for it, so whatever it can
            // read, the card may run.
            executable: request.executable || request.readable,
            memory_type,
        };
        let (address, offset, length) = (request.address, request.offset, request.length);
        // A space takes in a buffer every space maps through a dma-buf of its own, the first time.
        let own = match self.pages_for_each_space.get(&bo.handle) {
            Some((file, ranges)) if !space.vm.has_taken_in(bo.handle) => {
                let pages = FilePages { file: file.as_fd(), ranges: ranges.clone() };
                let made = self.udmabuf.wrap(&pages);
                if made.is_none() {
                    return Err(BackendError::new("udmabuf refused this space's own buffer of the pages"));
                }
                made
            }
            _ => None,
        };
        space
            .vm
            .map(&self.device, bo.handle, bo.origin, own, address, offset, length, flags)
            .map_err(|error| BackendError::new(format!("GEM_VA map: {error}")))?;
        space.mappings.insert(address, length);
        log::debug!("mapped {address:#x} for {length:#x} in space {:?}", request.space);
        Ok(())
    }

    fn has_zero_pages(&self) -> bool {
        true
    }

    fn map_zero(&mut self, space: SpaceId, address: u64, length: u64) -> Result<(), BackendError> {
        self.zero_pages(space, address, length, true)
    }

    fn unmap_zero(&mut self, space: SpaceId, address: u64, length: u64) -> Result<(), BackendError> {
        self.zero_pages(space, address, length, false)
    }

    fn unmap(&mut self, unmap: &UnmapRequest) -> Result<(), BackendError> {
        if !self.memory.contains_key(&unmap.memory) {
            return Err(BackendError::new("unmapping memory that does not exist"));
        }
        let Some(space) = self.spaces.get_mut(&unmap.space) else {
            return Ok(());
        };
        space.mappings.remove(&unmap.address);
        log::debug!("unmap {:#x} in space {:?}", unmap.address, unmap.space);
        space.vm.unmap(unmap.address).map_err(|error| BackendError::new(format!("GEM_VA unmap: {error}")))
    }

    fn describe_allocation(&mut self, private: &[u8]) -> AllocationShape {
        protocol::allocation::shape_on(private, self.device.info().is_apu)
    }

    /// AMD's user-mode driver reads a shared primary's data in its own layout when a fullscreen
    /// program opens it, so these surfaces get the kernel driver's data, not the daemon's record.
    fn standard_allocation_data(&mut self, surface: &StandardSurface) -> Option<Vec<u8>> {
        Some(protocol::standard::data(surface))
    }

    fn allocation_data_valid(&mut self, private: &[u8]) -> bool {
        match protocol::allocation::parse(private) {
            Ok(_) => true,
            Err(refused) => {
                log::info!("refused an allocation: {}", refused.0);
                false
            }
        }
    }

    /// The kernel driver writes nothing back into private data the guest built.
    fn finish_allocation_data(&mut self, _private: &mut [u8], _size: u64) {}

    fn finish_queue_data(&mut self, queue: u32, private: &mut [u8], serial: u32) -> Result<(), BackendError> {
        queue_checked(queue, serial, private)
    }

    /// The answer is in the escape's own header. The trait has no status to return beside it.
    fn escape(&mut self, process: u32, data: &mut [u8], _books: &GuestBooks<'_>) {
        // Read before the answer is written, as that goes into the same buffer.
        let session_over = self.video_close.is_some() && video_close::says_a_session_is_over(data);
        answer_escape(process, data, self.video.as_mut());
        if session_over {
            self.end_video_sessions_without_context();
        }
    }

    fn adapter_answer(&mut self, query: &VendorQuery<'_>, out: &mut Vec<u8>) -> Option<Status> {
        answer_query(self.device.info(), query, out)
    }

    fn registry_value(&mut self, name: &RegistryName, asked_type: u32) -> Option<RegistryValue> {
        registry_answer(name, &self.facts.name, asked_type, !self.gl_copies)
    }

    fn gpu_clock(&mut self) -> Result<u64, BackendError> {
        self.device.gpu_clock().map_err(|error| BackendError::new(format!("timestamp: {error}")))
    }

    /// The guest's AMD driver writes the counter's own ticks into timestamp queries, so the
    /// calibration gives those and their rate, not nanoseconds.
    fn gpu_timestamp_clock(&mut self) -> Result<GpuClock, BackendError> {
        let (ticks, hertz) =
            self.device.gpu_ticks().map_err(|error| BackendError::new(format!("timestamp: {error}")))?;
        Ok(GpuClock { hertz, ticks })
    }

    fn sync_drm_fd(&mut self) -> Option<std::os::fd::BorrowedFd<'_>> {
        Some(std::os::fd::AsFd::as_fd(self.device.file()))
    }

    fn export_memory(&mut self, memory: MemoryId, _size: u64) -> Result<OwnedFd, BackendError> {
        self.make_plain(memory, "exported").map_err(BackendError::new)?;
        let bo = self
            .memory
            .get_mut(&memory)
            .ok_or_else(|| BackendError::new("exporting memory that does not exist"))?;
        let fd = memory::export(&self.device, bo.handle)
            .map_err(|error| BackendError::new(format!("PRIME export: {error}")))?;
        bo.exported = true;
        Ok(fd)
    }

    fn context_allowed(&mut self, node: u32, _client_hint: u32) -> bool {
        node < self.facts.node_count
    }

    /// The kernel driver writes nothing back into a context's private data, so it is only checked.
    fn context_data_valid(&mut self, process: u32, node: u32, private: &[u8]) -> bool {
        context_taken(process, node, private)
    }

    /// A process that ends sends no escape for the video sessions it had open, so they end here as
    /// that escape would end them: in the books, and in the firmware for the sessions whose context
    /// buffer is gone, if the daemon closes sessions. Its queues' sessions are closed as its queues
    /// go.
    fn process_gone(&mut self, process: u32) {
        self.video_contexts.process_gone(process);
        if let Some(video) = &mut self.video {
            video.process_gone(process);
        }
        self.end_video_sessions_without_context();
    }

    fn context_made(&mut self, process: u32, node: u32) {
        if self.is_video_node(node) {
            self.video_contexts.made(process);
        }
    }

    /// A process whose last context on the video node goes can't run any video work, so its video
    /// sessions are over, and end as at [`Self::process_gone`]. A guest's driver sends no escape for
    /// them when a program drops its device without ending them.
    fn context_gone(&mut self, process: u32, node: u32) {
        if !self.is_video_node(node) || !self.video_contexts.gone(process) {
            return;
        }
        if let Some(video) = &mut self.video {
            video.process_gone(process);
        }
        self.end_video_sessions_without_context();
    }

    fn all_processes_gone(&mut self) {
        self.video_contexts.clear();
        if let Some(video) = &mut self.video {
            video.all_gone();
        }
        // The core has closed the queues and spaces of a guest that restarted by now. What a
        // session left besides them goes here.
        self.video_starts.all_gone();
        if let Some(watch) = &mut self.video_close {
            watch.all_gone();
        }
    }

    fn start_work(&mut self, _host: &mut dyn HostServices, work: &Work<'_>) -> WorkStart {
        let Some((node, mut ibs, compute)) = submission_read(self.device.info(), work) else {
            return WorkStart::QueueFailed;
        };
        if ibs.is_empty() || !work.may_run || work.queue_failed {
            return WorkStart::Finished;
        }
        let Some(space) = self.spaces.get_mut(&work.space) else {
            log::warn!("work for a space that isn't here");
            return WorkStart::QueueFailed;
        };
        if let Some(ib) = space.vm.first_unmapped(&ibs).or_else(|| space.vm.first_unmapped(&compute)) {
            log::warn!(
                "work on engine family {} in space {:?} reads {:#x} for {:#x} bytes, which isn't mapped \
                 there, so it isn't run",
                node.ip_type,
                work.space,
                ib.address,
                ib.bytes
            );
            return WorkStart::QueueFailed;
        }
        if node.ip_type == HW_IP_DMA
            && let Some(reach) = guest_reach::unmapped_dma_reach(&self.memory, &space.vm, &ibs)
        {
            log::warn!(
                "work on the DMA engine in space {:?} names {:#x} for {:#x} bytes, which isn't all mapped \
                 there, so it isn't run",
                work.space,
                reach.address,
                reach.bytes
            );
            return WorkStart::QueueFailed;
        }
        if node.ip_type == info::HW_IP_VCN_ENC {
            // Before anything below can send the guest's own command buffers: see `video_ib`.
            return self.start_video(work, &ibs);
        }
        let card = self.device.info();
        let writer = fence_ib::writer_for(node.ip_type, card.details.gfx_version.0)
            .filter(|_| space.vm.holds(work.fence_gpu_address, FENCE_BYTES));
        if !compute.is_empty() && (node.ip_type != HW_IP_GFX || writer.is_none()) {
            log::warn!(
                "work on engine family {} with buffers for the compute engine isn't run",
                node.ip_type
            );
            return WorkStart::QueueFailed;
        }
        if let Some(writer) = writer {
            // While others wait for the card, the space sends one run at a time and pauses between.
            let space = if self.gives_way {
                let now = Instant::now();
                if self.judged_at.is_none_or(|at| now.saturating_duration_since(at) >= JUDGE_EVERY) {
                    self.judged_at = Some(now);
                    settle_shares(&mut self.spaces, &mut self.own_ends);
                }
                let Some(space) = self.spaces.get_mut(&work.space) else { return WorkStart::QueueFailed };
                if !space.vm.may_send(node.ip_type) {
                    return WorkStart::Busy;
                }
                space
            } else {
                space
            };
            // The card writes the fence itself when the run is through, so nothing waits here.
            let written =
                space.vm.fence_writer(card.va_alignment, writer, work.fence_gpu_address, work.fence_value);
            return match written {
                Ok(Some((slot, last))) => {
                    self.note_run(work, node.ip_type, &ibs);
                    ibs.push(last);
                    let doorbell = self.new_id();
                    let fence =
                        GuestFence { queue: work.queue, address: work.fence, value: work.fence_value };
                    let (space, ip_type) = (work.space, node.ip_type);
                    self.prepared.insert(doorbell, PreparedRun { space, ip_type, ibs, compute, slot, fence });
                    WorkStart::Started { doorbell, work: 1 }
                }
                Ok(None) => WorkStart::Busy,
                Err(error) => {
                    log::warn!("work on engine family {} not run: {error}", node.ip_type);
                    WorkStart::QueueFailed
                }
            };
        }
        // An engine with no fence writer is waited for here, and the core then completes the fence.
        self.note_run(work, node.ip_type, &ibs);
        let Some(space) = self.spaces.get_mut(&work.space) else {
            return WorkStart::QueueFailed;
        };
        let ran = space.vm.run(node.ip_type, Some(work.queue), &ibs, self.patience);
        self.waited_for(work, node.ip_type, ran)
    }

    /// amdgpu's CS call is the doorbell, and it can fail.
    fn ring_doorbell(&mut self, _queue: u32, doorbell: u64) -> Result<Doorbell, BackendError> {
        if let Some(run) = self.prepared_video.remove(&doorbell) {
            return self.ring_video(doorbell, run);
        }
        let Some(run) = self.prepared.remove(&doorbell) else {
            return Err(BackendError::new("no run was prepared for this doorbell"));
        };
        let Some(space) = self.spaces.get_mut(&run.space) else {
            return Err(BackendError::new("the run's address space has closed"));
        };
        match send(&mut space.vm, &run) {
            Ok(()) => Ok(Doorbell::Rung),
            // amdgpu refuses a submission while pages it lists are moving, and takes it later.
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                self.prepared.insert(doorbell, run);
                Ok(Doorbell::NotYet)
            }
            Err(error) => {
                space.vm.drop_fence_writer(run.slot);
                if reset::os_error(&error) == Some(libc::ETIME)
                    && let Some(keeper) = &mut self.ib_dump
                {
                    keeper.keep_for(run.fence.queue, run.fence.value, "ETIME", Instant::now());
                }
                Err(BackendError::new(format!("engine family {}: {error}", run.ip_type)))
            }
        }
    }

    fn work_sent(&self) -> u64 {
        space_vm::runs_sent()
    }

    /// From each space's sync objects, which only the kernel signals. A space that has gone took
    /// its runs with it: the core closes one only once the runs sent before have ended.
    fn work_ended(&mut self) -> u64 {
        let sent = space_vm::runs_sent();
        let mut oldest = self.spaces.values_mut().filter_map(|space| space.vm.oldest_on_card()).min();
        self.closing_vms.retain_mut(|vm| match vm.oldest_on_card() {
            Some(number) => {
                oldest = Some(oldest.map_or(number, |oldest| oldest.min(number)));
                true
            }
            None => false,
        });
        oldest.map_or(sent, |number| number - 1)
    }

    fn take_fault(&mut self) -> Option<SpaceId> {
        self.lost_runs.take()
    }

    fn close_queue(&mut self, queue: u32) {
        self.close_video_session(queue);
        for space in self.spaces.values_mut() {
            space.vm.forget_queue(queue);
        }
        let unsent: Vec<u64> = self
            .prepared
            .iter()
            .filter(|(_, run)| run.fence.queue == queue)
            .map(|(&doorbell, _)| doorbell)
            .collect();
        for doorbell in unsent {
            if let Some(run) = self.prepared.remove(&doorbell)
                && let Some(space) = self.spaces.get_mut(&run.space)
            {
                space.vm.drop_fence_writer(run.slot);
            }
        }
        let unsent: Vec<u64> = self
            .prepared_video
            .iter()
            .filter(|(_, run)| run.fence.queue == queue)
            .map(|(&doorbell, _)| doorbell)
            .collect();
        for doorbell in unsent {
            if let Some(run) = self.prepared_video.remove(&doorbell)
                && let Some(space) = self.spaces.get_mut(&run.space)
            {
                space.vm.drop_video_slot(run.slot);
            }
        }
    }

    /// Video runs are looked at every time, as their fences are the host's to write and a guest
    /// waits on them frame by frame. Runs on the other engines write their own fences, and are
    /// looked at now and then for ones the kernel ended early.
    fn poll_work(&mut self, host: &mut dyn HostServices, now: Instant) {
        self.write_video_fences(host, now);
        if self.looked_at_runs.is_some_and(|last| now.saturating_duration_since(last) < LOOK_AT_RUNS_EVERY) {
            return;
        }
        self.looked_at_runs = Some(now);
        for (&id, space) in &mut self.spaces {
            let lost = space.vm.take_lost(|fence| lost_runs::lost(host, fence));
            let lost = stand_in_for_lost_runs(host, lost);
            self.lost_runs.looked_at(id, &lost);
            if let (Some(keeper), Some(run)) = (&mut self.ib_dump, lost.first()) {
                keeper.keep_for(run.fence.queue, run.fence.value, "hung", now);
            }
        }
        if let Some(keeper) = &mut self.ib_dump {
            keeper.now_and_then(now);
        }
    }

    /// A run can take seconds on a small card, and several can be waiting on it.
    fn work_patience(&self) -> Option<std::time::Duration> {
        Some(Patience::RUN.hung)
    }

    fn start_staging_copy(&mut self, _host: &mut dyn HostServices, copy: &StagingCopy) -> StagingStart {
        StagingStart::Finished(match self.copy_staging(copy) {
            Ok(()) => Status::SUCCESS,
            Err(reason) => {
                log::warn!("a copy to the screen failed: {reason}");
                Status::UNSUCCESSFUL
            }
        })
    }

    /// A tiled frame goes by the DMA engine, which the card holds until the guest's runs that draw
    /// it are done. Only runs already sent are waited for this way: one the guest has yet to let go
    /// of may wait for a later message, which the daemon can't read while it waits here.
    fn copy_staging_after(
        &mut self,
        _host: &mut dyn HostServices,
        copy: &StagingCopy,
        after: &[(u64, u64)],
        wait: Duration,
    ) -> Option<Status> {
        let plan = TiledCopy::of(copy, self.device.info().details.gfx_version)?;
        let mut sync_files = Vec::new();
        for &(fence, value) in after {
            let found =
                self.spaces.values().find_map(|space| match space.vm.sync_files_reaching(fence, value) {
                    Ok(found) => found,
                    Err(error) => {
                        screen_copy::handover_failed(&error);
                        None
                    }
                });
            sync_files.extend(found?);
        }
        let status = match self.copy_with_dma_after(copy, &plan, &sync_files, wait)? {
            Ok(true) => {
                self.after_copy(copy);
                Status::SUCCESS
            }
            Ok(false) => {
                log::debug!("a copy to the screen is still on the card after {wait:?}, and lands late");
                Status::SUCCESS
            }
            Err(reason) => {
                log::warn!("a copy to the screen failed: {reason}");
                Status::UNSUCCESSFUL
            }
        };
        Some(status)
    }

    /// Finished when it returns.
    fn start_slot_copy(&mut self, _host: &mut dyn HostServices, copy: &SlotCopy) -> StagingStart {
        self.finish_slot_copy(copy)
    }

    /// A tiled surface is copied by the DMA engine, which takes any start inside it.
    fn tiled_bytes(&self, surface: &SurfaceShape, _x: u64, _y: u64) -> Option<u64> {
        self.dma_form()?;
        let layout = protocol::tiling::Layout::of(surface.tiling?);
        let gfx = self.device.info().details.gfx_version;
        sdma_copy::surface_bytes(surface.pitch, surface.height, layout.swizzle_mode, gfx)
    }

    fn poll_staging_copy(&mut self, _host: &mut dyn HostServices, _now: Instant) -> Option<Status> {
        Some(Status::UNSUCCESSFUL)
    }
}
