use alloc::boxed::Box;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::initramfs::Archive;
use crate::memory::{
    CopiedCowPage, CopiedDiskFilePage, CopiedSwapPage, Frame, FrameAllocator, Memory,
    PreparedCowCopy, PreparedDiskFilePage, PreparedSwapOut, PreparedSwapPage, ReclaimPolicy,
    SwapReclaimProbe, ZeroedAnonymousPage, PAGE_SIZE,
};
#[cfg(smp_performance_lab)]
use crate::smp::performance;
use crate::smp::{self, RangeBatch, RangeRequest, Scheduler, SpinLock, MAX_CPUS};
use crate::spin::Guard;
use crate::user::{Outcome, RemoteContext, RemoteSlice, Slice, Task};
use crate::vmem::{BackingFault, FaultRegion, LiveRange, RangeChange};
use crate::{ata, interrupts, Serial};

use super::{DiskRead, Processes, State, CAPACITY, EBUSY, INIT_PID, QUANTUM};

mod held_disk_test;
mod locality;
mod park_test;
mod swap_replay_test;
use held_disk_test::HeldDiskTest;
pub(crate) use park_test::on_ipi as park_test_on_ipi;
use swap_replay_test::SwapReplayTest;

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

pub(crate) fn notify_ipi(cpu: usize) {
    if cpu < MAX_CPUS {
        NOTIFY_MAILBOX[cpu].consume();
    }
}

static RUNTIME: SpinLock<Option<Box<Runtime>>> = SpinLock::new(None);
static PUBLISHED: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicU32 = AtomicU32::new(0);
static STOP_EPOCH: AtomicU64 = AtomicU64::new(0);
static NOTIFY_MAILBOX: [NotifyMailbox; MAX_CPUS] = [const { NotifyMailbox::new() }; MAX_CPUS];
static NOTIFY_MAILBOX_ENABLED: AtomicBool = AtomicBool::new(false);
static RANGE_OBSERVER_FRAME: AtomicU64 = AtomicU64::new(0);
const RANGE_TEST_GATE: u64 = 0x60400000;
const RANGE_OBSERVER_PAGE: u64 = 0x60010000;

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

struct MeasuredGuard {
    guard: Guard<'static, Option<Box<Runtime>>>,
    #[cfg(smp_performance_lab)]
    acquired: Option<u64>,
    #[cfg(smp_performance_lab)]
    record: bool,
}

impl MeasuredGuard {
    fn lock(record: bool) -> Self {
        #[cfg(not(smp_performance_lab))]
        let _ = record;
        #[cfg(smp_performance_lab)]
        let start = performance::trace_timestamp();
        let guard = RUNTIME.lock();
        #[cfg(smp_performance_lab)]
        let acquired = performance::trace_timestamp();
        #[cfg(smp_performance_lab)]
        performance::lock_duration("lock", start, record);
        Self {
            guard,
            #[cfg(smp_performance_lab)]
            acquired,
            #[cfg(smp_performance_lab)]
            record,
        }
    }
}

#[cfg(smp_performance_lab)]
impl Drop for MeasuredGuard {
    fn drop(&mut self) {
        performance::lock_duration("hold", self.acquired, self.record);
    }
}

pub(super) struct ProcessCpus {
    count: usize,
    cursor: [usize; MAX_CPUS],
    idle: [bool; MAX_CPUS],
    pub(super) roots: [Option<u64>; MAX_CPUS],
    policy: Option<ReadyPolicy>,
    ready: [u8; MAX_CPUS],
    locality: Option<locality::Locality>,
    placements: [(u64, usize); CAPACITY],
    shootdown_test: Option<bool>,
    independent_root_test: bool,
    live_change: Option<u64>,
    swap_probe_root: Option<u64>,
    quantum: u8,
    epoch_wait: bool,
    next_sequence: u64,
}

impl ProcessCpus {
    fn new(count: usize, quantum: u8, epoch_wait: bool, policy: Option<ReadyPolicy>) -> Self {
        Self {
            count,
            cursor: [0; MAX_CPUS],
            idle: [true; MAX_CPUS],
            roots: [None; MAX_CPUS],
            policy,
            ready: [0; MAX_CPUS],
            locality: None,
            placements: [(0, 0); CAPACITY],
            shootdown_test: None,
            independent_root_test: false,
            live_change: None,
            swap_probe_root: None,
            quantum,
            epoch_wait,
            next_sequence: 0,
        }
    }

    fn target(&self, index: usize, pid: u64) -> usize {
        if pid == INIT_PID || self.count == 1 {
            return 0;
        }
        if self.policy.is_none() {
            return 1;
        }
        let (placed_pid, cpu) = self.placements[index];
        if placed_pid == pid {
            return cpu;
        }
        match self.policy {
            Some(
                ReadyPolicy::Static { skewed: true }
                | ReadyPolicy::Steal { skewed: true }
                | ReadyPolicy::Affinity { skewed: true, .. },
            ) => 1,
            _ => (pid - 1) as usize % self.count,
        }
    }

    fn release_root(&mut self, cpu: usize) {
        if let Some(root) = self.roots[cpu] {
            smp::address_space::leave(root, cpu);
        }
        self.roots[cpu] = None;
        STOP_EPOCH.fetch_add(1, Ordering::Release);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiskService {
    Locked,
    Split,
    SplitBatch,
    SplitCommand,
    SplitCommandReclaim,
    SplitCommandProbe,
}

impl DiskService {
    fn name(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Split => "split",
            Self::SplitBatch => "split-batch",
            Self::SplitCommand => "split-command",
            Self::SplitCommandReclaim => "split-command-reclaim",
            Self::SplitCommandProbe => "split-command-probe",
        }
    }
}

struct Runtime {
    memory: Memory,
    processes: Processes,
    kernel_root: u64,
    disk_service: DiskService,
    held_disk_test: HeldDiskTest,
    swap_replay_test: SwapReplayTest,
    outcome: Option<Result<Outcome, &'static str>>,
}

struct Work {
    context: RemoteContext,
    index: usize,
    pid: u64,
    sequence: u64,
    root: u64,
    kernel_root: u64,
    quantum: u8,
}

struct FaultRequest {
    page: u64,
    error: u64,
    incarnation: u64,
    version: u64,
}

struct AnonymousFault {
    region: u64,
    writable: bool,
    pages_before: usize,
}

enum FaultPage<Cow, Anonymous, Backing> {
    Cow(Cow),
    Anonymous(Anonymous, AnonymousFault),
    Backing(Backing, BackingFault, usize),
}

fn backing_fault_name(page: BackingFault) -> &'static str {
    if page.shared {
        "smp-shmem"
    } else {
        "smp-archive"
    }
}

