//! Versioned address-space transaction metadata for the concurrent scheduler.
//!
//! The process table still owns task state. This directory owns the small
//! amount of metadata needed to reject an old page-table operation and to
//! correlate a range shootdown with its publishing transaction.

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::Serial;

use super::MAX_CPUS;

const ROOTS: usize = 8;
const EMPTY: u64 = 0;
const OPEN: u32 = 1;
const PUBLISHED: u32 = 2;
const WAITING_ACK: u32 = 3;

struct RootRecord {
    root: AtomicU64,
    version: AtomicU64,
    transaction: AtomicU64,
    state: AtomicU32,
    active: AtomicU32,
}

impl RootRecord {
    const fn new() -> Self {
        Self {
            root: AtomicU64::new(EMPTY),
            version: AtomicU64::new(0),
            transaction: AtomicU64::new(0),
            state: AtomicU32::new(0),
            active: AtomicU32::new(0),
        }
    }
}

static DIRECTORY: [RootRecord; ROOTS] = [const { RootRecord::new() }; ROOTS];
static NEXT_TRANSACTION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub(crate) struct Transaction {
    slot: usize,
    pub(crate) root: u64,
    pub(crate) version: u64,
    pub(crate) id: u64,
}

pub(crate) fn reset() {
    for record in &DIRECTORY {
        record.root.store(EMPTY, Ordering::Release);
        record.version.store(0, Ordering::Release);
        record.transaction.store(0, Ordering::Release);
        record.state.store(0, Ordering::Release);
        record.active.store(0, Ordering::Release);
    }
    NEXT_TRANSACTION.store(0, Ordering::Release);
}

pub(crate) fn register(root: u64) -> Result<(), &'static str> {
    if root == 0 || find(root).is_some() {
        return if root == 0 {
            Err("invalid address-space root")
        } else {
            Ok(())
        };
    }
    for record in &DIRECTORY {
        if record.root.load(Ordering::Acquire) == root {
            return Ok(());
        }
        if record
            .root
            .compare_exchange(EMPTY, root, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return Ok(());
        }
    }
    Err("address-space directory is full")
}

pub(crate) fn enter(root: u64, cpu: usize) {
    if root == 0 || cpu >= MAX_CPUS {
        return;
    }
    if let Some(record) = find(root) {
        record.active.fetch_or(1 << cpu, Ordering::AcqRel);
        return;
    }
    for record in &DIRECTORY {
        if record.root.load(Ordering::Acquire) == root {
            record.active.fetch_or(1 << cpu, Ordering::AcqRel);
            return;
        }
        if record
            .root
            .compare_exchange(EMPTY, root, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            record.active.store(1 << cpu, Ordering::Release);
            return;
        }
    }
}

pub(crate) fn leave(root: u64, cpu: usize) {
    if let Some(record) = find(root) {
        record.active.fetch_and(!(1 << cpu), Ordering::AcqRel);
    }
}

pub(crate) fn begin(
    root: u64,
    cpu: usize,
    operation: &'static str,
    address: u64,
    pages: u32,
) -> Result<Transaction, &'static str> {
    let record = find(root).ok_or("address-space directory is full")?;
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
    writeln!(
        Serial,
        "smp-transaction: prepare root={root:#x} id={id} old-version={previous} new-version={version} cpu={cpu} address={address:#x} pages={pages} op={operation} active={:#x}",
        record.active.load(Ordering::Acquire)
    )
    .ok();
    Ok(Transaction {
        slot: record_index(root).expect("registered address-space root"),
        root,
        version,
        id,
    })
}

pub(crate) fn publish(transaction: Transaction, targets: u8, generation: u32) {
    let record = &DIRECTORY[transaction.slot];
    record.version.store(transaction.version, Ordering::Release);
    record.state.store(
        if targets == 0 { PUBLISHED } else { WAITING_ACK },
        Ordering::Release,
    );
    writeln!(
        Serial,
        "smp-transaction: publish root={:#x} id={} version={} targets={targets:#x} generation={generation}",
        transaction.root, transaction.id, transaction.version
    )
    .ok();
}

pub(crate) fn complete(transaction: Transaction, acknowledgements: u8) {
    let record = &DIRECTORY[transaction.slot];
    if record.root.load(Ordering::Acquire) != transaction.root
        || record.transaction.load(Ordering::Acquire) != transaction.id
    {
        writeln!(
            Serial,
            "smp-transaction: stale-complete root={:#x} id={} version={}",
            transaction.root, transaction.id, transaction.version
        )
        .ok();
        return;
    }
    record.state.store(PUBLISHED, Ordering::Release);
    record.transaction.store(0, Ordering::Release);
    record.state.store(0, Ordering::Release);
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
