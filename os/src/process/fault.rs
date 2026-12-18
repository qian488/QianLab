use core::fmt::Write;

use crate::ata::ReadMode;
use crate::memory::{BackingId, Memory, OUT_OF_FRAMES, PAGE_SIZE};
#[cfg(smp_scheduler_lab)]
use crate::memory::{CopiedDiskFilePage, PreparedDiskFilePage, ProbedSwapReclaim};
#[cfg(smp_performance_lab)]
use crate::smp::performance;
use crate::user::Task;
use crate::vmem::{self, FaultResolution};
use crate::Serial;

use super::{
    swap, DiskRead, FilePageWait, Processes, State, CAPACITY, EFAULT, EINVAL, EIO, ENOMEM,
};

impl Processes {
    pub(super) fn resolve_fault(
        &mut self,
        memory: &mut Memory,
        index: usize,
        address: u64,
        error: u64,
    ) -> bool {
        let async_swap = self.swap_in_mode != swap::Mode::Sync;
        let mut retried_read = false;
        loop {
            let process = self.slots[index].as_ref().expect("faulting process");
            let task = process.task.as_ref().expect("faulting task");
            let pid = process.pid;
            let swapped = (!async_swap)
                .then(|| task.swap_in(memory, &mut self.disk, address, error))
                .flatten();
            match swapped {
                Some(Ok(())) => {
                    #[cfg(smp_scheduler_lab)]
                    crate::smp::address_space::bump(task.root(), "swap-in");
                    return true;
                }
                Some(Err(-16)) => return true,
                Some(Err(EIO)) if !retried_read => {
                    retried_read = true;
                    continue;
                }
                Some(Err(ENOMEM)) => {}
                Some(Err(_)) => return false,
                None => match task.resolve_page_fault(memory, pid, address, error, async_swap) {
                    Ok(FaultResolution::Mapped) => {
                        #[cfg(smp_scheduler_lab)]
                        if error == 0x7 {
                            crate::smp::address_space::bump(task.root(), "cow");
                        }
                        return true;
                    }
                    Ok(FaultResolution::Swap(key, writable)) => {
                        self.wait_swap_in(index, key, writable);
                        return true;
                    }
                    Ok(FaultResolution::Disk(page)) => {
                        self.wait_file_page(memory, index, page);
                        return true;
                    }
                    Err(OUT_OF_FRAMES) => {}
                    Ok(FaultResolution::Unhandled) | Err(_) => return false,
                },
            }
            if !self.pressure_reclaim(memory, index, address) {
                #[cfg(smp_scheduler_lab)]
                if self.pressure_swap {
                    if let Some(ticket) = self.disk.service_ticket() {
                        self.slots[index].as_mut().expect("faulting process").state =
                            State::WaitingPressure(ticket);
                        return true;
                    }
                }
                writeln!(
                    Serial,
                    "memory: pressure unresolved pid={pid} address={address:#x} result={ENOMEM}"
                )
                .ok();
                return false;
            }
            writeln!(
                Serial,
                "memory: pressure reclaim retry pid={pid} address={address:#x} pages={}",
                memory.available_pages()
            )
            .ok();
        }
    }

    pub(super) fn reclaim_file(&mut self, memory: &mut Memory, index: usize, address: u64) {
        let page = self.slots[index]
            .as_ref()
            .and_then(|p| p.task.as_ref())
            .and_then(|task| task.file_page(address));
        if let Some((id, offset)) = page {
            let reclaimed = memory.reclaim_file_page(id, offset, self.inactive_address_spaces());
            self.slots[index]
                .as_mut()
                .unwrap()
                .reply(i64::from(reclaimed));
        } else {
            self.slots[index].as_mut().unwrap().reply(EINVAL);
        }
    }

    pub(super) fn inactive_address_spaces(&self) -> impl Iterator<Item = &Task> + Clone {
        let mut inactive: [Option<&Task>; CAPACITY] = [None; CAPACITY];
        let tasks = self
            .slots
            .iter()
            .flatten()
            .filter_map(|proc| proc.task.as_ref());
        let mut count = 0;
        for task in tasks {
            // An active address space may retain a translation to a clean
            // cache frame. Excluding its aliases also excludes that frame by
            // the file cache's alias/reference count check.
            if self.has_address_space_owner(task.root()) {
                continue;
            }
            if inactive[..count]
                .iter()
                .flatten()
                .all(|seen| seen.root() != task.root())
            {
                inactive[count] = Some(task);
                count += 1;
            }
        }
        inactive.into_iter().flatten()
    }

