//! Versioned address-space transaction metadata for the concurrent scheduler.
//!
//! The process table still owns task state. This directory owns the small
//! amount of metadata needed to reject an old page-table operation and to
//! correlate a range shootdown with its publishing transaction.

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::spin::SpinLock;
use crate::Serial;

use super::MAX_CPUS;

const ROOTS: usize = 8;
const EMPTY: u64 = 0;
const OPEN: u32 = 1;
const PUBLISHED: u32 = 2;
const WAITING_ACK: u32 = 3;

struct RootRecord {
    root: AtomicU64,
    incarnation: AtomicU64,
    version: AtomicU64,
    transaction: AtomicU64,
    state: AtomicU32,
    active: AtomicU32,
    /// Per-root transaction lock (R11-B). Lock order: RUNTIME -> RootRecord::lock -> FrameAllocator.
    lock: SpinLock<()>,
}

impl RootRecord {
    const fn new() -> Self {
        Self {
            root: AtomicU64::new(EMPTY),
            incarnation: AtomicU64::new(0),
            version: AtomicU64::new(0),
            transaction: AtomicU64::new(0),
            state: AtomicU32::new(0),
            active: AtomicU32::new(0),
            lock: SpinLock::new(()),
        }
    }

    fn stamp(&self) -> (u64, u64) {
        (
            self.incarnation.load(Ordering::Relaxed),
            self.version.load(Ordering::Acquire),
        )
    }
}

static DIRECTORY: [RootRecord; ROOTS] = [const { RootRecord::new() }; ROOTS];
static NEXT_TRANSACTION: AtomicU64 = AtomicU64::new(0);
static NEXT_INCARNATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
pub(crate) struct Transaction {
    slot: usize,
    pub(crate) root: u64,
    incarnation: u64,
    pub(crate) version: u64,
    pub(crate) id: u64,
}

pub(crate) fn reset() {
    for record in &DIRECTORY {
        record.root.store(EMPTY, Ordering::Release);
        record.incarnation.store(0, Ordering::Relaxed);
        record.version.store(0, Ordering::Release);
        record.transaction.store(0, Ordering::Release);
        record.state.store(0, Ordering::Release);
        record.active.store(0, Ordering::Release);
    }
    NEXT_TRANSACTION.store(0, Ordering::Release);
}

pub(crate) fn register(root: u64) -> Result<(), &'static str> {
    if root == EMPTY {
        return Err("invalid address-space root");
    }
    if find(root).is_some() {
        return Ok(());
    }
    // RUNTIME serializes registration and final release while the scheduler runs.
    let record = find(EMPTY).ok_or("address-space directory is full")?;
    let incarnation = NEXT_INCARNATION.load(Ordering::Relaxed);
    let next = incarnation
        .checked_add(1)
        .ok_or("address-space incarnation exhausted")?;
    NEXT_INCARNATION.store(next, Ordering::Relaxed);
    record.incarnation.store(incarnation, Ordering::Relaxed);
    record.root.store(root, Ordering::Release);
    writeln!(
        Serial,
        "smp-root: register root={root:#x} incarnation={incarnation}"
    )
    .ok();
    Ok(())
}

pub(crate) fn unregister(root: u64) {
    let Some(record) = find(root) else {
        return;
    };
    assert!(record.active.load(Ordering::Acquire) == 0);
    assert!(record.state.load(Ordering::Acquire) == 0);
    let incarnation = record.incarnation.load(Ordering::Relaxed);
    let version = record.version.swap(0, Ordering::Relaxed);
    record.incarnation.store(0, Ordering::Relaxed);
    record.root.store(EMPTY, Ordering::Release);
    writeln!(
        Serial,
        "smp-root: retire root={root:#x} incarnation={incarnation} version={version}"
    )
    .ok();
}

pub(crate) fn enter(root: u64, cpu: usize) {
    debug_assert!(cpu < MAX_CPUS);
    let record = find(root).expect("dispatched address-space root was not registered");
    record.active.fetch_or(1 << cpu, Ordering::AcqRel);
}

pub(crate) fn leave(root: u64, cpu: usize) {
    if let Some(record) = find(root) {
        record.active.fetch_and(!(1 << cpu), Ordering::AcqRel);
    }
}

/// Lock-free snapshot of CPUs currently running user code in `root`.
/// Allows waiting CPUs to spin for root quiescence without contending on `RUNTIME`.
pub(crate) fn active_mask(root: u64) -> u32 {
    find(root).map_or(0, |record| record.active.load(Ordering::Acquire))
}

