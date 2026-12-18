use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt::Write;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::initramfs::Archive;
use crate::memory::{read_cr3, reload_cr3, Memory, UserPageReplacement, PAGE_SIZE};
use crate::user::{Outcome, RemoteSlice, Slice, Task};
use crate::{interrupts, Serial};

use super::scheduler::Scheduler;
use super::{lapic_eoi, lapic_id, send_interrupt, wait_value, MAX_CPUS};

const VECTOR: u32 = 0xf5;
const CONTROL: u64 = 0x6000_0000;
const FIRST_PAGE: u64 = CONTROL + PAGE_SIZE;
const SECOND_PAGE: u64 = FIRST_PAGE + PAGE_SIZE;
const PAGES: u32 = 2;
const WARM: u64 = 1;
const REPLACED: u64 = 2;
// A full CR3 reload costs one serializing operation. Once a range is large
// enough, it is cheaper and less error-prone than issuing one INVLPG per page.
const FULL_FLUSH_THRESHOLD: u32 = 16;
const COALESCE_CAPACITY: usize = 8;
static NEXT_TRANSACTION: AtomicU64 = AtomicU64::new(1);

/// A validated virtual address span belonging to a single page-table root.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShootdownSpan {
    pub(crate) root: u64,
    pub(crate) first: u64,
    pub(crate) pages: u32,
}

impl ShootdownSpan {
    fn end(self) -> u64 {
        self.first + u64::from(self.pages) * PAGE_SIZE
    }

    fn try_merge(&mut self, other: Self) -> bool {
        if self.root != other.root {
            return false;
        }
        let self_end = self.end();
        let other_end = other.end();
        if other.first > self_end || self.first > other_end {
            return false;
        }
        let start = self.first.min(other.first);
        let end = self_end.max(other_end);
        let pages = (end - start) / PAGE_SIZE;
        let Ok(pages) = u32::try_from(pages) else {
            return false;
        };
        self.first = start;
        self.pages = pages;
        true
    }
}

/// Fixed-capacity coalescer that merges adjacent or overlapping same-root
/// invalidation ranges into a single shootdown span before IPI publication.
pub(crate) struct RangeCoalescer {
    spans: [Option<ShootdownSpan>; COALESCE_CAPACITY],
    len: usize,
    merged: u32,
}

impl RangeCoalescer {
    pub(crate) const fn new() -> Self {
        Self {
            spans: [None; COALESCE_CAPACITY],
            len: 0,
            merged: 0,
        }
    }

    pub(crate) fn push(&mut self, root: u64, first: u64, pages: u32) -> Result<(), &'static str> {
        if !valid_range(root, first, pages) {
            return Err("invalid range for shootdown coalescer");
        }
        let mut incoming = ShootdownSpan { root, first, pages };
        let mut index = 0;
        while index < self.len {
            if let Some(existing) = self.spans[index] {
                if incoming.try_merge(existing) {
                    self.merged = self.merged.saturating_add(1);
                    self.len -= 1;
                    self.spans[index] = self.spans[self.len];
                    self.spans[self.len] = None;
                    continue;
                }
            }
            index += 1;
        }
        if self.len == COALESCE_CAPACITY {
            return Err("range shootdown coalescer is full");
        }
        self.spans[self.len] = Some(incoming);
        self.len += 1;
        Ok(())
    }

    pub(crate) fn take_single(self) -> Result<(ShootdownSpan, u32), &'static str> {
        if self.len != 1 {
            return Err("expected a single coalesced shootdown span");
        }
        Ok((self.spans[0].expect("coalesced span"), self.merged))
    }
}

struct RequestSlot {
    root: AtomicU64,
    first: AtomicU64,
    pages: AtomicU32,
    pending: AtomicU32,
    transaction: AtomicU64,
    arrived: AtomicU32,
    acknowledgement: AtomicU32,
    acknowledged_transaction: AtomicU64,
    invalidated: AtomicBool,
    defer_ack: AtomicBool,
    deferred_deliveries: AtomicU32,
}