    pub(super) fn reclaim_one_anonymous_page(
        &mut self,
        memory: &mut Memory,
        fault_index: usize,
        fault_root: u64,
        fault_page: u64,
    ) -> bool {
        for (index, process) in self.slots.iter().enumerate() {
            let Some(process) = process else { continue };
            // A blocked call may still need its user buffers to complete.
            if process.state != State::Ready
                && !(index == fault_index && matches!(process.state, State::WaitingSwapIn(_)))
            {
                continue;
            }
            let Some(task) = &process.task else { continue };
            if self.has_address_space_owner(task.root()) {
                continue;
            }
            let excluded = if task.root() == fault_root {
                fault_page
            } else {
                0
            };
            let Some(address) = task.anonymous_swap_candidate(memory, excluded) else {
                continue;
            };
            let pid = process.pid;
            let mut result = task.swap_out(memory, &mut self.disk, address);
            if result == EIO {
                writeln!(
                    Serial,
                    "memory: pressure swap-out retry pid={pid} address={address:#x}"
                )
                .ok();
                result = task.swap_out(memory, &mut self.disk, address);
            }
            if result != 0 {
                return false;
            }
            writeln!(
                Serial,
                "memory: pressure swap-out pid={pid} address={address:#x} pages={}",
                memory.available_pages()
            )
            .ok();
            return true;
        }
        false
    }

    pub(super) fn pressure_reclaim(
        &mut self,
        memory: &mut Memory,
        index: usize,
        address: u64,
    ) -> bool {
        let task = self.slots[index]
            .as_ref()
            .and_then(|p| p.task.as_ref())
            .expect("faulting task");
        let protected_frame = memory.user_frame(task.user_root(), address);
        if memory.reclaim_one_file_page(
            self.inactive_address_spaces(),
            self.reclaim_policy,
            protected_frame,
        ) {
            return true;
        }
        if !self.pressure_swap || self.disk.busy() {
            return false;
        }
        self.reclaim_one_anonymous_page(memory, index, task.root(), address & !(PAGE_SIZE - 1))
    }

    pub(super) fn wait_file_page(
        &mut self,
        memory: &mut Memory,
        index: usize,
        page: vmem::DiskPage,
    ) {
        let vmem::DiskPage {
            backing,
            address,
            deferred,
            region,
        } = page;
        if memory.disk_page_cached(backing) {
            let result = self.map_faulted_disk_page(
                memory,
                index,
                backing,
                address,
                None,
                #[cfg(smp_scheduler_lab)]
                None,
            );
            let proc = self.slots[index].as_mut().unwrap();
            if result.is_ok() {
                proc.file_page_retries = 0;
                #[cfg(smp_scheduler_lab)]
                crate::smp::address_space::bump(
                    proc.task.as_ref().expect("disk page task").root(),
                    "disk-file",
                );
            } else {
                proc.state = State::PageReadFailed(address);
            }
            return;
        }
        let existing = self
            .slots
            .iter()
            .flatten()
            .find_map(|proc| match proc.state {
                State::WaitingFilePage { ticket, wait, .. } if wait.page.backing == backing => {
                    Some(ticket)
                }
                _ => None,
            });
        let ticket = existing.unwrap_or_else(|| Self::take_disk_ticket(&mut self.next_disk));
        let proc = self.slots[index].as_mut().unwrap();
        let root = proc.task.as_ref().expect("disk page task").root();
        let (incarnation, version) = swap::address_space_stamp(root);
        proc.state = State::WaitingFilePage {
            ticket,
            wait: FilePageWait {
                page,
                root,
                incarnation,
                version,
            },
            deferred: deferred && proc.file_page_retries == 0,
        };
        let pid = proc.pid;
        if existing.is_some() {
            for waiter in self.slots.iter_mut().flatten() {
                if let State::WaitingFilePage {
                    ticket: pending,
                    deferred,
                    ..
                } = &mut waiter.state
                {
                    if *pending == ticket {
                        *deferred = false;
                    }
                }
            }
            self.disk.release_gate_for(ticket);
        }
        writeln!(
            Serial,
            "disk-file: block ticket={ticket} pid={} joined={}",
            pid,
            existing.is_some()
        )
        .ok();
        writeln!(Serial, "disk-file: request ticket={ticket} pid={pid} root={root:#x} incarnation={incarnation} version={version} address={address:#x} backing={backing} region={region}").ok();
    }

