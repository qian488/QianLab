use core::cmp::Reverse;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{fatal, Runtime, CAPACITY, INIT_PID, MAX_CPUS, RUNTIME};
use crate::spin::SpinLock;
use crate::{interrupts, Serial};

type Queue = [Option<Ready>; CAPACITY];

pub(super) struct ReadyState {
    pub(super) pid: u64,
    pub(super) home: usize,
    pub(super) eligible: bool,
    pub(super) key: (Reverse<u8>, u64),
    pub(super) waking: bool,
    pub(super) early_futex_root: Option<u64>,
}
const EMPTY: Queue = [None; CAPACITY];
static QUEUES: [SpinLock<Queue>; MAX_CPUS] = [const { SpinLock::new(EMPTY) }; MAX_CPUS];
static SNAPSHOTS: AtomicBool = AtomicBool::new(false);
static STALE_TEST: AtomicBool = AtomicBool::new(false);
static STALE_REUSE_TEST: AtomicBool = AtomicBool::new(false);
static REUSED: AtomicBool = AtomicBool::new(false);
static CAPTURED: AtomicBool = AtomicBool::new(false);
static REVISION: AtomicU64 = AtomicU64::new(0);
static QUEUED: AtomicU64 = AtomicU64::new(0);
static NOTIFICATIONS: AtomicU64 = AtomicU64::new(0);
static COALESCED: AtomicU64 = AtomicU64::new(0);
static EMPTY_WAKES: AtomicU64 = AtomicU64::new(0);
static STEAL_ATTEMPTS: AtomicU64 = AtomicU64::new(0);
const STALE_TEST_CPU: usize = 2;
const STALE_REUSE_GATE: u64 = 0x6020_0000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Ready {
    pub(super) index: usize,
    pub(super) pid: u64,
    pub(super) generation: u64,
    pub(super) home: usize,
    since: u64,
    prefer_home: bool,
    early_futex_root: Option<u64>,
    eligible: bool,
    key: (Reverse<u8>, u64),
    reserved: Option<usize>,
}

impl Ready {
    pub(super) fn early_futex_steal(self, roots: &[Option<u64>; MAX_CPUS], tick: u64) -> bool {
        tick.saturating_sub(self.since) < 2
            && self
                .early_futex_root
                .zip(roots[self.home])
                .is_some_and(|(waiting_root, home_root)| waiting_root != home_root)
    }
}

pub(super) struct Locality {
    slots: Queue,
    pub(super) notified: [bool; MAX_CPUS],
    generation: u64,
    pub(super) per_cpu: bool,
    reuse_candidate: Option<Ready>,
}

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    pub(super) entry: Ready,
    revision: u64,
}

impl Snapshot {
    pub(super) fn current(self) -> bool {
        self.revision == REVISION.load(Ordering::Acquire)
    }
}

impl Locality {
    pub(super) fn new(per_cpu: bool, stale_test: bool, stale_reuse: bool) -> Self {
        SNAPSHOTS.store(per_cpu, Ordering::Release);
        STALE_TEST.store(stale_test, Ordering::Relaxed);
        STALE_REUSE_TEST.store(stale_reuse, Ordering::Relaxed);
        Self {
            slots: EMPTY,
            notified: [false; MAX_CPUS],
            generation: 0,
            per_cpu,
            reuse_candidate: None,
        }
    }

    pub(super) fn item(&self, index: usize) -> Option<Ready> {
        self.slots[index]
    }

    pub(super) fn update(&mut self, index: usize, process: Option<ReadyState>, tick: u64) {
        let previous = self.slots[index];
        let next = process.map(
            |ReadyState {
                 pid,
                 home,
                 eligible,
                 key,
                 waking,
                 early_futex_root,
             }| {
                let mut entry = previous
                    .filter(|entry| entry.pid == pid)
                    .unwrap_or_else(|| {
                        self.generation += 1;
                        QUEUED.fetch_add(1, Ordering::Relaxed);
                        trace("enqueue", pid, self.generation, home as u64);
                        writeln!(
                            Serial,
                            "smp-locality: enqueue pid={pid} generation={} home={home}",
                            self.generation
                        )
                        .ok();
                        Ready {
                            index,
                            pid,
                            generation: self.generation,
                            home,
                            since: tick,
                            prefer_home: waking,
                            early_futex_root,
                            eligible,
                            key,
                            reserved: None,
                        }
                    });
                entry.eligible = eligible;
                entry.key = key;
                if !eligible {
                    entry.reserved = None;
                }
                entry
            },
        );
        if let Some((old, mut replacement)) = self
            .reuse_candidate
            .zip(next)
            .filter(|(old, item)| old.index == index && old.pid != item.pid)
        {
            replacement.reserved = Some(STALE_TEST_CPU);
            self.reuse_candidate = None;
            self.set(index, Some(replacement));
            writeln!(
                Serial,
                "smp-locality: reuse slot={index} old-pid={} old-generation={} pid={} generation={}",
                old.pid, old.generation, replacement.pid, replacement.generation
            ).ok();
            REUSED.store(true, Ordering::Release);
        } else {
            self.set(index, next);
        }
    }