impl RequestSlot {
    const fn new() -> Self {
        Self {
            root: AtomicU64::new(0),
            first: AtomicU64::new(0),
            pages: AtomicU32::new(0),
            pending: AtomicU32::new(0),
            transaction: AtomicU64::new(0),
            arrived: AtomicU32::new(0),
            acknowledgement: AtomicU32::new(0),
            acknowledged_transaction: AtomicU64::new(0),
            invalidated: AtomicBool::new(false),
            defer_ack: AtomicBool::new(false),
            deferred_deliveries: AtomicU32::new(0),
        }
    }

    fn publish(
        &self,
        root: u64,
        first: u64,
        pages: u32,
        generation: u32,
        transaction: u64,
        defer_ack: bool,
    ) {
        self.root.store(root, Ordering::Relaxed);
        self.first.store(first, Ordering::Relaxed);
        self.pages.store(pages, Ordering::Relaxed);
        self.transaction.store(transaction, Ordering::Relaxed);
        self.defer_ack.store(defer_ack, Ordering::Relaxed);
        self.deferred_deliveries.store(0, Ordering::Relaxed);
        self.pending.store(generation, Ordering::Release);
    }
}

// Ordinary process writers reserve these slots while holding the runtime lock.
// In the two-core fixture, each target slot has one possible sender.
static REQUESTS: [RequestSlot; MAX_CPUS] = [const { RequestSlot::new() }; MAX_CPUS];

fn valid_range(root: u64, first: u64, pages: u32) -> bool {
    root != 0
        && first.is_multiple_of(PAGE_SIZE)
        && pages != 0
        && first.checked_add(u64::from(pages) * PAGE_SIZE).is_some()
}

pub(crate) struct RangeRequest {
    pub(crate) target: u32,
    pub(crate) generation: u32,
    pub(crate) transaction: u64,
    slot: &'static RequestSlot,
}

impl RangeRequest {
    pub(crate) fn for_peer(root: u64, first: u64, pages: u32) -> Result<Self, &'static str> {
        Self::publish(root, first, pages, false)
    }

    /// Publish the range after its leaves have been updated. The caller must
    /// retain the root, modified page tables and replaced frames until finish.
    fn publish(root: u64, first: u64, pages: u32, defer_ack: bool) -> Result<Self, &'static str> {
        let target = lapic_id() ^ 1;
        let slot = &REQUESTS[target as usize];
        if slot.pending.load(Ordering::Acquire) != 0 || !valid_range(root, first, pages) {
            return Err("invalid or occupied range shootdown");
        }
        let generation = slot
            .acknowledgement
            .load(Ordering::Relaxed)
            .checked_add(1)
            .ok_or("range shootdown generation exhausted")?;
        let transaction = next_transaction()?;
        if read_cr3() == root {
            invalidate_range(first, pages);
        }
        slot.publish(root, first, pages, generation, transaction, defer_ack);
        Ok(Self {
            target,
            generation,
            transaction,
            slot,
        })
    }

    pub(crate) fn send(&self) -> Result<(), &'static str> {
        writeln!(
            Serial,
            "smp-range: transaction target={} generation={} version={}",
            self.target, self.generation, self.transaction
        )
        .ok();
        send_interrupt(self.target, VECTOR)
    }

    fn wait(&self) -> Result<(), &'static str> {
        wait_ack(
            self.slot,
            self.generation,
            self.transaction,
            "range shootdown acknowledgement timed out",
        )
    }

    pub(crate) fn finish(self) -> Result<bool, &'static str> {
        self.wait()?;
        let invalidated = self.slot.invalidated.load(Ordering::Relaxed);
        self.slot.pending.store(0, Ordering::Release);
        Ok(invalidated)
    }
}

/// A single range update acknowledged independently by each selected CPU.
pub(crate) struct RangeBatch {
    targets: u8,
    pub(crate) generation: u32,
    pub(crate) transaction: u64,
}