pub(crate) fn begin(
    root: u64,
    cpu: usize,
    operation: &'static str,
    address: u64,
    pages: u32,
) -> Result<Transaction, &'static str> {
    let slot = record_index(root).ok_or("address-space directory is full")?;
    let record = &DIRECTORY[slot];
    let (previous, version, id, incarnation, active) = {
        let _guard = record.lock.lock();
        if record.root.load(Ordering::Acquire) != root {
            return Err("address-space directory is full");
        }
        if record
            .state
            .compare_exchange(0, OPEN, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("address-space transaction already open");
        }
        let previous = record.version.load(Ordering::Acquire);
        let Some(version) = previous.checked_add(1) else {
            record.state.store(0, Ordering::Release);
            return Err("address-space version exhausted");
        };
        let id = NEXT_TRANSACTION.fetch_add(1, Ordering::AcqRel) + 1;
        record.transaction.store(id, Ordering::Release);
        (
            previous,
            version,
            id,
            record.incarnation.load(Ordering::Relaxed),
            record.active.load(Ordering::Acquire),
        )
    };
    writeln!(
        Serial,
        "smp-transaction: prepare root={root:#x} id={id} old-version={previous} new-version={version} cpu={cpu} address={address:#x} pages={pages} op={operation} active={active:#x}",
    )
    .ok();
    Ok(Transaction {
        slot,
        root,
        incarnation,
        version,
        id,
    })
}

pub(crate) fn publish(transaction: Transaction, targets: u8, generation: u32) {
    let record = &DIRECTORY[transaction.slot];
    {
        let _guard = record.lock.lock();
        assert!(record.incarnation.load(Ordering::Relaxed) == transaction.incarnation);
        record.version.store(transaction.version, Ordering::Release);
        record.state.store(
            if targets == 0 { PUBLISHED } else { WAITING_ACK },
            Ordering::Release,
        );
    }
    writeln!(
        Serial,
        "smp-transaction: publish root={:#x} id={} version={} targets={targets:#x} generation={generation}",
        transaction.root, transaction.id, transaction.version
    )
    .ok();
}

pub(crate) fn complete(transaction: Transaction, acknowledgements: u8) {
    let record = &DIRECTORY[transaction.slot];
    let stale = {
        let _guard = record.lock.lock();
        if record.root.load(Ordering::Acquire) != transaction.root
            || record.incarnation.load(Ordering::Relaxed) != transaction.incarnation
            || record.transaction.load(Ordering::Acquire) != transaction.id
        {
            true
        } else {
            record.state.store(PUBLISHED, Ordering::Release);
            record.transaction.store(0, Ordering::Release);
            record.state.store(0, Ordering::Release);
            false
        }
    };
    if stale {
        writeln!(
            Serial,
            "smp-transaction: stale-complete root={:#x} id={} version={}",
            transaction.root, transaction.id, transaction.version
        )
        .ok();
        return;
    }
    writeln!(
        Serial,
        "smp-transaction: complete root={:#x} id={} version={} ack={acknowledgements:#x}",
        transaction.root, transaction.id, transaction.version
    )
    .ok();
}

fn find(root: u64) -> Option<&'static RootRecord> {
    DIRECTORY
        .iter()
        .find(|record| record.root.load(Ordering::Acquire) == root)
}

fn record_index(root: u64) -> Option<usize> {
    DIRECTORY
        .iter()
        .position(|record| record.root.load(Ordering::Acquire) == root)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootSlot(u8);

impl RootSlot {
    pub(crate) fn find(root: u64) -> Option<(Self, (u64, u64))> {
        let index = record_index(root)?;
        Some((Self(index as u8), DIRECTORY[index].stamp()))
    }

    /// The caller holds the runtime lock across the lookup. The slot can
    /// have been retired or reused between request creation and this check.
    pub(crate) fn matches(self, root: u64, stamp: (u64, u64)) -> bool {
        let record = &DIRECTORY[usize::from(self.0)];
        record.root.load(Ordering::Acquire) == root && record.stamp() == stamp
    }
}

pub(crate) fn version(root: u64) -> u64 {
    stamp(root).1
}

pub(crate) fn stamp(root: u64) -> (u64, u64) {
    find(root).map_or((0, 0), RootRecord::stamp)
}

/// Advance the root version for a page-table update that does not require a
/// remote range shootdown. Serialized per root via `RootRecord::lock` so
/// independent roots never contend on version updates.
pub(crate) fn bump(root: u64, operation: &'static str) -> u64 {
    let Some(record) = find(root) else {
        return 0;
    };
    let version = {
        let _guard = record.lock.lock();
        if record.root.load(Ordering::Acquire) != root {
            return 0;
        }
        let previous = record.version.load(Ordering::Acquire);
        let next = previous
            .checked_add(1)
            .unwrap_or_else(|| panic!("address-space version exhausted"));
        record.version.store(next, Ordering::Release);
        next
    };
    writeln!(
        Serial,
        "smp-transaction: local-update root={root:#x} version={version} op={operation}"
    )
    .ok();
    version
}