    fn set(&mut self, index: usize, next: Option<Ready>) {
        let previous = self.slots[index];
        if next == previous {
            return;
        }
        self.slots[index] = next;
        if !self.per_cpu {
            return;
        }
        if let Some(old) = previous.filter(|old| next.is_none_or(|item| item.home != old.home)) {
            QUEUES[old.home].lock()[index] = None;
        }
        if let Some(item) = next {
            QUEUES[item.home].lock()[index] = Some(item);
        }
        REVISION.fetch_add(1, Ordering::Release);
    }

    pub(super) fn remove(&mut self, index: usize, cpu: usize, sequence: u64) {
        if let Some(item) = self.slots[index] {
            trace("schedule", item.pid, item.generation, sequence);
            writeln!(
                Serial,
                "smp-locality: schedule cpu={cpu} pid={} generation={} seq={sequence}",
                item.pid, item.generation
            )
            .ok();
        }
        self.set(index, None);
    }

    pub(super) fn select(
        &self,
        cpu: usize,
        cursor: usize,
        roots: &[Option<u64>; MAX_CPUS],
        tick: u64,
    ) -> Option<Ready> {
        select(&self.slots, cpu, cursor, roots, tick)
    }

    pub(super) fn reserve(&mut self, target: usize, mut entry: Ready) -> bool {
        if self.notified[target] {
            COALESCED.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.notified[target] = true;
        entry.reserved = Some(target);
        self.set(entry.index, Some(entry));
        NOTIFICATIONS.fetch_add(1, Ordering::Relaxed);
        trace("reserve", entry.pid, entry.generation, target as u64);
        writeln!(
            Serial,
            "smp-locality: reserve cpu={target} pid={} generation={}",
            entry.pid, entry.generation
        )
        .ok();
        true
    }

    pub(super) fn consume_notification(&mut self, cpu: usize) -> bool {
        core::mem::take(&mut self.notified[cpu])
    }

    pub(super) fn expire_reservation(&mut self, cpu: usize) {
        for index in 0..CAPACITY {
            if let Some(mut item) = self.slots[index].filter(|item| item.reserved == Some(cpu)) {
                item.reserved = None;
                self.set(index, Some(item));
            }
        }
    }
}

fn select(
    entries: &Queue,
    cpu: usize,
    cursor: usize,
    roots: &[Option<u64>; MAX_CPUS],
    tick: u64,
) -> Option<Ready> {
    let available =
        |entry: Ready| entry.eligible && entry.reserved.is_none_or(|target| target == cpu);
    let local = |entry: Ready| entry.home == cpu;
    let order = |entry: &Ready| (entry.key, (entry.index + CAPACITY - cursor) % CAPACITY);
    if let Some(entry) = entries
        .iter()
        .flatten()
        .copied()
        .filter(|&e| available(e) && local(e))
        .min_by_key(order)
    {
        return Some(entry);
    }
    let mut loads = [0u8; MAX_CPUS];
    for entry in entries.iter().flatten().copied().filter(|&e| available(e)) {
        loads[entry.home] += 1;
    }
    entries
        .iter()
        .flatten()
        .copied()
        .filter(|&entry| {
            if !available(entry) || local(entry) || entry.pid == INIT_PID {
                return false;
            }
            let age = tick.saturating_sub(entry.since);
            entry.reserved == Some(cpu)
                || age >= 2
                || (!entry.prefer_home && (roots[entry.home].is_some() || loads[entry.home] >= 2))
                || entry.early_futex_steal(roots, tick)
        })
        .min_by_key(|entry| {
            (
                entry.reserved != Some(cpu),
                Reverse(loads[entry.home]),
                entry.home,
                order(entry),
            )
        })
}

pub(super) fn snapshot(cpu: usize, cursor: usize) -> Option<Snapshot> {
    if !SNAPSHOTS.load(Ordering::Acquire) {
        return None;
    }
    let revision = REVISION.load(Ordering::Acquire);
    let mut entries = EMPTY;
    // A candidate carries only integer metadata. Release all queue locks
    // before the caller obtains RUNTIME to claim it.
    for queue in &QUEUES {
        #[cfg(smp_performance_lab)]
        let start = crate::smp::performance::trace_timestamp();
        let queue = queue.lock();
        for entry in queue.iter().flatten() {
            entries[entry.index] = Some(*entry);
        }
        drop(queue);
        #[cfg(smp_performance_lab)]
        if let Some(start) = start {
            trace(
                "queue-lock",
                0,
                0,
                crate::smp::performance::timestamp().saturating_sub(start),
            );
        }
    }
    // Remote candidates use the authoritative policy under RUNTIME. A
    // reserved destination can speculatively take its own wake candidate.
    let candidate = entries
        .iter()
        .flatten()
        .copied()
        .filter(|e| {
            e.eligible && (e.reserved == Some(cpu) || (e.home == cpu && e.reserved.is_none()))
        })
        .min_by_key(|e| {
            (
                e.home != cpu,
                e.key,
                (e.index + CAPACITY - cursor) % CAPACITY,
            )
        });
    if cpu == STALE_TEST_CPU && STALE_TEST.load(Ordering::Relaxed) {
        if let Some(entry) = candidate.filter(|item| item.home != cpu) {
            if !CAPTURED.swap(true, Ordering::AcqRel) {
                return Some(Snapshot {
                    entry: wait_for_stale(entry, cpu),
                    revision,
                });
            }
        }
    }
    candidate.map(|entry| Snapshot { entry, revision })
}

fn wait_for_stale(entry: Ready, cpu: usize) -> Ready {
    let wait_for_reuse = STALE_REUSE_TEST.load(Ordering::Relaxed);
    {
        let mut guard = RUNTIME.lock();
        let runtime: &mut Runtime = guard.as_mut().expect("active process scheduler");
        let gate = wait_for_reuse.then(|| {
            let root = runtime.processes.ready_task(0).user_root();
            // The opt-in fixture maps this shared word before creating any tasks.
            unsafe { runtime.memory.smp_control_word(root, STALE_REUSE_GATE) }
                .unwrap_or_else(|error| fatal(error))
        });
        writeln!(
            Serial,
            "smp-locality: snapshot cpu={cpu} pid={} generation={}",
            entry.pid, entry.generation
        )
        .ok();
        let locality = runtime
            .cpus_mut()
            .locality
            .as_mut()
            .expect("affinity scheduler");
        if locality.item(entry.index) == Some(entry) {
            let mut released = entry;
            released.reserved = None;
            locality.set(entry.index, Some(released));
        }
        if let Some(gate) = gate {
            if entry.pid != 3 {
                fatal("slot reuse fixture did not capture PID 3");
            }
            locality.reuse_candidate = Some(entry);
            // Preserve the pending appointment while this AP waits outside the lock.
            locality.notified[cpu] = true;
            unsafe { (*gate).store(1, Ordering::Release) };
        }
    }
    let deadline = interrupts::ticks() + 100;
    loop {
        let replaced = if wait_for_reuse {
            REUSED.load(Ordering::Acquire)
        } else {
            QUEUES[entry.home].lock()[entry.index]
                .is_none_or(|item| item.generation != entry.generation)
        };
        if replaced {
            return entry;
        }
        if interrupts::ticks() >= deadline {
            fatal(if wait_for_reuse {
                "stale candidate fixture did not observe slot reuse"
            } else {
                "stale candidate fixture did not observe another dispatch"
            });
        }
        core::hint::spin_loop();
    }
}

pub(super) fn empty_wake() {
    EMPTY_WAKES.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn steal_attempt() {
    STEAL_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn report() {
    writeln!(
        Serial,
        "smp-locality: metrics queued={} notifications={} coalesced={} empty={} steal-attempts={}",
        QUEUED.load(Ordering::Relaxed),
        NOTIFICATIONS.load(Ordering::Relaxed),
        COALESCED.load(Ordering::Relaxed),
        EMPTY_WAKES.load(Ordering::Relaxed),
        STEAL_ATTEMPTS.load(Ordering::Relaxed)
    )
    .ok();
}

fn trace(kind: &'static str, pid: u64, id: u64, value: u64) {
    #[cfg(smp_performance_lab)]
    crate::smp::performance::event(kind, pid, id, value);
    #[cfg(not(smp_performance_lab))]
    let _ = (kind, pid, id, value);
}