impl RangeBatch {
    /// Call under the writer lock. The caller retains the root, the changed
    /// page tables, and retired frames until all selected CPUs acknowledge.
    pub(crate) fn publish(
        root: u64,
        first: u64,
        pages: u32,
        targets: u8,
        deferred: u8,
    ) -> Result<Self, &'static str> {
        let source = lapic_id();
        let supported = (1u8 << MAX_CPUS) - 1;
        if source as usize >= MAX_CPUS
            || targets == 0
            || targets & !supported != 0
            || targets & (1 << source) != 0
            || deferred & !targets != 0
            || !valid_range(root, first, pages)
        {
            return Err("invalid range shootdown batch");
        }
        if target_slots(targets).any(|(_, slot)| slot.pending.load(Ordering::Acquire) != 0) {
            return Err("range shootdown target is occupied");
        }
        let generation = REQUESTS
            .iter()
            .map(|slot| slot.acknowledgement.load(Ordering::Relaxed))
            .max()
            .unwrap_or_default()
            .checked_add(1)
            .ok_or("range shootdown generation exhausted")?;
        let transaction = next_transaction()?;
        if read_cr3() == root {
            invalidate_range(first, pages);
        }
        for (cpu, slot) in target_slots(targets) {
            slot.publish(
                root,
                first,
                pages,
                generation,
                transaction,
                deferred & (1 << cpu) != 0,
            );
        }
        Ok(Self {
            targets,
            generation,
            transaction,
        })
    }

    pub(crate) fn send(&self) -> Result<(), &'static str> {
        writeln!(
            Serial,
            "smp-range: batch generation={} version={} targets={:#x}",
            self.generation, self.transaction, self.targets
        )
        .ok();
        for (target, _) in target_slots(self.targets) {
            if let Err(error) = send_interrupt(target as u32, VECTOR) {
                writeln!(
                    Serial,
                    "smp-range: delivery failed generation={} targets={:#x} target={target}",
                    self.generation, self.targets,
                )
                .ok();
                return Err(error);
            }
        }
        Ok(())
    }

    pub(crate) fn test_deferred(&self, target: usize) -> Result<u32, &'static str> {
        let slot = &REQUESTS[target];
        wait_value(
            &slot.deferred_deliveries,
            1,
            "deferred range IPI did not arrive",
        )?;
        let previous = slot.acknowledgement.load(Ordering::Acquire);
        let previous_transaction = slot.acknowledged_transaction.load(Ordering::Acquire);
        send_interrupt(target as u32, VECTOR)?;
        wait_value(
            &slot.deferred_deliveries,
            2,
            "duplicate range IPI did not arrive",
        )?;
        for (cpu, peer) in target_slots(self.targets & !(1 << target)) {
            if let Err(error) = wait_ack(
                peer,
                self.generation,
                self.transaction,
                "other range target did not acknowledge",
            ) {
                writeln!(
                    Serial,
                    "smp-range: waiting generation={} target={cpu}",
                    self.generation
                )
                .ok();
                return Err(error);
            }
        }
        if previous >= self.generation
            || slot.acknowledgement.load(Ordering::Acquire) != previous
            || slot.acknowledged_transaction.load(Ordering::Acquire) != previous_transaction
        {
            return Err("deferred range acknowledged prematurely");
        }
        Ok(previous)
    }

    pub(crate) fn release_deferred(&self, target: usize) -> Result<(), &'static str> {
        REQUESTS[target].defer_ack.store(false, Ordering::Release);
        send_interrupt(target as u32, VECTOR)
    }

    /// Returns the mask of CPUs that executed INVLPG. All remaining targets
    /// acknowledged that they had already switched away from this root.
    pub(crate) fn finish(self) -> Result<u8, &'static str> {
        let deadline = interrupts::ticks() + 100;
        let mut missing = self.targets;
        let mut invalidated = 0;
        loop {
            let deadline_elapsed = interrupts::ticks() >= deadline;
            for (target, slot) in target_slots(missing) {
                if slot.acknowledgement.load(Ordering::Acquire) == self.generation
                    && slot.acknowledged_transaction.load(Ordering::Acquire) == self.transaction
                {
                    let bit = 1 << target;
                    missing &= !bit;
                    if slot.invalidated.load(Ordering::Relaxed) {
                        invalidated |= bit;
                    }
                }
            }
            if missing == 0 {
                for (_, slot) in target_slots(self.targets) {
                    slot.pending.store(0, Ordering::Release);
                }
                return Ok(invalidated);
            }
            if deadline_elapsed {
                writeln!(
                    Serial,
                    "smp-range: timeout generation={} targets={:#x} missing={missing:#x}",
                    self.generation, self.targets,
                )
                .ok();
                return Err("range shootdown acknowledgement timed out");
            }
            core::hint::spin_loop();
        }
    }
}

