use core::fmt::Write;

use crate::ata::ReadMode;
use crate::initramfs::Archive;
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
}

impl Processes {
    pub(super) fn wait_swap_in(&mut self, index: usize, key: SwapKey) {
        let existing = self
            .slots
            .iter()
            .flatten()
            .find_map(|process| match process.state {
                State::WaitingSwapIn(wait) if wait.key == key => Some(wait),
                _ => None,
            });
        let wait = existing.unwrap_or_else(|| Wait {
            ticket: Self::take_disk_ticket(&mut self.next_disk),
            key,
            retried: false,
        });
        let process = self.slots[index].as_mut().expect("swap-in process");
        process.state = State::WaitingSwapIn(wait);
        let pid = process.pid;
        let Wait { ticket, .. } = wait;
        let SwapKey { address, slot, .. } = key;
        writeln!(
            Serial,
            "swap-in: block ticket={ticket} pid={pid} address={address:#x} slot={slot} joined={}",
            existing.is_some()
        )
        .ok();
    }

    pub(super) fn swap_in_waiter(&self, memory: &Memory, wait: Wait) -> Option<(usize, bool)> {
        self.slots.iter().enumerate().find_map(|(index, process)| {
            let process = process
                .as_ref()
                .filter(|process| process.state == State::WaitingSwapIn(wait))?;
            process
                .task
                .as_ref()?
                .swap_in_permissions(memory, wait.key)
                .map(|writable| (index, writable))
        })
    }

    pub(super) fn finish_swap_in(
        &mut self,
        memory: &mut Memory,
        wait: Wait,
        result: Result<usize, i64>,
    ) {
        let Wait {
            ticket,
            key,
            retried,
        } = wait;
        let SwapKey { address, slot, .. } = key;
        let Some((index, writable)) = self.swap_in_waiter(memory, wait) else {
            self.resume_stale_swap(wait);
            return;
        };
        let result = result.and_then(|count| {
            if count != PAGE_SIZE as usize {
                return Err(EIO);
            }
            self.install_swap_in(memory, index, wait, writable)
        });
        if result == Err(EIO) && !retried {
            let next = Self::take_disk_ticket(&mut self.next_disk);
            writeln!(
                Serial,
                "swap-in: retry ticket={ticket} next={next} address={address:#x} slot={slot} result={EIO}"
            )
            .ok();
            for process in self.slots.iter_mut().flatten() {
                if process.state == State::WaitingSwapIn(wait) {
                    process.state = State::WaitingSwapIn(Wait {
                        ticket: next,
                        key,
                        retried: true,
                    });
                }
            }
            return;
        }
        for process in self.slots.iter_mut().flatten() {
            if process.state != State::WaitingSwapIn(wait) {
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

    fn install_swap_in(
        &mut self,
        memory: &mut Memory,
        index: usize,
        wait: Wait,
        writable: bool,
    ) -> Result<(), i64> {
        let Wait { ticket, key, .. } = wait;
        let address = key.address;
        loop {
            let process = self.slots[index].as_ref().expect("swap-in process");
            let task = process.task.as_ref().expect("live swap-in task");
            let pid = process.pid;
            let data = self
                .disk
                .read_result(PAGE_SIZE as usize)
                .try_into()
                .expect("whole swap page");
            match memory.install_swap_page(task.user_root(), key, writable, data) {
                Ok(()) => return Ok(()),
                Err(OUT_OF_FRAMES) => {}
                Err(_) => return Err(EFAULT),
            }
            if !self.pressure_reclaim(memory, index, address) {
                return Err(ENOMEM);
            }
            #[cfg(smp_performance_lab)]
            super::performance::reclaimed();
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
            if process.state == State::WaitingSwapIn(wait) {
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