    #[cfg(smp_scheduler_lab)]
    pub(super) fn prepare_file_completion(
        &self,
        memory: &mut Memory,
        ticket: u64,
    ) -> Option<PreparedDiskFilePage> {
        let backing = self.slots.iter().flatten().find_map(|process| {
            let State::WaitingFilePage {
                ticket: pending,
                wait,
                ..
            } = process.state
            else {
                return None;
            };
            let task = process.task.as_ref()?;
            (pending == ticket && wait.cancellation(task).is_none()).then_some(wait.page.backing)
        })?;
        memory.prepare_disk_file_page(backing)
    }

    pub(super) fn map_faulted_disk_page(
        &self,
        memory: &mut Memory,
        index: usize,
        backing: BackingId,
        address: u64,
        read: Option<(usize, u64)>,
        #[cfg(smp_scheduler_lab)] mut staged: Option<CopiedDiskFilePage>,
    ) -> Result<u64, &'static str> {
        let proc = self.slots[index].as_ref().expect("disk page process");
        let root = proc.task.as_ref().expect("disk page task").user_root();
        loop {
            let mut install_from_disk = || {
                let bytes = read.map(|(count, _)| self.disk.read_result(count));
                memory.map_disk_page(root, address, backing, bytes)
            };
            #[cfg(smp_scheduler_lab)]
            let result = if let Some(page) = staged.take() {
                memory.map_copied_disk_file_page(root, address, backing, page)
            } else {
                install_from_disk()
            };
            #[cfg(not(smp_scheduler_lab))]
            let result = install_from_disk();
            if result != Err(OUT_OF_FRAMES)
                || !memory.reclaim_one_file_page(
                    self.inactive_address_spaces(),
                    self.reclaim_policy,
                    None,
                )
            {
                return result;
            }
            if let Some((_, ticket)) = read {
                writeln!(
                    Serial,
                    "disk-file: reclaim retry ticket={ticket} pid={} address={address:#x} pages={}",
                    proc.pid,
                    memory.available_pages()
                )
                .ok();
            }
        }
    }

    pub(super) fn finish_file_page(
        &mut self,
        memory: &mut Memory,
        ticket: u64,
        result: Result<usize, i64>,
    ) {
        #[cfg(smp_scheduler_lab)]
        let mut mapped_roots = [None; CAPACITY];
        #[cfg(smp_scheduler_lab)]
        let mut staged = self.staged_file.take();
        for index in 0..CAPACITY {
            let Some(proc) = &self.slots[index] else {
                continue;
            };
            let State::WaitingFilePage {
                ticket: pending,
                wait,
                ..
            } = proc.state
            else {
                continue;
            };
            if pending != ticket {
                continue;
            }
            let task = proc.task.as_ref().expect("faulting task");
            let FilePageWait {
                page,
                root,
                incarnation,
                version,
            } = wait;
            let vmem::DiskPage {
                backing,
                address,
                region,
                ..
            } = page;
            if let Some(reason) = wait.cancellation(task) {
                writeln!(Serial, "disk-file: cancel ticket={ticket} pid={} root={root:#x} incarnation={incarnation} version={version} address={address:#x} backing={backing} region={region} reason={reason}", proc.pid).ok();
                let proc = self.slots[index].as_mut().expect("disk page process");
                proc.file_page_retries = 0;
                proc.state = State::Ready;
                continue;
            }
            let result = result.and_then(|count| {
                if count != PAGE_SIZE as usize {
                    return Err(EIO);
                }
                if memory.user_page_present(task.user_root(), address) {
                    return Ok(());
                }
                let frame = self
                    .map_faulted_disk_page(
                        memory,
                        index,
                        backing,
                        address,
                        Some((count, ticket)),
                        #[cfg(smp_scheduler_lab)]
                        staged.take(),
                    )
                    .map_err(|_| ENOMEM)?;
                writeln!(
                    Serial,
                    "disk-file: map ticket={ticket} pid={} address={address:#x} frame={frame:#x}",
                    proc.pid
                )
                .ok();
                #[cfg(smp_scheduler_lab)]
                {
                    mapped_roots[index] = Some(root);
                }
                Ok(())
            });
            let proc = self.slots[index].as_mut().expect("disk page process");
            match result {
                Ok(()) => {
                    proc.file_page_retries = 0;
                    proc.state = State::Ready;
                }
                Err(error) => {
                    // A hardware fault has no ABI return slot. A lab mapping's
                    // failed load is retried at the saved instruction.
                    writeln!(
                        Serial,
                        "disk-file: failed ticket={ticket} pid={} result={error}",
                        proc.pid
                    )
                    .ok();
                    proc.state = if error == EIO && proc.file_page_retries == 0 {
                        proc.file_page_retries += 1;
                        State::Ready
                    } else {
                        State::PageReadFailed(address)
                    };
                }
            }
        }
        #[cfg(smp_scheduler_lab)]
        if let Some(page) = staged {
            memory.release_copied_disk_file_page(page);
        }
        // Waiters sharing a root can have the same captured version. Publish
        // the whole completion before advancing its version once per root.
        #[cfg(smp_scheduler_lab)]
        for (index, root) in mapped_roots.iter().copied().enumerate() {
            if let Some(root) = root {
                if !mapped_roots[..index].contains(&Some(root)) {
                    crate::smp::address_space::bump(root, "disk-file");
                }
            }
        }
    }

    pub(super) fn service_disk(&mut self, memory: &mut Memory) {
        #[cfg(smp_scheduler_lab)]
        if !self.commit_held_disk_read(memory) {
            return;
        }
        if let Some((ticket, result)) = self.disk.poll_read() {
            #[cfg(smp_performance_lab)]
            swap::trace_disk_completion(self.swap_read.map(|read| read.wait), ticket);
            if !self.publish_disk_read(memory, ticket, result) {
                return;
            }
        }

        while !self.disk.busy() {
            let Some(read) = self.next_disk_read(memory) else {
                break;
            };
            let Some((ticket, result)) = read.start(&mut self.disk) else {
                break;
            };
            #[cfg(smp_performance_lab)]
            swap::trace_disk_completion(self.swap_read.map(|read| read.wait), ticket);
            if !self.publish_disk_read(memory, ticket, result) {
                break;
            }
        }
    }

    pub(super) fn next_disk_read(&mut self, memory: &mut Memory) -> Option<DiskRead> {
        loop {
            let mut selected = None;
            for (index, slot) in self.slots.iter().enumerate() {
                let Some(process) = slot else {
                    continue;
                };
                let Some(ticket) = process.state.disk_ticket() else {
                    continue;
                };
                if selected.is_none_or(|(oldest, _, _)| ticket < oldest) {
                    selected = Some((ticket, index, process));
                }
            }
            let (ticket, index, process) = selected?;
            let (lba, sectors, mode) = match &process.state {
                State::WaitingDisk { read, mode, .. } => (read.lba, read.sectors, *mode),
                State::WaitingFilePage { deferred, .. } => (
                    vmem::DISK_FILE_LBA,
                    8,
                    if *deferred {
                        ReadMode::Deferred
                    } else {
                        ReadMode::Pio
                    },
                ),
                State::WaitingSwapIn(wait) => {
                    let first_waiter = if process
                        .swap_in_waiter_permissions(memory, wait, true)
                        .is_some()
                    {
                        index
                    } else if let Some((index, _)) = self.swap_in_waiter(memory, *wait) {
                        index
                    } else {
                        self.finish_swap_in(
                            memory,
                            *wait,
                            Err(EIO),
                            None,
                            #[cfg(smp_scheduler_lab)]
                            None,
                            #[cfg(smp_scheduler_lab)]
                            None,
                        );
                        continue;
                    };
                    assert!(self.swap_read.is_none());
                    memory.pin_swap_read(wait.key);
                    self.swap_read = Some(swap::InFlightRead {
                        wait: *wait,
                        first_waiter,
                    });
                    (
                        wait.key.lba(),
                        swap::SECTORS,
                        self.swap_in_mode.read_mode(wait.retried),
                    )
                }
                _ => unreachable!(),
            };
            return Some(DiskRead {
                ticket,
                lba,
                sectors,
                mode,
                #[cfg(smp_performance_lab)]
                swap: matches!(process.state, State::WaitingSwapIn(_)),
            });
        }
    }

    #[cfg(smp_scheduler_lab)]
    pub(super) fn commit_held_disk_read(&mut self, memory: &mut Memory) -> bool {
        let Some((ticket, result)) = self.disk_completion else {
            return true;
        };
        if self.disk_root_is_active(ticket) {
            return false;
        }
        self.disk_completion = None;
        self.finish_disk_read(memory, ticket, result, None);
        true
    }

    pub(super) fn publish_disk_read(
        &mut self,
        memory: &mut Memory,
        ticket: u64,
        result: Result<usize, i64>,
    ) -> bool {
        #[cfg(smp_scheduler_lab)]
        if self.disk_root_is_active(ticket) {
            // The disk buffer stays reserved until all matching roots stop.
            // Dispatch skips those roots while this completion is pending.
            assert!(self.disk_completion.is_none());
            self.disk_completion = Some((ticket, result));
            writeln!(Serial, "disk-request: hold ticket={ticket}").ok();
            return false;
        }
        self.finish_disk_read(
            memory,
            ticket,
            result,
            #[cfg(smp_scheduler_lab)]
            None,
        );
        true
    }

    #[cfg(smp_scheduler_lab)]
    pub(super) fn disk_root_is_active(&self, ticket: u64) -> bool {
        if let Some(read) = self
            .swap_read
            .as_ref()
            .filter(|read| read.wait.ticket == ticket)
        {
            let root = read.wait.key.root;
            return self.active_roots().contains(&Some(root))
                && self.disk_wait_uses_root(ticket, root);
        }
        self.active_roots()
            .into_iter()
            .flatten()
            .any(|root| self.disk_wait_uses_root(ticket, root))
    }

    #[cfg(smp_scheduler_lab)]
    pub(super) fn disk_wait_uses_root(&self, ticket: u64, root: u64) -> bool {
        self.slots.iter().flatten().any(|process| {
            process.state.disk_ticket() == Some(ticket)
                && process
                    .task
                    .as_ref()
                    .is_some_and(|task| task.root() == root)
        })
    }

    pub(super) fn finish_disk_read(
        &mut self,
        memory: &mut Memory,
        ticket: u64,
        result: Result<usize, i64>,
        #[cfg(smp_scheduler_lab)] probed: Option<ProbedSwapReclaim>,
    ) {
        // An issued swap request has a unique ticket and owns the in-flight slot
        // even after its last waiter exits.
        if let Some(swap::InFlightRead { wait, first_waiter }) =
            self.swap_read.take_if(|read| read.wait.ticket == ticket)
        {
            #[cfg(smp_performance_lab)]
            performance::event("swap-completion-dispatch", 0, ticket, 0);
            let hinted = self.slots[first_waiter]
                .as_ref()
                .filter(|process| process.state.waits_for_swap(&wait));
            if hinted.is_none()
                && !self
                    .slots
                    .iter()
                    .flatten()
                    .any(|process| process.state.disk_ticket() == Some(ticket))
            {
                writeln!(
                    Serial,
                    "disk-request: cancel ticket={ticket} reason=stale-task"
                )
                .ok();
            }
            // A thread can join in an earlier slot while the read is pending.
            // Let the general search preserve the completion order in that case.
            let validated_waiter = hinted
                .filter(|_| {
                    !self.slots[..first_waiter]
                        .iter()
                        .flatten()
                        .any(|process| process.state.waits_for_swap(&wait))
                })
                .and_then(|process| process.swap_in_waiter_permissions(memory, &wait, false))
                .map(|writable| (first_waiter, writable));
            #[cfg(smp_scheduler_lab)]
            let staged = self.staged_swap.take().or_else(|| {
                if result != Ok(PAGE_SIZE as usize) {
                    return None;
                }
                let frame = self.disk.take_swap_read_frame(ticket)?;
                #[cfg(smp_performance_lab)]
                performance::event("swap-ata-direct", 0, ticket, 0);
                writeln!(Serial, "swap-in: staged ticket={ticket} source=ata-frame").ok();
                Some(crate::memory::PreparedSwapPage::from_read(wait.key).adopt_read(frame))
            });
            self.finish_swap_in(
                memory,
                wait,
                result,
                validated_waiter,
                #[cfg(smp_scheduler_lab)]
                staged,
                #[cfg(smp_scheduler_lab)]
                probed,
            );
            memory.unpin_swap_read(wait.key);
            return;
        }
        let waiter = self
            .slots
            .iter_mut()
            .flatten()
            .find_map(|proc| match proc.state {
                State::WaitingDisk {
                    ticket: pending,
                    read,
                    ..
                } if pending == ticket => Some((proc, read)),
                _ => None,
            });
        let Some((proc, read)) = waiter else {
            let still_waiting = self
                .slots
                .iter()
                .flatten()
                .any(|process| process.state.disk_ticket() == Some(ticket));
            if !still_waiting {
                writeln!(
                    Serial,
                    "disk-request: cancel ticket={ticket} reason=stale-task"
                )
                .ok();
            }
            self.finish_file_page(memory, ticket, result);
            return;
        };
        let result = result.map_or_else(
            |error| error,
            |count| {
                let root = proc.task.as_ref().expect("disk request task").user_root();
                let data = self.disk.read_result(count);
                match memory.copy_to_task(root, read.address, data, proc.pid) {
                    Ok(()) => count as i64,
                    Err(()) => EFAULT,
                }
            },
        );
        writeln!(
            Serial,
            "ata-async: wake ticket={ticket} pid={} result={result}",
            proc.pid
        )
        .ok();
        proc.reply(result);
    }
}