fn target_slots(targets: u8) -> impl Iterator<Item = (usize, &'static RequestSlot)> {
    REQUESTS
        .iter()
        .enumerate()
        .filter(move |(cpu, _)| targets & (1 << cpu) != 0)
}

fn next_transaction() -> Result<u64, &'static str> {
    let transaction = NEXT_TRANSACTION.fetch_add(1, Ordering::Relaxed);
    if transaction == 0 || transaction == u64::MAX {
        return Err("range shootdown transaction exhausted");
    }
    Ok(transaction)
}

fn wait_ack(
    slot: &RequestSlot,
    generation: u32,
    transaction: u64,
    error: &'static str,
) -> Result<(), &'static str> {
    let deadline = interrupts::ticks() + 100;
    loop {
        if slot.acknowledgement.load(Ordering::Acquire) == generation
            && slot.acknowledged_transaction.load(Ordering::Acquire) == transaction
        {
            return Ok(());
        }
        if interrupts::ticks() >= deadline {
            return Err(error);
        }
        core::hint::spin_loop();
    }
}

pub(crate) fn on_range_ipi() {
    let slot = &REQUESTS[lapic_id() as usize];
    let generation = slot.pending.load(Ordering::Acquire);
    let transaction = slot.transaction.load(Ordering::Acquire);
    if generation != 0
        && transaction != 0
        && (generation != slot.acknowledgement.load(Ordering::Relaxed)
            || transaction != slot.acknowledged_transaction.load(Ordering::Relaxed))
    {
        slot.arrived.store(generation, Ordering::Release);
        if slot.defer_ack.load(Ordering::Acquire) {
            slot.deferred_deliveries.fetch_add(1, Ordering::Release);
        } else {
            let invalidated = read_cr3() == slot.root.load(Ordering::Relaxed);
            if invalidated {
                invalidate_range(
                    slot.first.load(Ordering::Relaxed),
                    slot.pages.load(Ordering::Relaxed),
                );
            }
            // QianOS uses no PCID and no global user translations. A different
            // CR3 proves the CPU either flushed this root or never loaded it.
            slot.invalidated.store(invalidated, Ordering::Relaxed);
            slot.acknowledgement.store(generation, Ordering::Relaxed);
            slot.acknowledged_transaction
                .store(transaction, Ordering::Release);
        }
    }
    lapic_eoi();
}

fn invalidate_range(first: u64, pages: u32) {
    if pages >= FULL_FLUSH_THRESHOLD {
        reload_cr3();
        return;
    }
    for index in 0..u64::from(pages) {
        let address = first + index * PAGE_SIZE;
        unsafe { asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags)) };
    }
}

struct Replacement {
    pages: [UserPageReplacement; 2],
    root: u64,
    phase: *const AtomicU64,
}

