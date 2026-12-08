use core::fmt::Write;

use crate::ata::ReadMode;
use crate::initramfs::Archive;
#[cfg(smp_scheduler_lab)]
use crate::memory::{CopiedSwapPage, ProbedSwapReclaim, ReclaimPolicy};
use crate::memory::{Memory, SwapKey, OUT_OF_FRAMES, PAGE_SIZE};
use crate::Serial;

use super::{Processes, State, EFAULT, EIO, ENOMEM};

pub(super) const SECTORS: u64 = PAGE_SIZE / 512;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Sync,
    Irq,
    Deferred,
}

impl Mode {
    pub(super) fn from_archive(archive: &Archive<'_>) -> Result<Self, &'static str> {
        match archive.find("/etc/swap-in-mode") {
            Ok(file) => match file.data {
                b"sync" => Ok(Self::Sync),
                b"irq" => Ok(Self::Irq),
                b"irq-deferred" => Ok(Self::Deferred),
                _ => Err("invalid /etc/swap-in-mode"),
            },
            Err("initramfs file not found") => Ok(Self::Sync),
            Err(error) => Err(error),
        }
    }

    pub(super) fn read_mode(self, retried: bool) -> ReadMode {
        if self == Self::Deferred && !retried {
            ReadMode::Deferred
        } else {
            ReadMode::Pio
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Wait {
    pub(super) ticket: u64,
    pub(super) key: SwapKey,
    pub(super) retried: bool,
    pub(super) writable: bool,
    pub(super) root_incarnation: u64,
    pub(super) root_version: u64,
    #[cfg(smp_scheduler_lab)]
    root_slot: Option<crate::smp::address_space::RootSlot>,
}

impl Wait {
    pub(super) fn matches_root(&self, root: u64) -> bool {
        let stamp = (self.root_incarnation, self.root_version);
        #[cfg(smp_scheduler_lab)]
        if let Some(slot) = self.root_slot {
            return slot.matches(root, stamp);
        }
        address_space_stamp(root) == stamp
    }
}

#[derive(Clone, Copy)]
pub(super) struct InFlightRead {
    pub(super) wait: Wait,
    pub(super) first_waiter: usize,
}

#[cfg(smp_performance_lab)]
pub(super) fn trace_disk_completion(wait: Option<Wait>, ticket: u64) {
    if wait.is_some_and(|wait| wait.ticket == ticket) {
        super::performance::event("swap-device", 0, ticket, 0);
    }
}

impl Processes {
    pub(super) fn log_swap_cancellation(wait: Wait, pid: u64, reason: &'static str) {
        writeln!(
            Serial,
            "swap-in: cancel ticket={} pid={} address={:#x} slot={} reason={reason}",
            wait.ticket, pid, wait.key.address, wait.key.slot
        )
        .ok();
    }

    pub(super) fn wait_swap_in(&mut self, index: usize, key: SwapKey, writable: bool) {
        #[cfg(smp_scheduler_lab)]
        let (root_slot, (root_incarnation, root_version)) =
            crate::smp::address_space::RootSlot::find(key.root)
                .map_or((None, (0, 0)), |(slot, stamp)| (Some(slot), stamp));
        #[cfg(not(smp_scheduler_lab))]
        let (root_incarnation, root_version) = (0, 0);
        debug_assert_eq!(self.ready_task(index).root(), key.root);
        let existing = self
            .slots
            .iter()
            .flatten()
            .find_map(|process| match process.state {
                State::WaitingSwapIn(wait)
                    if wait.key == key
                        && wait.root_incarnation == root_incarnation
                        && wait.root_version == root_version =>
                {
                    Some(wait)
                }
                _ => None,
            });
        let wait = existing.unwrap_or_else(|| Wait {
            ticket: Self::take_disk_ticket(&mut self.next_disk),
            key,
            retried: false,
            writable,
            root_incarnation,
            root_version,
            #[cfg(smp_scheduler_lab)]
            root_slot,
        });
        let process = self.slots[index].as_mut().expect("swap-in process");
        process.state = State::WaitingSwapIn(wait);
        let pid = process.pid;
        let Wait { ticket, .. } = wait;
        #[cfg(smp_performance_lab)]
        if existing.is_none() {
            super::performance::event("swap-request", pid, ticket, 0);
        }
        let SwapKey { address, slot, .. } = key;
        writeln!(
            Serial,
            "swap-in: block ticket={ticket} pid={pid} address={address:#x} slot={slot} root-version={} joined={}",
            wait.root_version,
            existing.is_some()
        )
        .ok();
        writeln!(
            Serial,
            "swap-in: request id={ticket} root-version={} incarnation={} joined={}",
            wait.root_version,
            wait.root_incarnation,
            existing.is_some()
        )
        .ok();
    }

    pub(super) fn swap_in_waiter(&self, memory: &Memory, wait: Wait) -> Option<(usize, bool)> {
        self.slots.iter().enumerate().find_map(|(index, process)| {
            let process = process.as_ref()?;
            if !process.state.waits_for_swap(&wait) {
                return None;
            }
            process
                .swap_in_waiter_permissions(memory, &wait, false)
                .map(|writable| (index, writable))
        })
    }

    pub(super) fn finish_swap_in(
        &mut self,
        memory: &mut Memory,
        wait: Wait,
        result: Result<usize, i64>,
        validated_waiter: Option<(usize, bool)>,
        #[cfg(smp_scheduler_lab)] mut staged: Option<CopiedSwapPage>,
        #[cfg(smp_scheduler_lab)] probed: Option<ProbedSwapReclaim>,
    ) {
        let Wait {
            ticket,
            key,
            retried,
            ..
        } = wait;
        let SwapKey { address, slot, .. } = key;
        let Some((index, writable)) =
            validated_waiter.or_else(|| self.swap_in_waiter(memory, wait))
        else {
            #[cfg(smp_performance_lab)]
            super::performance::event("swap-cancel", 0, ticket, 0);
            #[cfg(smp_scheduler_lab)]
            discard_staged(memory, staged.take());
            let reason = if memory.swap_key_is_live(key) {
                self.swap_wait_cancel_reason(memory, wait)
            } else {
                "stale-key"
            };
            writeln!(
                Serial,
                "swap-in: cancel ticket={ticket} address={address:#x} slot={slot} reason={reason}"
            )
            .ok();
            self.resume_stale_swap(wait);
            return;
        };
        let result = result.and_then(|count| {
            if count != PAGE_SIZE as usize {
                return Err(EIO);
            }
            self.install_swap_in(
                memory,
                index,
                wait,
                writable,
                #[cfg(smp_scheduler_lab)]
                staged.take(),
                #[cfg(smp_scheduler_lab)]
                probed,
            )
        });
        #[cfg(smp_scheduler_lab)]
        discard_staged(memory, staged);
        #[cfg(smp_performance_lab)]
        match result {
            Ok(()) => {
                let pid = self.slots[index].as_ref().expect("swap-in process").pid;
                super::performance::event("swap-publish", pid, ticket, 0);
            }
            Err(_) => super::performance::event("swap-cancel", 0, ticket, 0),
        }
        if result == Err(EIO) && !retried {
            let next = Self::take_disk_ticket(&mut self.next_disk);
            #[cfg(smp_performance_lab)]
            super::performance::event("swap-request", 0, next, ticket);
            writeln!(
                Serial,
                "swap-in: retry ticket={ticket} next={next} address={address:#x} slot={slot} result={EIO}"
            )
            .ok();
            for process in self.slots.iter_mut().flatten() {
                if process.state.waits_for_swap(&wait) {
                    process.state = State::WaitingSwapIn(Wait {
                        ticket: next,
                        retried: true,
                        ..wait
                    });
                }
            }
            return;
        }
        for process in self.slots.iter_mut().flatten() {
            if !process.state.waits_for_swap(&wait) {
                continue;
            }
            let pid = process.pid;
            match result {
                Ok(()) => {
                    process.state = State::Ready;
                    #[cfg(smp_performance_lab)]
                    {
                        super::performance::swapped(pid, ticket);
                        process.perf_ready = super::performance::ready(pid, ticket);
                    }
                    writeln!(
                        Serial,
                        "swap-in: complete ticket={ticket} pid={pid} address={address:#x} slot={slot} writable={writable}"
                    )
                    .ok();
                }
                Err(result) => {
                    process.state = State::PageReadFailed(address);
                    writeln!(
                        Serial,
                        "swap-in: failed ticket={ticket} pid={pid} address={address:#x} slot={slot} result={result}"
                    )
                    .ok();
                }
            }
        }
    }

    fn swap_wait_cancel_reason(&self, memory: &Memory, wait: Wait) -> &'static str {
        let Some(process) = self
            .slots
            .iter()
            .flatten()
            .find(|process| process.state.waits_for_swap(&wait))
        else {
            return "task-exit";
        };
        let Some(task) = process.task.as_ref() else {
            return "task-exit";
        };
        let (incarnation, version) = address_space_stamp(task.root());
        if incarnation != wait.root_incarnation {
            return "root-incarnation";
        }
        if version != wait.root_version {
            return "root-version";
        }
        if task.swap_in_permissions(memory, wait.key, None).is_none() {
            return "mapping-changed";
        }
        "waiter-unavailable"
    }

    fn install_swap_in(
        &mut self,
        memory: &mut Memory,
        index: usize,
        wait: Wait,
        writable: bool,
        #[cfg(smp_scheduler_lab)] mut staged: Option<CopiedSwapPage>,
        #[cfg(smp_scheduler_lab)] mut probed: Option<ProbedSwapReclaim>,
    ) -> Result<(), i64> {
        let Wait { ticket, key, .. } = wait;
        let address = key.address;
        loop {
            let process = self.slots[index].as_ref().expect("swap-in process");
            let task = process.task.as_ref().expect("live swap-in task");
            let pid = process.pid;
            #[cfg(smp_performance_lab)]
            super::performance::event("swap-install-attempt", pid, ticket, 0);
            let mut install_from_disk = || {
                let data = self
                    .disk
                    .read_result(PAGE_SIZE as usize)
                    .try_into()
                    .expect("whole swap page");
                #[cfg(smp_scheduler_lab)]
                if let Some(probe) = probed.take() {
                    // This completion kept the root reserved while walking
                    // the tables and still holds RUNTIME since ending the reservation.
                    if unsafe {
                        memory.install_probed_swap_page(
                            task.user_root(),
                            key,
                            writable,
                            data,
                            probe,
                        )
                    }? {
                        return Ok(());
                    }
                }
                #[cfg(smp_scheduler_lab)]
                let direct_reclaim = self.concurrent.is_some()
                    && !self.pressure_swap
                    && matches!(self.reclaim_policy, ReclaimPolicy::Fixed);
                #[cfg(smp_scheduler_lab)]
                debug_assert!(!direct_reclaim || !self.has_address_space_owner(task.root()));
                memory.install_swap_page(
                    task,
                    key,
                    writable,
                    data,
                    #[cfg(smp_scheduler_lab)]
                    direct_reclaim.then_some(|| {
                        #[cfg(smp_performance_lab)]
                        {
                            super::performance::reclaimed();
                            super::performance::event("swap-reclaim-staged", 0, ticket, 0);
                        }
                        writeln!(
                            Serial,
                            "swap-in: reclaim staged ticket={ticket} address={address:#x}"
                        )
                        .ok();
                    }),
                )
            };
            #[cfg(smp_scheduler_lab)]
            let result = if let Some(page) = staged.take() {
                memory.finish_swap_page(Some(task.user_root()), page, writable)
            } else {
                install_from_disk()
            };
            #[cfg(not(smp_scheduler_lab))]
            let result = install_from_disk();
            match result {
                Ok(()) => {
                    #[cfg(smp_performance_lab)]
                    super::performance::event("swap-install-mapped", pid, ticket, 0);
                    #[cfg(smp_scheduler_lab)]
                    crate::smp::address_space::bump(task.root(), "swap-in");
                    return Ok(());
                }
                Err(OUT_OF_FRAMES) => {}
                Err(_) => return Err(EFAULT),
            }
            #[cfg(smp_performance_lab)]
            super::performance::event("swap-install-reclaim", pid, ticket, 0);
            if !self.pressure_reclaim(memory, index, address) {
                return Err(ENOMEM);
            }
            #[cfg(smp_performance_lab)]
            {
                super::performance::reclaimed();
                super::performance::event("swap-install-reclaimed", pid, ticket, 0);
            }
            writeln!(
                Serial,
                "swap-in: reclaim retry ticket={ticket} pid={pid} address={address:#x} pages={}",
                memory.available_pages()
            )
            .ok();
        }
    }

    fn resume_stale_swap(&mut self, wait: Wait) {
        let Wait { ticket, key, .. } = wait;
        let SwapKey { address, slot, .. } = key;
        for process in self.slots.iter_mut().flatten() {
            if process.state.waits_for_swap(&wait) {
                let pid = process.pid;
                process.state = State::Ready;
                writeln!(
                    Serial,
                    "swap-in: stale ticket={ticket} pid={pid} address={address:#x} slot={slot}"
                )
                .ok();
            }
        }
    }

    pub(super) fn take_disk_ticket(next: &mut u64) -> u64 {
        let ticket = *next;
        *next = ticket.checked_add(1).expect("disk ticket exhausted");
        ticket
    }
}

#[cfg(smp_scheduler_lab)]
fn discard_staged(memory: &mut Memory, staged: Option<CopiedSwapPage>) {
    if let Some(page) = staged {
        memory
            .finish_swap_page(None, page, false)
            .expect("release staged swap page");
    }
}

pub(super) fn address_space_stamp(root: u64) -> (u64, u64) {
    #[cfg(smp_scheduler_lab)]
    {
        crate::smp::address_space::stamp(root)
    }
    #[cfg(not(smp_scheduler_lab))]
    {
        let _ = root;
        (0, 0)
    }
}
