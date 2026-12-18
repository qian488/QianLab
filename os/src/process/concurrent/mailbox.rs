use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::initramfs::Archive;
#[cfg(smp_performance_lab)]
use crate::smp::performance;
use crate::smp::{self, MAX_CPUS};

use super::{fatal, locality, park_test};

// A target CPU owns a bounded MPSC notification ring. The ready state remains
// authoritative under RUNTIME. The ring carries only diagnostics and the
// wakeup edge, so a full ring can safely fall back to an ordinary IPI.
const MAILBOX_CAPACITY: u64 = 8;

struct NotifyEntry {
    sequence: AtomicU64,
    pid: AtomicU64,
    generation: AtomicU64,
    source: AtomicU32,
}

impl NotifyEntry {
    const fn new(sequence: u64) -> Self {
        Self {
            sequence: AtomicU64::new(sequence),
            pid: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            source: AtomicU32::new(0),
        }
    }
}

struct NotifyMailbox {
    head: AtomicU64,
    tail: AtomicU64,
    entries: [NotifyEntry; MAILBOX_CAPACITY as usize],
}

impl NotifyMailbox {
    const fn new() -> Self {
        Self {
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            entries: [const { NotifyEntry::new(0) }; MAILBOX_CAPACITY as usize],
        }
    }

    fn reset(&self) {
        self.head.store(0, Ordering::Release);
        self.tail.store(0, Ordering::Release);
        for (index, entry) in self.entries.iter().enumerate() {
            entry.sequence.store(index as u64, Ordering::Release);
        }
    }

    fn post(&self, source: usize, entry: Option<locality::Ready>) -> MailboxPost {
        let position = loop {
            let head = self.head.load(Ordering::Relaxed);
            let tail = self.tail.load(Ordering::Acquire);
            if head.saturating_sub(tail) >= MAILBOX_CAPACITY {
                return MailboxPost::Full;
            }
            if self
                .head
                .compare_exchange_weak(head, head + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                break (head, head == tail);
            }
        };
        let (position, was_empty) = position;
        let slot = &self.entries[(position as usize) % self.entries.len()];
        slot.pid
            .store(entry.map_or(0, |item| item.pid), Ordering::Relaxed);
        slot.generation
            .store(entry.map_or(0, |item| item.generation), Ordering::Relaxed);
        slot.source.store(source as u32, Ordering::Relaxed);
        slot.sequence.store(position + 1, Ordering::Release);
        if was_empty {
            MailboxPost::Wake
        } else {
            MailboxPost::Coalesced
        }
    }

    fn consume(&self) {
        loop {
            let tail = self.tail.load(Ordering::Relaxed);
            let slot = &self.entries[(tail as usize) % self.entries.len()];
            if slot.sequence.load(Ordering::Acquire) != tail + 1 {
                return;
            }
            slot.sequence
                .store(tail + MAILBOX_CAPACITY, Ordering::Release);
            self.tail.store(tail + 1, Ordering::Release);
        }
    }
}

enum MailboxPost {
    Wake,
    Coalesced,
    Full,
}

static NOTIFY_MAILBOX: [NotifyMailbox; MAX_CPUS] = [const { NotifyMailbox::new() }; MAX_CPUS];
static NOTIFY_MAILBOX_ENABLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn notify_ipi(cpu: usize) {
    if cpu < MAX_CPUS {
        NOTIFY_MAILBOX[cpu].consume();
    }
}

pub(super) fn set_enabled(enabled: bool) {
    NOTIFY_MAILBOX_ENABLED.store(enabled, Ordering::Release);
}

pub(super) fn reset(cpu_count: usize) {
    for mailbox in &NOTIFY_MAILBOX[..cpu_count] {
        mailbox.reset();
    }
}

pub(super) struct Notifications {
    pub(super) mask: u8,
    pub(super) entries: [Option<locality::Ready>; MAX_CPUS],
}

pub(super) fn notify_peers(source: usize, targets: Notifications) {
    for (target, entry) in targets.entries.into_iter().enumerate() {
        if targets.mask & (1 << target) != 0 {
            if !NOTIFY_MAILBOX_ENABLED.load(Ordering::Acquire) {
                smp::notify(target).unwrap_or_else(|error| fatal(error));
                if let Some(entry) = entry {
                    park_test::after_notify(source, target, entry.pid, entry.generation);
                }
                continue;
            }
            match NOTIFY_MAILBOX[target].post(source, entry) {
                MailboxPost::Coalesced => {
                    #[cfg(smp_performance_lab)]
                    performance::event(
                        "mailbox",
                        entry.map_or(0, |item| item.pid),
                        entry.map_or(0, |item| item.generation),
                        target as u64,
                    );
                    continue;
                }
                MailboxPost::Full => {
                    #[cfg(smp_performance_lab)]
                    performance::event(
                        "mailbox-full",
                        entry.map_or(0, |item| item.pid),
                        entry.map_or(0, |item| item.generation),
                        target as u64,
                    );
                }
                MailboxPost::Wake => {}
            }
            #[cfg(smp_performance_lab)]
            if let Some(entry) = entry {
                performance::event("notify", entry.pid, entry.generation, target as u64);
            }
            smp::notify(target).unwrap_or_else(|error| fatal(error));
            if let Some(entry) = entry {
                park_test::after_notify(source, target, entry.pid, entry.generation);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReadyPolicy {
    Static {
        skewed: bool,
    },
    Steal {
        skewed: bool,
    },
    Affinity {
        skewed: bool,
        per_cpu: bool,
        busy_home_futex: bool,
    },
}

impl ReadyPolicy {
    pub(crate) fn from_archive(archive: &Archive<'_>) -> Result<Self, &'static str> {
        let skewed = match archive.find("/etc/smp-test-placement") {
            Ok(file) if file.data == b"cpu1" => true,
            Ok(_) => return Err("invalid SMP test placement"),
            Err("initramfs file not found") => false,
            Err(error) => return Err(error),
        };
        match archive.find("/etc/smp-ready-policy") {
            Ok(file) if file.data == b"static" => Ok(Self::Static { skewed }),
            Ok(file) if file.data == b"steal" => Ok(Self::Steal { skewed }),
            Ok(file) if file.data == b"affinity" => {
                let per_cpu = match archive.find("/etc/smp-ready-lock") {
                    Ok(lock) if lock.data == b"shared" => false,
                    Ok(lock) if lock.data == b"per-cpu" => true,
                    Ok(_) => return Err("invalid SMP ready lock mode"),
                    Err("initramfs file not found") => true,
                    Err(error) => return Err(error),
                };
                let busy_home_futex = match archive.find("/etc/smp-affinity-futex") {
                    Ok(file) if file.data == b"busy-home" => true,
                    Ok(file) if file.data == b"prefer-home" => false,
                    Err("initramfs file not found") => false,
                    Ok(_) => return Err("invalid SMP futex affinity mode"),
                    Err(error) => return Err(error),
                };
                Ok(Self::Affinity {
                    skewed,
                    per_cpu,
                    busy_home_futex,
                })
            }
            Ok(_) => Err("invalid SMP ready policy"),
            Err("initramfs file not found") => Ok(Self::Steal { skewed }),
            Err(error) => Err(error),
        }
    }
}