impl Replacement {
    fn new(memory: &mut Memory, task: &Task, switched_root: bool) -> Result<Self, &'static str> {
        let root = task.user_root();
        unsafe {
            memory
                .map_user_page(root, CONTROL, true, false)?
                .add(8)
                .write(switched_root.into());
            memory
                .map_user_page(root, FIRST_PAGE, false, false)?
                .write(0x35);
            memory
                .map_user_page(root, SECOND_PAGE, false, false)?
                .write(0x4a);
        }
        let phase = unsafe { memory.smp_control_word(root, CONTROL)? };
        let first = memory.smp_prepare_user_replacement(root, FIRST_PAGE, 0x6c)?;
        let second = match memory.smp_prepare_user_replacement(root, SECOND_PAGE, 0x97) {
            Ok(page) => page,
            Err(error) => {
                memory.smp_cancel_user_replacement(first);
                return Err(error);
            }
        };
        Ok(Self {
            pages: [first, second],
            root: task.root(),
            phase,
        })
    }

    fn wait_for_warm(&self) -> Result<(), &'static str> {
        let phase = unsafe { &*self.phase };
        let deadline = interrupts::ticks() + 100;
        while phase.load(Ordering::Acquire) != WARM {
            if interrupts::ticks() >= deadline {
                return Err("remote task did not warm both range pages");
            }
            core::hint::spin_loop();
        }
        Ok(())
    }

    fn replace(self, memory: &mut Memory) -> Result<RangeEvidence, &'static str> {
        let source = lapic_id();
        let [first_page, second_page] = self.pages;
        let first_page = unsafe { first_page.install() };
        let second_page = unsafe { second_page.install() };
        let first = first_page.physical_address();
        let second = second_page.physical_address();
        let mut coalescer = RangeCoalescer::new();
        coalescer.push(self.root, first_page.address(), 1)?;
        coalescer.push(self.root, second_page.address(), 1)?;
        let (span, merged) = coalescer.take_single()?;
        if span.first != FIRST_PAGE || span.pages != PAGES || merged != 1 {
            return Err("adjacent range shootdown did not coalesce");
        }
        let request = RangeRequest::publish(span.root, span.first, span.pages, true)?;
        let target = request.target;
        let generation = request.generation;
        let stale = request.slot.acknowledgement.load(Ordering::Acquire);
        request.send()?;
        wait_value(
            &request.slot.arrived,
            generation,
            "range IPI did not arrive",
        )?;
        if request.wait().is_ok() {
            return Err("deferred range IPI acknowledged before release");
        }
        let probe = memory.smp_allocate_page()?;
        if probe == first || probe == second {
            return Err("range allocated a frame before matching acknowledgement");
        }
        memory.smp_release_frame(probe);
        request.slot.defer_ack.store(false, Ordering::Release);
        request.send()?;
        let invalidated = request.finish()?;
        // Allocate both frames again to verify that this precise pair was
        // unavailable until acknowledgement and is now back in the allocator.
        unsafe {
            memory.smp_release_detached_page(first_page);
            memory.smp_release_detached_page(second_page);
        }
        let recycled_second = memory.smp_allocate_page()?;
        let recycled_first = memory.smp_allocate_page()?;
        if (recycled_first, recycled_second) != (first, second) {
            return Err("range did not reap both revoked frames");
        }
        memory.smp_release_frame(recycled_first);
        memory.smp_release_frame(recycled_second);
        unsafe { &*self.phase }.store(REPLACED, Ordering::Release);
        Ok(RangeEvidence {
            source,
            target,
            generation,
            invalidated,
            stale,
            first,
            second,
            probe,
        })
    }
}

struct RangeEvidence {
    source: u32,
    target: u32,
    generation: u32,
    invalidated: bool,
    stale: u32,
    first: u64,
    second: u64,
    probe: u64,
}

struct ApCommand {
    replacement: Replacement,
    memory: *mut Memory,
}

struct CommandSlot {
    request: UnsafeCell<MaybeUninit<ApCommand>>,
    reply: UnsafeCell<MaybeUninit<RangeEvidence>>,
    state: AtomicU32,
}

// BSP publishes one request, AP consumes it once and publishes one result.
unsafe impl Sync for CommandSlot {}

const IDLE: u32 = 0;
const DISPATCHED: u32 = 1;
const STOPPED: u32 = 2;
static COMMAND: CommandSlot = CommandSlot {
    request: UnsafeCell::new(MaybeUninit::uninit()),
    reply: UnsafeCell::new(MaybeUninit::uninit()),
    state: AtomicU32::new(IDLE),
};