type PreparedFault = FaultPage<PreparedCowCopy, (), (PreparedDiskFilePage, &'static [u8])>;
type InitializedFault = FaultPage<CopiedCowPage, ZeroedAnonymousPage, CopiedDiskFilePage>;

enum DiskPage<Swap, File> {
    Swap(Swap),
    File(File),
}

type PreparedDiskPage = DiskPage<PreparedSwapPage, PreparedDiskFilePage>;
type CopiedDiskPage = DiskPage<CopiedSwapPage, CopiedDiskFilePage>;

struct PendingRange {
    root: u64,
    transaction: smp::address_space::Transaction,
    range: LiveRange,
    request: PendingRequest,
    operation: &'static str,
}

enum PendingRequest {
    Peer(RangeRequest),
    Targets(RangeBatch, u8, Option<DeferredRangeTest>),
}

enum DeferredRangeTest {
    Legacy { release: bool },
    IndependentRoot { gate: *const AtomicU64 },
}

impl PendingRange {
    fn finish(self, cpu: usize, index: usize, pid: u64) {
        let Self {
            root,
            transaction,
            range,
            request,
            operation,
        } = self;
        // Keep interrupts enabled and release the runtime lock during the wait.
        let (targets, generation, invalidated, legacy) = match request {
            PendingRequest::Peer(request) => {
                let targets = 1 << request.target;
                let generation = request.generation;
                request.send().unwrap_or_else(|error| fatal(error));
                let invalidated = request.finish().unwrap_or_else(|error| fatal(error));
                (
                    targets,
                    generation,
                    if invalidated { targets } else { 0 },
                    true,
                )
            }
            PendingRequest::Targets(request, targets, test) => {
                let generation = request.generation;
                request.send().unwrap_or_else(|error| fatal(error));
                if let Some(DeferredRangeTest::Legacy { release }) = test {
                    let previous = request
                        .test_deferred(3)
                        .unwrap_or_else(|error| fatal(error));
                    {
                        let mut guard = RUNTIME.lock();
                        let memory = &mut guard.as_mut().expect("active process scheduler").memory;
                        let probe = memory
                            .smp_allocate_page()
                            .unwrap_or_else(|error| fatal(error));
                        if range.retired_frames().any(|frame| frame == probe) {
                            fatal("allocator returned a frame before all confirmations");
                        }
                        writeln!(Serial, "smp-scale: vmem held generation={generation} target=3 frame={probe:#x} retired={} previous={previous} deliveries=2", range.retired_frames().count()).ok();
                        memory.smp_release_frame(probe);
                    }
                    if release {
                        let deadline = interrupts::ticks() + 100;
                        while RUNTIME
                            .lock()
                            .as_ref()
                            .expect("active process scheduler")
                            .cpus()
                            .roots[3]
                            == Some(root)
                        {
                            if interrupts::ticks() >= deadline {
                                fatal("test target did not leave the user root");
                            }
                            core::hint::spin_loop();
                        }
                        request
                            .release_deferred(3)
                            .unwrap_or_else(|error| fatal(error));
                    }
                }
                if let Some(DeferredRangeTest::IndependentRoot { gate }) = test {
                    request
                        .test_deferred(2)
                        .unwrap_or_else(|error| fatal(error));
                    // The initiator's root and its shared gate remain pinned.
                    unsafe { (*gate).store(1, Ordering::Release) };
                    let deadline = interrupts::ticks() + 100;
                    let frame = loop {
                        let frame = RANGE_OBSERVER_FRAME.load(Ordering::Acquire);
                        if frame != 0 {
                            break frame;
                        }
                        if interrupts::ticks() >= deadline {
                            fatal("independent root did not allocate during range shootdown");
                        }
                        core::hint::spin_loop();
                    };
                    if range.retired_frames().any(|retired| retired == frame) {
                        fatal("independent root reused a frame before all confirmations");
                    }
                    {
                        let _guard = RUNTIME.lock();
                        writeln!(Serial, "smp-locality: range retained generation={generation} frame={frame:#x} retired={}", range.retired_frames().count()).ok();
                    }
                    request
                        .release_deferred(2)
                        .unwrap_or_else(|error| fatal(error));
                }
                (
                    targets,
                    generation,
                    request.finish().unwrap_or_else(|error| fatal(error)),
                    false,
                )
            }
        };

        let mut guard = RUNTIME.lock();
        let runtime = guard.as_mut().expect("active process scheduler");
        assert_eq!(runtime.cpus().live_change, Some(root));
        let retired = range.retired_frames().count();
        let address = range.first();
        let pages = range.pages();
        for target in 0..MAX_CPUS {
            if targets & (1 << target) != 0 {
                let ack = if invalidated & (1 << target) != 0 {
                    "invlpg"
                } else {
                    "cr3"
                };
                writeln!(Serial, "smp-concurrent: vmem ack cpu={cpu} target={target} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={generation} op={operation} ack={ack}").ok();
            }
        }
        unsafe { range.finish(&mut runtime.memory, pid) };
        smp::address_space::complete(transaction, targets);
        if legacy {
            let target = targets.trailing_zeros();
            writeln!(Serial, "smp-concurrent: vmem complete cpu={cpu} target={target} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={generation} op={operation} retired={retired}").ok();
        } else {
            writeln!(Serial, "smp-scale: vmem complete cpu={cpu} targets={targets:#x} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={generation} op={operation} retired={retired}").ok();
        }
        runtime.processes.slots[index]
            .as_mut()
            .expect("mapping caller")
            .reply(0);
        runtime.cpus_mut().release_root(cpu);
        runtime.cpus_mut().live_change = None;
    }
}

pub(crate) fn run_concurrent(
    mut memory: Memory,
    init: Task,
    archive: &'static Archive<'static>,
    scheduler: &Scheduler,
    policy: Option<ReadyPolicy>,
) -> (Memory, Result<Outcome, &'static str>) {
    let disk_service = match archive.find("/etc/smp-disk-service") {
        Ok(file) if file.data == b"locked" => DiskService::Locked,
        Ok(file) if file.data == b"split" => DiskService::Split,
        Ok(file) if file.data == b"split-batch" => DiskService::SplitBatch,
        Ok(file) if file.data == b"split-command" => DiskService::SplitCommand,
        Ok(file) if file.data == b"split-command-reclaim" => DiskService::SplitCommandReclaim,
        Ok(file) if file.data == b"split-command-probe" => DiskService::SplitCommandProbe,
        Err("initramfs file not found") => DiskService::Split,
        _ => fatal("invalid SMP disk service mode"),
    };
    smp::address_space::reset();
    let mut processes = match Processes::new(&mut memory, init, archive) {
        Ok(processes) => processes,
        Err(error) => return (memory, Err(error)),
    };
    for process in processes.slots.iter().flatten() {
        if let Some(task) = process.task.as_ref() {
            smp::address_space::register(task.root()).unwrap_or_else(|error| fatal(error));
        }
    }
    let count = scheduler.cpu_count();
    let held_disk_test = match archive.find("/etc/smp-test-held-disk") {
        Ok(file)
            if file.data == b"1"
                && count == 2
                && policy.is_none()
                && disk_service == DiskService::SplitCommand =>
        {
            HeldDiskTest::AwaitingGate
        }
        Err("initramfs file not found") => HeldDiskTest::Disabled,
        _ => fatal("invalid held-disk fixture configuration"),
    };
    let stale_test = count >= 3
        && matches!(policy, Some(ReadyPolicy::Affinity { per_cpu: true, .. }))
        && archive
            .find("/etc/smp-test-stale-candidate")
            .is_ok_and(|file| file.data == b"2");
    let stale_reuse = stale_test
        && count == 3
        && archive
            .find("/etc/smp-test-stale-reuse")
            .is_ok_and(|file| file.data == b"1");
    // Keep the gated user slices active until their peers reach the fixture.
    let quantum = if stale_reuse
        || held_disk_test != HeldDiskTest::Disabled
        || archive.find("/etc/cow-rendezvous-test").is_ok()
    {
        0
    } else if archive.find("/etc/live-vmem-test").is_ok() {
        64
    } else {
        QUANTUM
    };
    let epoch_wait = archive
        .find("/etc/smp-stop-wait")
        .is_ok_and(|file| file.data == b"epoch");
    let mut cpus = ProcessCpus::new(count, quantum, epoch_wait, policy);
    if let Some(ReadyPolicy::Affinity {
        per_cpu,
        busy_home_futex,
        ..
    }) = policy
    {
        cpus.locality = Some(locality::Locality::new(per_cpu, stale_test, stale_reuse));
        let placement = if busy_home_futex {
            "busy-home"
        } else {
            "prefer-home"
        };
        writeln!(Serial, "smp-locality: futex placement={placement}").ok();
    }
    park_test::configure(archive, cpus.count, cpus.locality.is_some())
        .unwrap_or_else(|error| fatal(error));
    if policy.is_some() && cpus.count == 4 {
        cpus.independent_root_test = archive
            .find("/etc/smp-test-independent-root")
            .is_ok_and(|file| file.data == b"1");
        cpus.shootdown_test = archive
            .find("/etc/smp-test-shootdown")
            .ok()
            .and_then(|file| match file.data {
                b"release" => Some(true),
                b"timeout" => Some(false),
                _ => None,
            });
    }
    processes.concurrent = Some(cpus);
    let mode = disk_service.name();
    writeln!(Serial, "smp-disk: service mode={mode}").ok();
    NOTIFY_MAILBOX_ENABLED.store(policy.is_some(), Ordering::Release);
    *RUNTIME.lock() = Some(Box::new(Runtime {
        memory,
        processes,
        kernel_root: scheduler.kernel_root(),
        disk_service,
        held_disk_test,
        swap_replay_test: SwapReplayTest::from_archive(
            archive,
            count == 2 && policy.is_none() && disk_service == DiskService::SplitCommand,
        ),
        outcome: None,
    }));
    for mailbox in &NOTIFY_MAILBOX[..scheduler.cpu_count()] {
        mailbox.reset();
    }
    PUBLISHED.store(true, Ordering::Release);
    park_test::await_ap_window();
    run_cpu(0);
    STOPPED.fetch_or(1, Ordering::Release);
    let expected = (1 << scheduler.cpu_count()) - 1;
    let deadline = interrupts::ticks().saturating_add(100);
    while stopped_cpus() != expected {
        if interrupts::ticks() >= deadline {
            writeln!(
                Serial,
                "smp-scale: waiting stopped-mask={:#x} expected={expected:#x}",
                stopped_cpus()
            )
            .ok();
            fatal("AP did not quiesce after init exited");
        }
        core::hint::spin_loop();
    }
    let Runtime {
        mut memory,
        processes,
        outcome,
        ..
    } = *RUNTIME.lock().take().expect("published process scheduler");
    NOTIFY_MAILBOX_ENABLED.store(false, Ordering::Release);
    if policy.is_some() {
        for cpu in 0..scheduler.cpu_count() {
            smp::checked_boot_stack(cpu).unwrap_or_else(|error| fatal(error));
            crate::user::checked_entry_stack(cpu).unwrap_or_else(|error| fatal(error));
        }
    }
    processes.cleanup(&mut memory);
    if matches!(policy, Some(ReadyPolicy::Affinity { .. })) {
        locality::report();
    }
    let result = outcome.expect("init outcome");
    if !matches!(&result, Ok(Outcome::Exit { status: 0, .. })) {
        writeln!(Serial, "smp-concurrent: outcome={result:?}").ok();
    }
    (memory, result)
}

pub(crate) fn stopped_cpus() -> u32 {
    STOPPED.load(Ordering::Acquire)
}

pub(crate) fn concurrent_ap(cpu: usize) -> ! {
    while !PUBLISHED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    run_cpu(cpu);
    STOPPED.fetch_or(1 << cpu, Ordering::Release);
    crate::halt()
}

type DiskCompletion = (u64, Result<usize, i64>);
type WaitSnapshot = [Option<(u64, State)>; CAPACITY];

fn finish_disk_service(
    disk: ata::Disk,
    swap: Option<super::swap::Wait>,
    stage_swap: bool,
    completion: Option<DiskCompletion>,
    frames: &FrameAllocator,
    mode: DiskService,
) -> (MeasuredGuard, WaitSnapshot) {
    let mut publish_guard = None;
    let staged = completion.and_then(|(ticket, result)| {
        if result != Ok(PAGE_SIZE as usize) {
            return None;
        }
        if let Some(wait) = swap {
            // The issued request pins its slot through completion.
            // Publication revalidates the waiter and mapping.
            return (stage_swap && wait.ticket == ticket).then(|| {
                (
                    ticket,
                    PreparedDiskPage::Swap(PreparedSwapPage::from_read(wait.key)),
                )
            });
        }
        let mut guard = MeasuredGuard::lock(true);
        let page = guard
            .guard
            .as_mut()
            .expect("active process scheduler")
            .prepare_file_for_copy(ticket);
        publish_guard = Some(guard);
        page.map(|page| (ticket, PreparedDiskPage::File(page)))
    });
    let copied = if let Some((ticket, staged)) = staged {
        drop(publish_guard.take());
        let data = disk
            .read_result(PAGE_SIZE as usize)
            .try_into()
            .expect("whole swap page");
        let frame = frames
            .try_allocate_data()
            .map(|frame| (frame, false))
            .or_else(|| {
                let wait = swap.filter(|_| mode == DiskService::SplitCommandReclaim)?;
                let mut guard = MeasuredGuard::lock(true);
                let runtime = guard.guard.as_mut().expect("active process scheduler");
                let frame = reclaim_frame_for_swap(runtime, wait);
                if frame.is_none() {
                    publish_guard = Some(guard);
                }
                frame.map(|frame| (frame, true))
            });
        frame.map(|(frame, _reclaimed)| match staged {
            PreparedDiskPage::Swap(page) => {
                let page = page.copy(frame, data);
                #[cfg(smp_performance_lab)]
                if _reclaimed {
                    performance::reclaimed();
                    performance::event("swap-reclaim-staged", 0, ticket, 0);
                }
                writeln!(Serial, "swap-in: staged ticket={ticket}").ok();
                CopiedDiskPage::Swap(page)
            }
            PreparedDiskPage::File(page) => {
                let page = page.copy(frame, data);
                writeln!(Serial, "disk-file: staged ticket={ticket}").ok();
                CopiedDiskPage::File(page)
            }
        })
    } else {
        None
    };
    let mut guard = publish_guard.unwrap_or_else(|| MeasuredGuard::lock(true));
    let mut reserved_root = None;
    let probed = if mode == DiskService::SplitCommandProbe && copied.is_none() {
        let runtime = guard.guard.as_mut().expect("active process scheduler");
        let probe = swap
            .filter(|wait| completion == Some((wait.ticket, Ok(PAGE_SIZE as usize))))
            .and_then(|wait| runtime.reserve_swap_probe(wait).map(|probe| (wait, probe)));
        if let Some((wait, probe)) = probe {
            drop(guard);
            // The waiting task keeps the root alive. The scheduler reservation
            // excludes dispatch, range edits, reclaim and copyout to this root.
            let probed = unsafe { probe.walk() };
            #[cfg(smp_performance_lab)]
            performance::event(
                "swap-reclaim-probe",
                0,
                wait.ticket,
                u64::from(probed.is_some()),
            );
            guard = MeasuredGuard::lock(true);
            reserved_root = Some(wait.key.root);
            probed
        } else {
            None
        }
    } else {
        None
    };
    let runtime = guard.guard.as_mut().expect("active process scheduler");
    let waiting = runtime.waiting();
    #[cfg(smp_performance_lab)]
    let _hold = performance::RuntimeHold::disk();
    if let Some(root) = reserved_root {
        let cpus = runtime.cpus_mut();
        assert_eq!(cpus.swap_probe_root.take(), Some(root));
        cpus.release_root(0);
    }
    let service_ticket = runtime.processes.disk.service_ticket();
    #[cfg(smp_performance_lab)]
    let return_start = performance::trace_timestamp();
    runtime.processes.disk.restore_after_service(disk);
    if let Some((ticket, result)) = completion {
        #[cfg(smp_performance_lab)]
        if swap.is_some_and(|wait| wait.ticket == ticket) {
            performance::trace_elapsed("swap-ata-return", 0, ticket, return_start);
        }
        assert!(runtime.processes.staged_swap.is_none());
        assert!(runtime.processes.staged_file.is_none());
        match copied {
            Some(CopiedDiskPage::Swap(page)) => runtime.processes.staged_swap = Some(page),
            Some(CopiedDiskPage::File(page)) => runtime.processes.staged_file = Some(page),
            None => {}
        }
        if probed.is_some() {
            // Keep the root quiesced through the commit under this same guard.
            assert!(
                swap.is_some_and(|wait| !runtime.processes.has_address_space_owner(wait.key.root))
            );
            runtime
                .processes
                .finish_disk_read(&mut runtime.memory, ticket, result, probed);
        } else if matches!(runtime.swap_replay_test, SwapReplayTest::Disabled) {
            runtime
                .processes
                .publish_disk_read(&mut runtime.memory, ticket, result);
        } else {
            runtime.publish_device_read(swap, (ticket, result));
        }
    }
    if runtime.processes.pressure_swap {
        if let Some(ticket) = service_ticket {
            for process in runtime.processes.slots.iter_mut().flatten() {
                if process.state == State::WaitingPressure(ticket) {
                    process.state = State::Ready;
                }
            }
        }
    }
    #[cfg(smp_performance_lab)]
    drop(_hold);
    (guard, waiting)
}

fn reclaim_frame_for_swap(runtime: &mut Runtime, wait: super::swap::Wait) -> Option<Frame> {
    #[cfg(smp_performance_lab)]
    let _hold = performance::RuntimeHold::disk();
    let root = wait.key.root;
    if runtime.outcome.is_some()
        || runtime.processes.pressure_swap
        || !matches!(runtime.processes.reclaim_policy, ReclaimPolicy::Fixed)
        || runtime.processes.swap_read.map(|read| read.wait) != Some(wait)
        || runtime.processes.has_address_space_owner(root)
    {
        return None;
    }
    let (index, _) = runtime.processes.swap_in_waiter(&runtime.memory, wait)?;
    let task = runtime.processes.ready_task(index);
    runtime.memory.take_fixed_swap_reclaim(task, wait.key)
}

struct ActiveDiskCommand {
    disk: ata::Disk,
    swap: Option<super::swap::Wait>,
    mode: DiskService,
}

fn run_cpu(cpu: usize) {
    let frames = RUNTIME
        .lock()
        .as_ref()
        .expect("active process scheduler")
        .memory
        .frame_allocator();
    let mut cursor = 0;
    let mut command_disk: Option<ActiveDiskCommand> = None;
    loop {
        let command_completion = command_disk.as_mut().and_then(|command| {
            let disk = &mut command.disk;
            if !disk.needs_poll() {
                return None;
            }
            let gated_tick = if disk.has_gated_read() {
                let (tick, release) = {
                    let mut guard = MeasuredGuard::lock(true);
                    let runtime = guard.guard.as_mut().expect("active process scheduler");
                    let now = interrupts::ticks();
                    let release = runtime.update_command_gate(disk);
                    (now, release)
                };
                if release {
                    disk.release_gate();
                }
                Some(tick)
            } else {
                None
            };
            let completion = disk.poll_read_at(gated_tick);
            #[cfg(smp_performance_lab)]
            if let Some((ticket, _)) = completion {
                super::swap::trace_disk_completion(command.swap, ticket);
            }
            completion
        });
        let mut release_command_gate = false;
        let candidate = locality::snapshot(cpu, cursor);
        let (work, peer, polls_disk, waits_key, tick) = {
            let (mut guard, mut waiting) = if let Some(completion) = command_completion {
                let command = command_disk.take().expect("completed command disk");
                finish_disk_service(
                    command.disk,
                    command.swap,
                    true,
                    Some(completion),
                    &frames,
                    command.mode,
                )
            } else {
                let guard = MeasuredGuard::lock(true);
                let waiting = guard
                    .guard
                    .as_ref()
                    .expect("active process scheduler")
                    .waiting();
                (guard, waiting)
            };
            let runtime = guard.guard.as_mut().expect("active process scheduler");
            if cpu == 0
                && runtime.disk_service != DiskService::Locked
                && command_completion.is_none()
            {
                let turn = if let Some(command) = &command_disk {
                    release_command_gate = runtime.update_command_gate(&command.disk);
                    None
                } else {
                    runtime.prepare_disk_service()
                };
                if let Some((mut disk, start)) = turn {
                    let swap = runtime.processes.swap_read.map(|read| read.wait);
                    let stage_swap = !runtime.processes.pressure_swap;
                    let mode = runtime.disk_service;
                    let retain_command = stage_swap
                        && matches!(
                            mode,
                            DiskService::SplitCommand
                                | DiskService::SplitCommandReclaim
                                | DiskService::SplitCommandProbe
                        );
                    let batch_swap =
                        mode == DiskService::SplitBatch && stage_swap && swap.is_some();
                    if runtime.waiting() != waiting {
                        runtime.log_wakes(waiting);
                        runtime.update_ready(waiting);
                    }
                    drop(guard);
                    let completion = match start {
                        Some(read) => read.start(&mut disk),
                        None if batch_swap => disk.poll_swap_read_batch(),
                        None => disk.poll_read(),
                    };
                    if retain_command && completion.is_none() {
                        command_disk = Some(ActiveDiskCommand { disk, swap, mode });
                        guard = MeasuredGuard::lock(true);
                        let runtime = guard.guard.as_mut().expect("active process scheduler");
                        waiting = runtime.waiting();
                        release_command_gate = runtime.update_command_gate(
                            &command_disk.as_ref().expect("retained command disk").disk,
                        );
                    } else {
                        #[cfg(smp_performance_lab)]
                        if let Some((ticket, _)) = completion {
                            super::swap::trace_disk_completion(swap, ticket);
                        }
                        (guard, waiting) =
                            finish_disk_service(disk, swap, stage_swap, completion, &frames, mode);
                    }
                }
            }
            let runtime = guard.guard.as_mut().expect("active process scheduler");
            let tick = interrupts::ticks();
            runtime.service(cpu, tick, waiting);
            if runtime.outcome.is_some() {
                break;
            }
            let work = runtime.dispatch(cpu, candidate);
            cursor = runtime.cpus().cursor[cpu];
            let notify = runtime.should_notify(cpu);
            (
                work,
                notify,
                runtime.processes.disk.busy(),
                runtime.processes.oldest_reader().is_some(),
                tick,
            )
        };
        if release_command_gate {
            command_disk
                .as_mut()
                .expect("active command disk")
                .disk
                .release_gate();
        }
        notify_peers(cpu, peer);
        let Some(work) = work else {
            let mut park_probe = false;
            smp::idle_when(|| {
                let Some(guard) = RUNTIME.try_lock() else {
                    return false;
                };
                let runtime = guard.as_ref().expect("active process scheduler");
                let idle = runtime.outcome.is_none()
                    && runtime.next_task(cpu).is_none()
                    && (cpu != 0
                        || (tick == interrupts::ticks()
                            && (!waits_key || !interrupts::key_pending())
                            && (!polls_disk || !ata::irq_pending())
                            && command_disk
                                .as_ref()
                                .is_none_or(|command| !command.disk.needs_poll())
                            && !runtime.processes.disk.service_gate_release_pending()));
                drop(guard);
                if idle {
                    park_probe = park_test::before_halt(cpu);
                }
                idle
            });
            if park_probe {
                park_test::after_halt(cpu);
            }
            continue;
        };
        let Work {
            context,
            index,
            pid,
            sequence,
            root,
            kernel_root,
            quantum,
        } = work;
        let result =
            smp::run_slice(context, kernel_root, quantum).unwrap_or_else(|error| fatal(error));
        let mut result = Some(result);
        MeasuredGuard::lock(true)
            .guard
            .as_mut()
            .expect("active process scheduler")
            .record_stop(cpu, index, pid, sequence, result.as_ref().unwrap());
        let deadline = interrupts::ticks() + 100;
        let mut rechecks = 0;
        #[cfg(smp_performance_lab)]
        let mut waiting_since = None;
        let peer = loop {
            let mut guard = MeasuredGuard::lock(rechecks == 0);
            let runtime = guard.guard.as_mut().expect("active process scheduler");
            // A pending trap prevents fresh dispatches for this root. Both
            // CPUs publish their CR3 switch before either waits for its peer.
            if !runtime.processes.has_address_space_owner(root) {
                #[cfg(smp_performance_lab)]
                performance::root_wait(pid, rechecks, waiting_since);
                let result = result.take().unwrap();
                if let Some((prepared, mut disk)) =
                    runtime.prepare_swap_out(cpu, index, pid, sequence, &result)
                {
                    drop(guard);
                    // The root stays pinned via PreparingFault and the swap slot
                    // stays reserved while ATA sector writes and flush run off-lock.
                    let write_result = unsafe { prepared.write_and_flush(&mut disk) };
                    guard = MeasuredGuard::lock(true);
                    let runtime = guard.guard.as_mut().expect("active process scheduler");
                    runtime.complete_swap_out(
                        cpu,
                        index,
                        pid,
                        sequence,
                        result,
                        prepared,
                        disk,
                        write_result,
                    );
                } else {
                    #[cfg(smp_performance_lab)]
                    let fault_start = result
                        .page_fault()
                        .and_then(|_| performance::trace_timestamp());
                    let prepared = runtime.prepare_fault(cpu, index, pid, sequence, &result);
                    #[cfg(smp_performance_lab)]
                    performance::trace_elapsed("fault-prepare", pid, sequence, fault_start);
                    let fault = if let Some((request, prepared)) = prepared {
                        drop(guard);
                        if let Some(frame) = frames.try_allocate_data() {
                            let initialized = match prepared {
                                PreparedFault::Cow(prepared) => {
                                    // The source is pinned and the destination has no user mapping.
                                    let copied = unsafe { prepared.copy(frame) };
                                    writeln!(Serial, "smp-cow: copied seq={sequence} cpu={cpu} pid={pid} root={root:#x} address={:#x}", request.page).ok();
                                    InitializedFault::Cow(copied)
                                }
                                PreparedFault::Anonymous((), fault) => {
                                    let frame = ZeroedAnonymousPage::zero(frame);
                                    writeln!(Serial, "smp-anon: zeroed seq={sequence} cpu={cpu} pid={pid} root={root:#x} address={:#x}", request.page).ok();
                                    InitializedFault::Anonymous(frame, fault)
                                }
                                PreparedFault::Backing((prepared, data), page, pages_before) => {
                                    let copied = prepared.copy(frame, data);
                                    let kind = backing_fault_name(page);
                                    writeln!(Serial, "{kind}: copied seq={sequence} cpu={cpu} pid={pid} root={root:#x} address={:#x}", request.page).ok();
                                    InitializedFault::Backing(copied, page, pages_before)
                                }
                            };
                            guard = MeasuredGuard::lock(true);
                            Some((request, initialized))
                        } else {
                            guard = MeasuredGuard::lock(true);
                            let runtime = guard.guard.as_mut().expect("active process scheduler");
                            runtime
                                .fault_allocation_failed(cpu, index, sequence, request, prepared);
                            None
                        }
                    } else {
                        None
                    };
                    let runtime = guard.guard.as_mut().expect("active process scheduler");
                    runtime.complete(cpu, index, pid, sequence, result, fault);
                }
                let runtime = guard.guard.as_mut().expect("active process scheduler");
                // Init runs on the BSP. Return the device at its trap boundary
                // before cleanup or a switch to pressure-driven synchronous I/O.
                if runtime.outcome.is_some() || runtime.processes.pressure_swap {
                    if let Some(command) = command_disk.take() {
                        runtime.processes.disk.restore_after_service(command.disk);
                    }
                }
                if runtime.cpus().locality.is_none() {
                    runtime.refresh_ready();
                }
                break runtime.should_notify(cpu);
            }
            if runtime.outcome.is_none()
                && runtime.cpus().live_change.is_none()
                && !runtime.fault_init_in_progress(root)
            {
                if let Some(change) = result.as_ref().and_then(RemoteSlice::range_change) {
                    #[cfg(smp_performance_lab)]
                    performance::root_wait(pid, rechecks, waiting_since);
                    let pending =
                        runtime.start_range(cpu, index, pid, root, result.take().unwrap(), change);
                    drop(guard);
                    if let Some(pending) = pending {
                        pending.finish(cpu, index, pid);
                    }
                    let mut guard = RUNTIME.lock();
                    let runtime = guard.as_mut().expect("active process scheduler");
                    runtime.refresh_ready();
                    break runtime.should_notify(cpu);
                }
            }
            if interrupts::ticks() >= deadline {
                fatal("address space did not quiesce for trap completion");
            }
            #[cfg(smp_performance_lab)]
            if rechecks == 0 {
                waiting_since = performance::trace_timestamp();
            }
            rechecks += 1;
            let epoch = runtime
                .cpus()
                .epoch_wait
                .then(|| STOP_EPOCH.load(Ordering::Relaxed));
            drop(guard);
            if let Some(epoch) = epoch {
                while STOP_EPOCH.load(Ordering::Acquire) == epoch && interrupts::ticks() < deadline
                {
                    core::hint::spin_loop();
                }
            } else {
                core::hint::spin_loop();
            }
        };
        notify_peers(cpu, peer);
    }
    let targets = {
        let mut guard = RUNTIME.lock();
        let runtime = guard.as_mut().expect("active process scheduler");
        if let Some(command) = command_disk {
            runtime.processes.disk.restore_after_service(command.disk);
        }
        runtime.should_notify(cpu)
    };
    notify_peers(cpu, targets);
}

struct Notifications {
    mask: u8,
    entries: [Option<locality::Ready>; MAX_CPUS],
}

fn notify_peers(source: usize, targets: Notifications) {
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

fn fatal(error: &'static str) -> ! {
    #[cfg(smp_performance_lab)]
    performance::stop_logging_suppression();
    writeln!(Serial, "smp-concurrent: error {error}").ok();
    crate::halt()
}

impl Runtime {
    fn reserve_swap_probe(&mut self, wait: super::swap::Wait) -> Option<SwapReclaimProbe> {
        #[cfg(smp_performance_lab)]
        let _hold = performance::RuntimeHold::disk();
        let root = wait.key.root;
        if self.outcome.is_some()
            || self.processes.pressure_swap
            || !matches!(self.processes.reclaim_policy, ReclaimPolicy::Fixed)
            || self.processes.has_address_space_owner(root)
        {
            return None;
        }
        let read = self.processes.swap_read.filter(|read| read.wait == wait)?;
        let process = self.processes.slots[read.first_waiter].as_ref()?;
        if !process.state.waits_for_swap(&wait) {
            return None;
        }
        let task = process.task.as_ref()?;
        let probe = self.memory.prepare_swap_reclaim_probe(task, wait.key)?;
        let cpus = self.cpus_mut();
        assert!(cpus.swap_probe_root.is_none() && cpus.roots[0].is_none());
        cpus.swap_probe_root = Some(root);
        cpus.roots[0] = Some(root);
        Some(probe)
    }

    fn cpus(&self) -> &ProcessCpus {
        self.processes.concurrent.as_ref().expect("concurrent CPUs")
    }

    fn cpus_mut(&mut self) -> &mut ProcessCpus {
        self.processes.concurrent.as_mut().expect("concurrent CPUs")
    }

    fn refresh_ready(&mut self) {
        self.update_ready([None; CAPACITY]);
    }

    fn update_ready(&mut self, waiting: [Option<(u64, State)>; CAPACITY]) {
        if self.outcome.is_some() {
            return;
        }
        if self.cpus().locality.is_some() {
            let tick = interrupts::ticks();
            let busy_home_futex = matches!(
                self.cpus().policy,
                Some(ReadyPolicy::Affinity {
                    busy_home_futex: true,
                    ..
                })
            );
            for (index, previous) in waiting.into_iter().enumerate() {
                let ready = self.processes.slots[index]
                    .as_ref()
                    .filter(|p| p.state == State::Ready)
                    .map(|process| {
                        let waking = previous.filter(|(pid, _)| *pid == process.pid);
                        let early_futex = busy_home_futex
                            && waking.is_some_and(|(_, state)| {
                                matches!(state, State::WaitingFutex { deadline: None, .. })
                            });
                        locality::ReadyState {
                            pid: process.pid,
                            home: self.cpus().target(index, process.pid),
                            eligible: self.ready_root(index),
                            key: self.processes.schedule_key(index),
                            waking: waking.is_some(),
                            early_futex_root: early_futex
                                .then(|| self.processes.ready_task(index).root()),
                        }
                    });
                self.cpus_mut()
                    .locality
                    .as_mut()
                    .unwrap()
                    .update(index, ready, tick);
            }
            return;
        }
        if self.cpus().policy.is_none() {
            return;
        }
        let mut ready = [0; MAX_CPUS];
        for (index, process) in self.processes.slots.iter().enumerate() {
            if let Some(process) = process.as_ref().filter(|p| p.state == State::Ready) {
                ready[self.cpus().target(index, process.pid)] |= 1 << index;
            }
        }
        self.cpus_mut().ready = ready;
    }

    fn next_task(&self, cpu: usize) -> Option<usize> {
        if self.cpus().locality.is_some() {
            return self.affinity_pick(cpu).map(|entry| entry.index);
        }
        if let Some(index) = self.pick_task(cpu, cpu, false) {
            return Some(index);
        }
        let cpus = self.cpus();
        if !matches!(cpus.policy, Some(ReadyPolicy::Steal { .. })) {
            return None;
        }
        (0..cpus.count)
            .filter(|&source| source != cpu)
            .filter_map(|source| {
                let (index, count) = self.runnable(source, cpu, true);
                index.map(|index| (index, count, core::cmp::Reverse(source)))
            })
            .max_by_key(|&(_, count, source)| (count, source))
            .map(|(index, _, _)| index)
    }

    fn affinity_pick(&self, cpu: usize) -> Option<locality::Ready> {
        let cpus = self.cpus();
        cpus.locality
            .as_ref()?
            .select(cpu, cpus.cursor[cpu], &cpus.roots, interrupts::ticks())
    }

    fn ready_root(&self, index: usize) -> bool {
        let root = self.processes.ready_task(index).root();
        smp::address_space::register(root).unwrap_or_else(|error| fatal(error));
        self.cpus().swap_probe_root != Some(root)
            && !self.processes.slots.iter().flatten().any(|other| {
                matches!(
                    other.state,
                    State::TrapPending { .. } | State::PreparingFault { .. }
                ) && other.task.as_ref().is_some_and(|task| task.root() == root)
            })
            && !self
                .processes
                .disk_completion
                .is_some_and(|(ticket, _)| self.processes.disk_wait_uses_root(ticket, root))
    }

    fn pick_task(&self, source: usize, cpu: usize, migrating: bool) -> Option<usize> {
        self.runnable(source, cpu, migrating).0
    }

    fn runnable(&self, source: usize, cpu: usize, migrating: bool) -> (Option<usize>, usize) {
        let cpus = self.cpus();
        let mut count = 0;
        let index = (0..CAPACITY)
            .map(|offset| (cpus.cursor[cpu] + offset) % CAPACITY)
            .filter(|&index| {
                self.processes.slots[index].as_ref().is_some_and(|process| {
                    if process.state != State::Ready
                        || (migrating && process.pid == INIT_PID)
                        || if cpus.policy.is_some() {
                            cpus.ready[source] & (1 << index) == 0
                        } else {
                            cpus.target(index, process.pid) != source
                        }
                    {
                        return false;
                    }
                    self.ready_root(index)
                })
            })
            .inspect(|_| count += 1)
            .min_by_key(|&index| self.processes.schedule_key(index));
        (index, count)
    }

    fn dispatch(&mut self, cpu: usize, candidate: Option<locality::Snapshot>) -> Option<Work> {
        let index = if let Some(candidate) = candidate {
            let entry = candidate.entry;
            let current = self
                .cpus()
                .locality
                .as_ref()
                .and_then(|queue| queue.item(entry.index));
            if current
                .is_none_or(|item| item.generation != entry.generation || item.pid != entry.pid)
            {
                writeln!(
                    Serial,
                    "smp-locality: stale cpu={cpu} pid={} generation={}",
                    entry.pid, entry.generation
                )
                .ok();
            }
            if candidate.current() && current == Some(entry) && self.ready_root(entry.index) {
                Some(entry.index)
            } else {
                self.next_task(cpu)
            }
        } else {
            self.next_task(cpu)
        };
        if let Some(queue) = self.cpus_mut().locality.as_mut() {
            if queue.consume_notification(cpu) && index.is_none() {
                locality::empty_wake();
            }
            queue.expire_reservation(cpu);
        }
        self.cpus_mut().idle[cpu] = index.is_none();
        let index = index?;
        self.processes.advance_virtual_clock(index);
        let root = self.processes.ready_task(index).root();
        let pid = self.processes.slots[index]
            .as_ref()
            .expect("ready task")
            .pid;
        let source = self.cpus().target(index, pid);
        let cpus = self.cpus_mut();
        #[cfg(smp_performance_lab)]
        if let Some(entry) = cpus
            .locality
            .as_ref()
            .and_then(|queue| queue.item(index))
            .filter(|entry| {
                source != cpu && entry.early_futex_steal(&cpus.roots, interrupts::ticks())
            })
        {
            performance::event("early-futex-steal", pid, entry.generation, source as u64);
        }
        if cpus.policy.is_some() {
            cpus.ready[source] &= !(1 << index);
            cpus.placements[index] = (pid, cpu);
        }
        assert!(cpus.roots[cpu].is_none());
        cpus.roots[cpu] = Some(root);
        smp::address_space::enter(root, cpu);
        cpus.cursor[cpu] = (index + 1) % CAPACITY;
        cpus.next_sequence += 1;
        let sequence = cpus.next_sequence;
        if let Some(queue) = cpus.locality.as_mut() {
            if let Some(item) = queue.item(index) {
                park_test::on_dispatch(cpu, item.pid, item.generation);
            }
            queue.remove(index, cpu, sequence);
            if source != cpu {
                locality::steal_attempt();
            }
        }
        let quantum = cpus.quantum;
        let context = self.processes.measured_context(index, sequence, true);
        let process = self.processes.slots[index]
            .as_mut()
            .expect("dispatched process");
        process.state = State::Running { cpu, sequence };
        if source != cpu {
            #[cfg(smp_performance_lab)]
            performance::migration(pid, sequence, source, cpu);
            writeln!(
                Serial,
                "smp-scale: migrate pid={pid} from={source} to={cpu} seq={sequence}"
            )
            .ok();
        }
        writeln!(
            Serial,
            "smp-concurrent: process dispatch cpu={cpu} pid={pid} seq={sequence} root={root:#x}"
        )
        .ok();
        Some(Work {
            context,
            index,
            pid,
            sequence,
            root,
            kernel_root: self.kernel_root,
            quantum,
        })
    }

    fn record_stop(
        &mut self,
        cpu: usize,
        index: usize,
        pid: u64,
        sequence: u64,
        result: &RemoteSlice,
    ) {
        let process = self.processes.slots[index]
            .as_mut()
            .expect("stopped process");
        assert!(process.pid == pid && process.state == (State::Running { cpu, sequence }));
        writeln!(
            Serial,
            "smp-concurrent: process stop cpu={cpu} pid={pid} seq={sequence} ticks={} vector={:#x} local-queries={}",
            result.ticks(),
            result.entry_vector(),
            result.local_runtime_queries()
        )
        .ok();
        if let Some((address, error)) = result.page_fault() {
            writeln!(Serial, "smp-concurrent: process page-fault cpu={cpu} pid={pid} address={address:#x} error={error:#x}").ok();
        }
        process.state = State::TrapPending { cpu, sequence };
        self.cpus_mut().release_root(cpu);
        if self.cpus().locality.is_some() {
            self.refresh_ready();
        }
    }

    fn start_range(
        &mut self,
        cpu: usize,
        index: usize,
        pid: u64,
        root: u64,
        result: RemoteSlice,
        change: RangeChange,
    ) -> Option<PendingRange> {
        self.processes
            .charge_slice(index, u64::from(result.ticks()));
        let (operation, blocked) = match change {
            RangeChange::Protect { .. } => ("protect", false),
            RangeChange::Unmap { address, .. } => (
                "unmap",
                self.processes.mapping_has_local_mutex_owner(index, address),
            ),
        };
        let task = self.processes.ready_task_mut(index);
        assert!(matches!(
            task.complete_remote(&self.memory, result, false),
            Some(Slice::Vmem(_))
        ));
        let transaction = if blocked {
            Err(EBUSY)
        } else {
            // The runtime lock excludes writers. The calling task remains
            // TrapPending, which pins its root and prevents new dispatches.
            unsafe { task.begin_live_change(&mut self.memory, change) }
        };
        let range = match transaction {
            Ok(range) => range,
            Err(error) => {
                self.processes.slots[index]
                    .as_mut()
                    .expect("mapping caller")
                    .reply(error);
                return None;
            }
        };
        let address = range.first();
        let pages = range.pages();
        let transaction = smp::address_space::begin(root, cpu, operation, address, pages)
            .unwrap_or_else(|error| fatal(error));
        let request = if self.cpus().policy.is_none() {
            let request =
                RangeRequest::for_peer(root, address, pages).unwrap_or_else(|error| fatal(error));
            writeln!(Serial, "smp-concurrent: vmem shootdown cpu={cpu} target={} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={} op={operation}", request.target, request.generation).ok();
            smp::address_space::publish(transaction, 1 << request.target, request.generation);
            PendingRequest::Peer(request)
        } else {
            let targets = self
                .cpus()
                .roots
                .iter()
                .enumerate()
                .fold(0, |mask, (target, owner)| {
                    mask | if *owner == Some(root) { 1 << target } else { 0 }
                });
            let (test, deferred) = if self.cpus().independent_root_test && operation == "unmap" {
                if cpu != 0 || targets != 0x6 || pid != INIT_PID {
                    fatal("independent-root fixture requires source 0 and targets 0x6");
                }
                let root = self.processes.ready_task(index).user_root();
                let gate = unsafe { self.memory.smp_control_word(root, RANGE_TEST_GATE) }
                    .unwrap_or_else(|error| fatal(error));
                (Some(DeferredRangeTest::IndependentRoot { gate }), 1 << 2)
            } else if let Some(release) = self
                .cpus()
                .shootdown_test
                .filter(|_| cpu == 0 && targets == 0xe && operation == "unmap")
            {
                (Some(DeferredRangeTest::Legacy { release }), 1 << 3)
            } else {
                (None, 0)
            };
            let request = RangeBatch::publish(root, address, pages, targets, deferred)
                .unwrap_or_else(|error| fatal(error));
            writeln!(Serial, "smp-scale: vmem shootdown cpu={cpu} targets={targets:#x} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={} op={operation}", request.generation).ok();
            smp::address_space::publish(transaction, targets, request.generation);
            PendingRequest::Targets(request, targets, test)
        };
        self.cpus_mut().live_change = Some(root);
        // Protect this root from both trap commits and deferred copyout/
        // reclaim when the peer has already announced its stop.
        self.cpus_mut().roots[cpu] = Some(root);
        Some(PendingRange {
            root,
            transaction,
            range,
            request,
            operation,
        })
    }

    fn fault_init_in_progress(&self, root: u64) -> bool {
        self.cpus().swap_probe_root == Some(root)
            || self.processes.slots.iter().flatten().any(|process| {
                matches!(process.state, State::PreparingFault { .. })
                    && process
                        .task
                        .as_ref()
                        .is_some_and(|task| task.root() == root)
            })
    }

    fn prepare_swap_out(
        &mut self,
        cpu: usize,
        index: usize,
        pid: u64,
        sequence: u64,
        result: &RemoteSlice,
    ) -> Option<(PreparedSwapOut, ata::Disk)> {
        if self.disk_service == DiskService::Locked
            || self.outcome.is_some()
            || self.processes.disk.busy()
        {
            return None;
        }
        let address = result.swap_out_address()?;
        let process = self.processes.slots[index].as_mut().expect("swap-out task");
        assert!(process.pid == pid && process.state == (State::TrapPending { cpu, sequence }));
        let task = process.task.as_ref().expect("swap-out address space");
        if !task.can_swap_out(address) {
            return None;
        }
        let prepared = self.memory.prepare_swap_out(task.user_root(), address)?;
        let root = task.root();
        process.state = State::PreparingFault { cpu, sequence };
        self.cpus_mut().roots[cpu] = Some(root);
        let disk = self.processes.disk.take_for_service(None);
        Some((prepared, disk))
    }

    #[allow(clippy::too_many_arguments)]
    fn complete_swap_out(
        &mut self,
        cpu: usize,
        index: usize,
        pid: u64,
        sequence: u64,
        result: RemoteSlice,
        prepared: PreparedSwapOut,
        disk: ata::Disk,
        write_result: Result<(), i64>,
    ) {
        self.processes.disk.restore_after_service(disk);
        let process = self.processes.slots[index]
            .as_ref()
            .expect("stopped swap-out process");
        assert!(process.pid == pid && process.state == (State::PreparingFault { cpu, sequence }));
        let task = process.task.as_ref().expect("stopped swap-out task");
        let root = task.root();
        let reply = self
            .memory
            .finish_swap_out(task.user_root(), prepared, write_result);
        self.cpus_mut().release_root(cpu);
        if self.outcome.is_some() {
            return;
        }
        writeln!(
            Serial,
            "smp-concurrent: process commit cpu={cpu} pid={pid} seq={sequence} root={root:#x}"
        )
        .ok();
        let waiting = self.waiting();
        self.processes.record_concurrent_stop(index, result.ticks());
        let process = self.processes.slots[index]
            .as_mut()
            .expect("stopped swap-out process");
        assert!(process.state == State::BatchStopped);
        process.state = State::Ready;
        let task = self.processes.ready_task_mut(index);
        let event = task.complete_remote(&self.memory, result, false);
        assert!(matches!(event, Some(Slice::SwapOut(_))));
        self.processes.slots[index]
            .as_mut()
            .expect("swap-out caller")
            .reply(reply);
        self.log_wakes(waiting);
        if self.cpus().locality.is_some() {
            self.update_ready(waiting);
        }
    }

    fn prepare_fault(
        &mut self,
        cpu: usize,
        index: usize,
        pid: u64,
        sequence: u64,
        result: &RemoteSlice,
    ) -> Option<(FaultRequest, PreparedFault)> {
        let (address, error) = result.page_fault()?;
        if self.outcome.is_some() {
            return None;
        }
        #[cfg(smp_performance_lab)]
        let _hold = performance::RuntimeHold::fault(true);
        let process = self.processes.slots[index].as_mut().expect("faulting task");
        assert!(process.pid == pid && process.state == (State::TrapPending { cpu, sequence }));
        let pages_before = self.memory.available_pages();
        if pages_before <= FrameAllocator::LOCKED_MAPPING_RESERVE {
            // Only the guarded handler may allocate from the reserve.
            return None;
        }
        let task = process.task.as_ref().expect("faulting address space");
        let root = task.root();
        let page = address & !(PAGE_SIZE - 1);
        let (kind, prepared) = if error == 7 {
            let copy = self.memory.prepare_cow_copy(task.user_root(), address)?;
            ("smp-cow", PreparedFault::Cow(copy))
        } else {
            let region = task.fault_region(address, error)?;
            if self.memory.user_page_present(task.user_root(), address)
                || self.memory.swap_key(task.user_root(), page).is_some()
            {
                return None;
            }
            match region {
                FaultRegion::Anonymous { id, writable } => (
                    "smp-anon",
                    PreparedFault::Anonymous(
                        (),
                        AnonymousFault {
                            region: id,
                            writable,
                            pages_before,
                        },
                    ),
                ),
                FaultRegion::Backing(backing) => {
                    let source = self.memory.prepare_fault_backing(
                        backing.backing,
                        backing.offset,
                        backing.shared,
                    )?;
                    (
                        backing_fault_name(backing),
                        PreparedFault::Backing(source, backing, pages_before),
                    )
                }
            }
        };
        let (incarnation, version) = smp::address_space::stamp(root);
        process.state = State::PreparingFault { cpu, sequence };
        // Reserve the quiescent root against other trap commits, copyout and
        // reclaim until this CPU publishes or cancels the copy.
        self.cpus_mut().roots[cpu] = Some(root);
        writeln!(Serial, "{kind}: prepare seq={sequence} cpu={cpu} pid={pid} root={root:#x} incarnation={incarnation} version={version} address={page:#x}").ok();
        Some((
            FaultRequest {
                page,
                error,
                incarnation,
                version,
            },
            prepared,
        ))
    }

    fn fault_allocation_failed(
        &mut self,
        cpu: usize,
        index: usize,
        sequence: u64,
        request: FaultRequest,
        prepared: PreparedFault,
    ) {
        let kind = match prepared {
            PreparedFault::Cow(prepared) => {
                self.memory.cancel_cow_copy(prepared);
                "smp-cow"
            }
            PreparedFault::Anonymous(..) => "smp-anon",
            PreparedFault::Backing(_, backing, _) => backing_fault_name(backing),
        };
        let process = self.processes.slots[index].as_mut().expect("faulting task");
        let pid = process.pid;
        let root = process
            .task
            .as_ref()
            .expect("faulting address space")
            .root();
        process.state = State::TrapPending { cpu, sequence };
        self.cpus_mut().release_root(cpu);
        let page = request.page;
        writeln!(Serial, "{kind}: cancel seq={sequence} cpu={cpu} pid={pid} root={root:#x} address={page:#x} reason=frame-unavailable").ok();
    }

    fn complete(
        &mut self,
        cpu: usize,
        index: usize,
        pid: u64,
        sequence: u64,
        result: RemoteSlice,
        initialized: Option<(FaultRequest, InitializedFault)>,
    ) {
        let process = self.processes.slots[index]
            .as_ref()
            .expect("stopped process");
        let expected = if initialized.is_some() {
            State::PreparingFault { cpu, sequence }
        } else {
            State::TrapPending { cpu, sequence }
        };
        assert!(process.pid == pid && process.state == expected);
        if self.outcome.is_some() && initialized.is_none() {
            return;
        }
        let task = process.task.as_ref().expect("stopped task");
        let root = task.root();
        writeln!(
            Serial,
            "smp-concurrent: process commit cpu={cpu} pid={pid} seq={sequence} root={root:#x}"
        )
        .ok();
        let waiting = self.waiting();
        #[cfg(smp_performance_lab)]
        let fault_hold = performance::RuntimeHold::fault(result.page_fault().is_some());
        let mut fault_published = false;
        if let Some((fault, initialized)) = initialized {
            let current = smp::address_space::stamp(root);
            let valid = self.outcome.is_none() && current == (fault.incarnation, fault.version);
            let (kind, operation) = match initialized {
                InitializedFault::Cow(copied) => {
                    fault_published =
                        self.memory
                            .finish_cow_copy(task.user_root(), pid, copied, valid);
                    ("smp-cow", "cow")
                }
                InitializedFault::Anonymous(
                    frame,
                    AnonymousFault {
                        region,
                        writable,
                        pages_before,
                    },
                ) => {
                    let error = fault.error;
                    let permissions = (valid
                        && task.fault_region(fault.page, error)
                            == Some(FaultRegion::Anonymous {
                                id: region,
                                writable,
                            })
                        && self.memory.swap_key(task.user_root(), fault.page).is_none())
                    .then_some(writable);
                    fault_published = self.memory.finish_anonymous_page(
                        task.user_root(),
                        fault.page,
                        permissions,
                        frame,
                    );
                    if fault_published {
                        writeln!(Serial, "vmem: commit pid={pid} address={:#x} error={error:#x} pages-before={pages_before} pages-after={}", fault.page, self.memory.available_pages()).ok();
                    }
                    ("smp-anon", "anonymous-fault")
                }
                InitializedFault::Backing(copied, backing, pages_before) => {
                    if valid
                        && task.fault_region(fault.page, fault.error)
                            == Some(FaultRegion::Backing(backing))
                    {
                        if let Ok((frame, fresh)) = self.memory.map_copied_fault_backing(
                            task.user_root(),
                            fault.page,
                            backing.writable,
                            backing.shared,
                            copied,
                        ) {
                            fault_published = true;
                            if Serial::enabled() {
                                let address = fault.page;
                                let id = backing.backing;
                                let mode = if fresh { "new" } else { "reuse" };
                                let pages_after = self.memory.available_pages();
                                if backing.shared {
                                    writeln!(Serial, "shmem: fault pid={pid} address={address:#x} id={id} mode={mode} frame={frame:#x} pages-before={pages_before} pages-after={pages_after}").ok();
                                } else {
                                    let offset = backing.offset as u64 * PAGE_SIZE;
                                    writeln!(Serial, "filemap: fault pid={pid} address={address:#x} offset={offset:#x} id={id} mode={mode} frame={frame:#x} pages-before={pages_before} pages-after={pages_after}").ok();
                                }
                            }
                        }
                    } else {
                        self.memory.release_copied_disk_file_page(copied);
                    }
                    (
                        backing_fault_name(backing),
                        if backing.shared {
                            "shared-fault"
                        } else {
                            "archive-fault"
                        },
                    )
                }
            };
            if fault_published {
                smp::address_space::bump(root, operation);
            }
            let disposition = if fault_published { "publish" } else { "cancel" };
            writeln!(Serial, "{kind}: {disposition} seq={sequence} cpu={cpu} pid={pid} root={root:#x} address={:#x} version={}", fault.page, smp::address_space::version(root)).ok();
            self.cpus_mut().release_root(cpu);
        }
        if self.outcome.is_some() {
            return;
        }
        debug_assert!(!self.processes.has_address_space_owner(root));
        let range_observer = self.cpus().independent_root_test
            && pid == 4
            && result.page_fault() == Some((RANGE_OBSERVER_PAGE, 4));
        self.processes.record_concurrent_stop(index, result.ticks());
        if let Some(outcome) =
            self.processes
                .complete_batch_slice(&mut self.memory, index, result, fault_published)
        {
            self.outcome = Some(Ok(outcome));
        }
        #[cfg(smp_performance_lab)]
        drop(fault_hold);
        if range_observer {
            if cpu != 3
                || self
                    .cpus()
                    .live_change
                    .is_none_or(|changing| changing == root)
            {
                fatal("independent-root fixture requires a fault on CPU 3 during shootdown");
            }
            let task = self.processes.ready_task(index);
            let frame = self
                .memory
                .user_frame(task.user_root(), RANGE_OBSERVER_PAGE)
                .unwrap_or_else(|| fatal("independent root did not resolve its fault"));
            writeln!(
                Serial,
                "smp-locality: range observer cpu={cpu} pid={pid} root={root:#x} frame={frame:#x}"
            )
            .ok();
            RANGE_OBSERVER_FRAME.store(frame, Ordering::Release);
        }
        if let Some(process) = self.processes.slots[index].as_ref() {
            if let Some((reason, ticket)) = wait_data(process.state) {
                writeln!(Serial, "smp-concurrent: process block cpu={cpu} pid={pid} reason={reason} ticket={ticket}").ok();
            }
        }
        self.log_wakes(waiting);
        if self.cpus().locality.is_some() {
            self.update_ready(waiting);
        }
    }

    fn prepare_disk_service(&mut self) -> Option<(ata::Disk, Option<DiskRead>)> {
        #[cfg(smp_performance_lab)]
        let _hold = performance::RuntimeHold::disk();
        let processes = &mut self.processes;
        if self.outcome.is_some() {
            return None;
        }
        if !processes.commit_held_disk_read(&mut self.memory) {
            self.release_held_disk_test_root();
            return None;
        }
        let start = if processes.disk.busy() {
            if !processes.disk.needs_poll() {
                return None;
            }
            None
        } else {
            #[cfg(smp_performance_lab)]
            let select_start = performance::trace_timestamp();
            let read = processes.next_disk_read(&mut self.memory)?;
            #[cfg(smp_performance_lab)]
            if read.swap {
                performance::trace_elapsed("swap-ata-select", 0, read.ticket, select_start);
            }
            Some(read)
        };
        #[cfg(smp_performance_lab)]
        let loan_start = performance::trace_timestamp();
        let disk = processes
            .disk
            .take_for_service(start.as_ref().map(|read| read.ticket));
        #[cfg(smp_performance_lab)]
        if let Some(read) = start.as_ref().filter(|read| read.swap) {
            performance::trace_elapsed("swap-ata-loan", 0, read.ticket, loan_start);
        }
        Some((disk, start))
    }

    fn prepare_file_for_copy(&mut self, ticket: u64) -> Option<PreparedDiskFilePage> {
        #[cfg(smp_performance_lab)]
        let _hold = performance::RuntimeHold::disk();
        // Anonymous reclaim may need the drive. Complete under the same
        // guard when it is enabled so staging cannot reserve the last frame
        // while another CPU still sees the drive as loaned out.
        if self.outcome.is_some() || self.processes.pressure_swap {
            return None;
        }
        self.processes
            .prepare_file_completion(&mut self.memory, ticket)
    }

    fn service(&mut self, cpu: usize, tick: u64, waiting: [Option<(u64, State)>; CAPACITY]) {
        if self.outcome.is_some() {
            return;
        }
        let processes = &mut self.processes;
        if cpu == 0 {
            if self.disk_service == DiskService::Locked {
                #[cfg(smp_performance_lab)]
                let _hold = performance::RuntimeHold::disk();
                processes.service_disk(&mut self.memory);
            }
            while let Some((index, outcome)) = processes.next_page_read_failure() {
                if let Some(outcome) = processes.finish_process(&mut self.memory, index, outcome) {
                    self.outcome = Some(Ok(outcome));
                    return;
                }
            }
            processes.wake_futex_timeouts(tick);
            processes.wake_mutex_timeouts(tick);
            processes.wake_readers();
        }
        processes.wake_pipe_waiters(&mut self.memory);
        processes.wake_poll_waiters(&mut self.memory, tick);
        self.log_wakes(waiting);
        self.update_ready(waiting);
        if cpu == 0
            && self.cpus().roots.iter().all(Option::is_none)
            && !self.processes.has_waiters()
            && !self
                .processes
                .slots
                .iter()
                .flatten()
                .any(|process| matches!(process.state, State::TrapPending { .. }))
            && (0..self.cpus().count).all(|cpu| self.next_task(cpu).is_none())
        {
            self.outcome = Some(Err(
                "concurrent process table has no runnable process or device waiter",
            ));
        }
    }

    fn should_notify(&mut self, cpu: usize) -> Notifications {
        let mut notices = Notifications {
            mask: 0,
            entries: [None; MAX_CPUS],
        };
        if self.cpus().locality.is_some() && self.outcome.is_none() {
            return self.affinity_notifications(cpu, notices);
        }
        let cpus = self.cpus();
        for (target, &idle) in cpus.idle[..cpus.count].iter().enumerate() {
            if target != cpu
                && idle
                && (self.outcome.is_some()
                    || self.next_task(target).is_some()
                    || (target == 0
                        && self.processes.slots.iter().flatten().any(|process| {
                            process.state.disk_ticket().is_some()
                                || matches!(process.state, State::PageReadFailed(_))
                        })))
            {
                notices.mask |= 1 << target;
            }
        }
        notices
    }

    fn affinity_notifications(&mut self, cpu: usize, mut notices: Notifications) -> Notifications {
        let count = self.cpus().count;
        let idle = self.cpus().idle;
        for home_only in [true, false] {
            for (target, &idle) in idle[..count].iter().enumerate() {
                if target == cpu || !idle || notices.mask & (1 << target) != 0 {
                    continue;
                }
                if let Some(entry) = self
                    .affinity_pick(target)
                    .filter(|entry| (entry.home == target) == home_only)
                {
                    let queue = self.cpus_mut().locality.as_mut().unwrap();
                    if queue.reserve(target, entry) {
                        notices.mask |= 1 << target;
                        notices.entries[target] = Some(entry);
                    }
                }
            }
        }
        if cpu != 0
            && idle[0]
            && self.processes.slots.iter().flatten().any(|proc| {
                proc.state.disk_ticket().is_some() || matches!(proc.state, State::PageReadFailed(_))
            })
        {
            notices.mask |= 1;
        }
        notices
    }

    fn waiting(&self) -> [Option<(u64, State)>; CAPACITY] {
        core::array::from_fn(|index| {
            let process = self.processes.slots[index].as_ref()?;
            wait_data(process.state).map(|_| (process.pid, process.state))
        })
    }

    fn log_wakes(&self, waiting: [Option<(u64, State)>; CAPACITY]) {
        for (index, (previous, current)) in
            waiting.into_iter().zip(&self.processes.slots).enumerate()
        {
            let Some(((pid, state), current)) = previous.zip(current.as_ref()) else {
                continue;
            };
            if pid == current.pid && current.state == State::Ready {
                let (reason, ticket) = wait_data(state).expect("blocked state");
                let cpu = self.cpus().target(index, pid);
                writeln!(Serial, "smp-concurrent: process wake cpu={cpu} pid={pid} reason={reason} ticket={ticket}").ok();
            }
        }
    }
}

fn wait_data(state: State) -> Option<(&'static str, u64)> {
    Some(match state {
        State::WaitingDisk { ticket, .. } => ("disk", ticket),
        State::WaitingFilePage { ticket, .. } => ("file-page", ticket),
        State::WaitingSwapIn(wait) => ("swap-in", wait.ticket),
        State::WaitingPressure(ticket) => ("pressure", ticket),
        State::WaitingFutex { ticket, .. } => ("futex", ticket),
        State::WaitingMutex { ticket, .. } => ("mutex", ticket),
        State::WaitingKey(ticket) => ("key", ticket),
        State::WaitingChild(pid) => ("child", pid),
        State::WaitingPipe(_) => ("pipe", 0),
        State::WaitingPoll(_) => ("poll", 0),
        _ => return None,
    })
}