static RECIPROCAL_ROOTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static RECIPROCAL_START: AtomicBool = AtomicBool::new(false);
static RECIPROCAL_READY: AtomicU32 = AtomicU32::new(0);
static RECIPROCAL_DONE: AtomicU32 = AtomicU32::new(0);
static RECIPROCAL_AP_GENERATION: AtomicU32 = AtomicU32::new(0);

pub(super) fn run_ap_command() -> bool {
    if RECIPROCAL_START.swap(false, Ordering::AcqRel) {
        let generation = reciprocal(1).unwrap_or_else(|error| lab_halt(error));
        RECIPROCAL_AP_GENERATION.store(generation, Ordering::Release);
        return true;
    }
    if COMMAND.state.load(Ordering::Acquire) != DISPATCHED {
        return false;
    }
    let command = unsafe { (*COMMAND.request.get()).assume_init_read() };
    // The BSP only runs a copied user frame until this reply relinquishes
    // the exclusive borrow of Memory. The fixture also retains the task root.
    let memory = unsafe { &mut *command.memory };
    let evidence = command
        .replacement
        .wait_for_warm()
        .and_then(|()| command.replacement.replace(memory))
        .unwrap_or_else(|error| lab_halt(error));
    unsafe { (*COMMAND.reply.get()).write(evidence) };
    COMMAND.state.store(STOPPED, Ordering::Release);
    true
}

fn reciprocal(cpu: usize) -> Result<u32, &'static str> {
    // Each side stays on its own root until both acknowledgements complete.
    // The BSP keeps both roots mapped and alive throughout this exchange.
    let kernel_root = read_cr3();
    let own_root = RECIPROCAL_ROOTS[cpu].load(Ordering::Relaxed);
    let target_root = RECIPROCAL_ROOTS[cpu ^ 1].load(Ordering::Relaxed);
    unsafe { asm!("mov cr3, {}", in(reg) own_root, options(nostack, preserves_flags)) };
    let result = (|| {
        let request = RangeRequest::publish(target_root, FIRST_PAGE, PAGES, false)?;
        let generation = request.generation;
        RECIPROCAL_READY.fetch_or(1 << cpu, Ordering::Release);
        wait_value(&RECIPROCAL_READY, 3, "both range IPIs were not published")?;
        request.send()?;
        if !request.finish()? {
            return Err("reciprocal IPI missed the active target root");
        }
        RECIPROCAL_DONE.fetch_or(1 << cpu, Ordering::Release);
        wait_value(&RECIPROCAL_DONE, 3, "both range IPIs were not acknowledged")?;
        Ok(generation)
    })();
    unsafe { asm!("mov cr3, {}", in(reg) kernel_root, options(nostack, preserves_flags)) };
    result
}

fn reciprocal_lab(memory: &mut Memory, executable: &[u8]) -> Result<(), &'static str> {
    let bsp = Task::from_elf(memory, executable)?;
    let ap = match Task::from_elf(memory, executable) {
        Ok(task) => task,
        Err(error) => {
            bsp.release(memory);
            return Err(error);
        }
    };
    RECIPROCAL_ROOTS[0].store(bsp.root(), Ordering::Relaxed);
    RECIPROCAL_ROOTS[1].store(ap.root(), Ordering::Relaxed);
    RECIPROCAL_START.store(true, Ordering::Release);
    let bsp_generation = reciprocal(0).unwrap_or_else(|error| lab_halt(error));
    let deadline = interrupts::ticks() + 100;
    let ap_generation = loop {
        let generation = RECIPROCAL_AP_GENERATION.load(Ordering::Acquire);
        if generation != 0 {
            break generation;
        }
        if interrupts::ticks() >= deadline {
            lab_halt("AP did not leave the reciprocal range root");
        }
        core::hint::spin_loop();
    };
    ap.release(memory);
    bsp.release(memory);
    writeln!(Serial, "smp-range: reciprocal generation-0={ap_generation} generation-1={bsp_generation} ack=invlpg").ok();
    Ok(())
}

pub(super) fn run_lab(
    memory: &mut Memory,
    archive: &Archive<'static>,
    scheduler: &mut Scheduler,
) -> Result<(), &'static str> {
    if scheduler.cpu_count() != 2 {
        return Err("range shootdown requires two CPUs");
    }
    let executable = archive.find("/bin/shootdown-range")?.data;
    for (source, switched_root) in [(0, false), (1, false), (0, true)] {
        let mut task = Task::from_elf(memory, executable)?;
        let replacement = match Replacement::new(memory, &task, switched_root) {
            Ok(replacement) => replacement,
            Err(error) => {
                task.release(memory);
                return Err(error);
            }
        };
        let context = task.remote_context();
        let (evidence, stopped) = if source == 0 {
            scheduler
                .dispatch_ap(context, 0)
                .unwrap_or_else(|error| lab_halt(error));
            if switched_root {
                let stopped = scheduler
                    .collect_ap()
                    .unwrap_or_else(|error| lab_halt(error));
                if stopped.entry_vector() != 0x81
                    || task.complete_remote(memory, stopped, false).is_some()
                {
                    lab_halt("range fixture did not switch to the kernel root");
                }
            }
            replacement
                .wait_for_warm()
                .unwrap_or_else(|error| lab_halt(error));
            let evidence = replacement
                .replace(memory)
                .unwrap_or_else(|error| lab_halt(error));
            if switched_root {
                scheduler
                    .dispatch_ap(task.remote_context(), 0)
                    .unwrap_or_else(|error| lab_halt(error));
            }
            (
                evidence,
                scheduler
                    .collect_ap()
                    .unwrap_or_else(|error| lab_halt(error)),
            )
        } else {
            assert_eq!(COMMAND.state.load(Ordering::Acquire), IDLE);
            unsafe {
                (*COMMAND.request.get()).write(ApCommand {
                    replacement,
                    memory,
                });
            }
            COMMAND.state.store(DISPATCHED, Ordering::Release);
            let stopped = scheduler
                .run_local(context, 0)
                .unwrap_or_else(|error| lab_halt(error));
            wait_value(&COMMAND.state, STOPPED, "AP range command did not finish")
                .unwrap_or_else(|error| lab_halt(error));
            let evidence = unsafe { (*COMMAND.reply.get()).assume_init_read() };
            COMMAND.state.store(IDLE, Ordering::Release);
            (evidence, stopped)
        };
        let outcome = check_user_reads(memory, &mut task, stopped);
        task.release(memory);
        outcome?;
        if evidence.invalidated == switched_root {
            return Err("range shootdown used an unexpected CR3 path");
        }
        let RangeEvidence {
            source,
            target,
            generation,
            invalidated,
            stale,
            first,
            second,
            probe,
        } = evidence;
        let ack = if invalidated { "invlpg" } else { "cr3" };
        writeln!(Serial, "smp-range: held source={source} target={target} generation={generation} stale={stale} first={first:#x} second={second:#x} probe={probe:#x}").ok();
        writeln!(Serial, "smp-range: reaped source={source} target={target} generation={generation} first={first:#x} second={second:#x}").ok();
        writeln!(Serial, "smp-range: complete source={source} target={target} generation={generation} pages={PAGES} ack={ack} reads=2").ok();
    }
    reciprocal_lab(memory, executable)
}

fn check_user_reads(
    memory: &Memory,
    task: &mut Task,
    stopped: RemoteSlice,
) -> Result<(), &'static str> {
    if matches!(
        task.complete_remote(memory, stopped, false),
        Some(Slice::Stopped(Outcome::Exit { status: 0, .. }))
    ) {
        return Ok(());
    }
    Err("user task did not observe both new range pages")
}

fn lab_halt(error: &str) -> ! {
    writeln!(Serial, "smp-range: error {error}").ok();
    crate::halt()
}
