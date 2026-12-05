use alloc::boxed::Box;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::initramfs::Archive;
use crate::memory::Memory;
#[cfg(smp_performance_lab)]
use crate::smp::performance;
use crate::smp::{self, RangeRequest, Scheduler, SpinLock};
use crate::spin::Guard;
use crate::user::{Outcome, RemoteContext, RemoteSlice, Slice, Task};
use crate::vmem::{LiveRange, RangeChange};
use crate::{ata, interrupts, Serial};

use super::{Processes, State, CAPACITY, EBUSY, INIT_PID, QUANTUM};

static RUNTIME: SpinLock<Option<Box<Runtime>>> = SpinLock::new(None);
static PUBLISHED: AtomicBool = AtomicBool::new(false);
static AP_STOPPED: AtomicBool = AtomicBool::new(false);
static STOP_EPOCH: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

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
    cursor: [usize; 2],
    idle: [bool; 2],
    pub(super) roots: [Option<u64>; 2],
    live_change: Option<u64>,
    quantum: u8,
    epoch_wait: bool,
    next_sequence: u64,
}

impl ProcessCpus {
    fn new(count: usize, quantum: u8, epoch_wait: bool) -> Self {
        Self {
            count,
            cursor: [0; 2],
            idle: [false, count == 2],
            roots: [None; 2],
            live_change: None,
            quantum,
            epoch_wait,
            next_sequence: 0,
        }
    }

    fn target(&self, pid: u64) -> usize {
        usize::from(self.count == 2 && pid != INIT_PID)
    }

    fn release_root(&mut self, cpu: usize) {
        self.roots[cpu] = None;
        STOP_EPOCH[cpu].fetch_add(1, Ordering::Release);
    }
}

struct Runtime {
    memory: Memory,
    processes: Processes,
    kernel_root: u64,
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

struct PendingRange {
    root: u64,
    range: LiveRange,
    request: RangeRequest,
    operation: &'static str,
}

impl PendingRange {
    fn finish(self, cpu: usize, index: usize, pid: u64) {
        let Self {
            root,
            range,
            request,
            operation,
        } = self;
        let target = request.target;
        let generation = request.generation;
        // Keep interrupts enabled and release the runtime lock during the wait.
        request.send().unwrap_or_else(|error| fatal(error));
        let invalidated = request.finish().unwrap_or_else(|error| fatal(error));

        let mut guard = RUNTIME.lock();
        let runtime = guard.as_mut().expect("active process scheduler");
        assert_eq!(runtime.cpus().live_change, Some(root));
        let retired = range.retired_frames().count();
        let address = range.first();
        let pages = range.pages();
        let ack = if invalidated { "invlpg" } else { "cr3" };
        writeln!(Serial, "smp-concurrent: vmem ack cpu={cpu} target={target} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={generation} op={operation} ack={ack}").ok();
        unsafe { range.finish(&mut runtime.memory, pid) };
        writeln!(Serial, "smp-concurrent: vmem complete cpu={cpu} target={target} pid={pid} root={root:#x} address={address:#x} pages={pages} generation={generation} op={operation} retired={retired}").ok();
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
) -> (Memory, Result<Outcome, &'static str>) {
    let mut processes = match Processes::new(&mut memory, init, archive) {
        Ok(processes) => processes,
        Err(error) => return (memory, Err(error)),
    };
    // Give the live-range fixture time to probe a warmed translation within
    // one slice. Ordinary archives still use the normal local quantum.
    let quantum = if archive.find("/etc/cow-rendezvous-test").is_ok() {
        0
    } else if archive.find("/etc/live-vmem-test").is_ok() {
        64
    } else {
        QUANTUM
    };
    let epoch_wait = archive
        .find("/etc/smp-stop-wait")
        .is_ok_and(|file| file.data == b"epoch");
    processes.concurrent = Some(ProcessCpus::new(scheduler.cpu_count(), quantum, epoch_wait));
    *RUNTIME.lock() = Some(Box::new(Runtime {
        memory,
        processes,
        kernel_root: scheduler.kernel_root(),
        outcome: None,
    }));
    PUBLISHED.store(true, Ordering::Release);
    run_cpu(0);
    if scheduler.cpu_count() == 2 {
        let deadline = interrupts::ticks().saturating_add(100);
        while !AP_STOPPED.load(Ordering::Acquire) {
            if interrupts::ticks() >= deadline {
                // The AP may still hold its task's root.
                fatal("AP did not quiesce after init exited");
            }
            core::hint::spin_loop();
        }
    }
    let Runtime {
        mut memory,
        processes,
        outcome,
        ..
    } = *RUNTIME.lock().take().expect("published process scheduler");
    processes.cleanup(&mut memory);
    (memory, outcome.expect("init outcome"))
}

pub(crate) fn concurrent_ap() -> ! {
    while !PUBLISHED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    run_cpu(1);
    AP_STOPPED.store(true, Ordering::Release);
    crate::halt()
}

fn run_cpu(cpu: usize) {
    loop {
        let (work, peer, polls_disk, waits_key, tick) = {
            let mut guard = MeasuredGuard::lock(true);
            let runtime = guard.guard.as_mut().expect("active process scheduler");
            let tick = interrupts::ticks();
            runtime.service(cpu, tick);
            if runtime.outcome.is_some() {
                break;
            }
            let work = runtime.dispatch(cpu);
            let notify = runtime.should_notify(cpu);
            (
                work,
                notify,
                runtime.processes.disk.busy(),
                runtime.processes.oldest_reader().is_some(),
                tick,
            )
        };
        notify_peer(cpu, peer);
        let Some(work) = work else {
            smp::idle_when(|| {
                // The peer may need the BSP's PIT while holding this lock.
                let Some(runtime) = RUNTIME.try_lock() else {
                    return false;
                };
                let runtime = runtime.as_ref().expect("idle process scheduler");
                runtime.outcome.is_none()
                    && runtime.next_task(cpu).is_none()
                    && (cpu != 0
                        || (tick == interrupts::ticks()
                            && (!waits_key || !interrupts::key_pending())
                            && (!polls_disk || !ata::irq_pending())))
            });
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
                runtime.complete(cpu, index, pid, sequence, result.take().unwrap());
                break runtime.should_notify(cpu);
            }
            if runtime.outcome.is_none()
                && runtime.cpus().live_change.is_none()
                && runtime.cpus().roots[cpu ^ 1] == Some(root)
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
                    break RUNTIME
                        .lock()
                        .as_ref()
                        .expect("active process scheduler")
                        .should_notify(cpu);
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
                .then(|| STOP_EPOCH[cpu ^ 1].load(Ordering::Relaxed));
            drop(guard);
            if let Some(epoch) = epoch {
                while STOP_EPOCH[cpu ^ 1].load(Ordering::Acquire) == epoch
                    && interrupts::ticks() < deadline
                {
                    core::hint::spin_loop();
                }
            } else {
                core::hint::spin_loop();
            }
        };
        notify_peer(cpu, peer);
    }
    notify_peer(cpu, true);
}

fn notify_peer(cpu: usize, notify: bool) {
    if notify {
        let cpus = RUNTIME
            .lock()
            .as_ref()
            .map_or(0, |runtime| runtime.cpus().count);
        if cpus == 2 {
            smp::notify(cpu ^ 1).unwrap_or_else(|error| fatal(error));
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
    fn cpus(&self) -> &ProcessCpus {
        self.processes.concurrent.as_ref().expect("concurrent CPUs")
    }

    fn cpus_mut(&mut self) -> &mut ProcessCpus {
        self.processes.concurrent.as_mut().expect("concurrent CPUs")
    }

    fn next_task(&self, cpu: usize) -> Option<usize> {
        let cpus = self.cpus();
        (0..CAPACITY)
            .map(|offset| (cpus.cursor[cpu] + offset) % CAPACITY)
            .filter(|&index| {
                self.processes.slots[index].as_ref().is_some_and(|process| {
                    if process.state != State::Ready || cpus.target(process.pid) != cpu {
                        return false;
                    }
                    let root = process.task.as_ref().expect("ready task").root();
                    !self.processes.slots.iter().flatten().any(|other| {
                        matches!(other.state, State::TrapPending { .. })
                            && other.task.as_ref().is_some_and(|task| task.root() == root)
                    }) && !self
                        .processes
                        .disk_completion
                        .is_some_and(|(ticket, _)| self.processes.disk_wait_uses_root(ticket, root))
                })
            })
            .min_by_key(|&index| self.processes.schedule_key(index))
    }

    fn dispatch(&mut self, cpu: usize) -> Option<Work> {
        let index = self.next_task(cpu);
        self.cpus_mut().idle[cpu] = index.is_none();
        let index = index?;
        self.processes.advance_virtual_clock(index);
        let root = self.processes.ready_task(index).root();
        let cpus = self.cpus_mut();
        assert!(cpus.roots[cpu].is_none());
        cpus.roots[cpu] = Some(root);
        cpus.cursor[cpu] = (index + 1) % CAPACITY;
        cpus.next_sequence += 1;
        let sequence = cpus.next_sequence;
        let quantum = cpus.quantum;
        let context = self.processes.measured_context(index, sequence, true);
        let process = self.processes.slots[index]
            .as_mut()
            .expect("dispatched process");
        process.state = State::Running { cpu, sequence };
        let pid = process.pid;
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
        let request = RangeRequest::for_peer(root, range.first(), range.pages())
            .unwrap_or_else(|error| fatal(error));
        writeln!(
            Serial,
            "smp-concurrent: vmem shootdown cpu={cpu} target={} pid={pid} root={root:#x} address={:#x} pages={} generation={} op={operation}",
            request.target, range.first(), range.pages(), request.generation
        ).ok();
        self.cpus_mut().live_change = Some(root);
        // Protect this root from both trap commits and deferred copyout/
        // reclaim when the peer has already announced its stop.
        self.cpus_mut().roots[cpu] = Some(root);
        Some(PendingRange {
            root,
            range,
            request,
            operation,
        })
    }

    fn complete(&mut self, cpu: usize, index: usize, pid: u64, sequence: u64, result: RemoteSlice) {
        let process = self.processes.slots[index]
            .as_ref()
            .expect("stopped process");
        assert!(process.pid == pid && process.state == (State::TrapPending { cpu, sequence }));
        if self.outcome.is_some() {
            return;
        }
        let root = process.task.as_ref().expect("stopped task").root();
        debug_assert!(!self.processes.has_address_space_owner(root));
        writeln!(
            Serial,
            "smp-concurrent: process commit cpu={cpu} pid={pid} seq={sequence} root={root:#x}"
        )
        .ok();
        let waiting = self.waiting();
        self.processes.record_concurrent_stop(index, result.ticks());
        if let Some(outcome) = self
            .processes
            .complete_batch_slice(&mut self.memory, index, result)
        {
            self.outcome = Some(Ok(outcome));
        }
        if let Some(process) = self.processes.slots[index].as_ref() {
            if let Some((reason, ticket)) = wait_data(process.state) {
                writeln!(Serial, "smp-concurrent: process block cpu={cpu} pid={pid} reason={reason} ticket={ticket}").ok();
            }
        }
        self.log_wakes(waiting);
    }

    fn service(&mut self, cpu: usize, tick: u64) {
        if self.outcome.is_some() {
            return;
        }
        let waiting = self.waiting();
        let processes = &mut self.processes;
        if cpu == 0 {
            processes.service_disk(&mut self.memory);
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
        if cpu == 0
            && self.cpus().roots.iter().all(Option::is_none)
            && !self.processes.has_waiters()
            && !self
                .processes
                .slots
                .iter()
                .flatten()
                .any(|process| matches!(process.state, State::TrapPending { .. }))
            && self.next_task(0).is_none()
            && self.next_task(1).is_none()
        {
            self.outcome = Some(Err(
                "concurrent process table has no runnable process or device waiter",
            ));
        }
    }

    fn should_notify(&self, cpu: usize) -> bool {
        self.cpus().count == 2
            && self.cpus().idle[cpu ^ 1]
            && (self.outcome.is_some()
                || self.next_task(cpu ^ 1).is_some()
                || (cpu == 1
                    && self.processes.slots.iter().flatten().any(|process| {
                        process.state.disk_ticket().is_some()
                            || matches!(process.state, State::PageReadFailed(_))
                    })))
    }

    fn waiting(&self) -> [Option<(u64, State)>; CAPACITY] {
        core::array::from_fn(|index| {
            let process = self.processes.slots[index].as_ref()?;
            wait_data(process.state).map(|_| (process.pid, process.state))
        })
    }

    fn log_wakes(&self, waiting: [Option<(u64, State)>; CAPACITY]) {
        for (previous, current) in waiting.into_iter().zip(&self.processes.slots) {
            let Some(((pid, state), current)) = previous.zip(current.as_ref()) else {
                continue;
            };
            if pid == current.pid && current.state == State::Ready {
                let (reason, ticket) = wait_data(state).expect("blocked state");
                let cpu = self.cpus().target(pid);
                writeln!(Serial, "smp-concurrent: process wake cpu={cpu} pid={pid} reason={reason} ticket={ticket}").ok();
            }
        }
    }
}

impl State {
    pub(super) fn disk_ticket(self) -> Option<u64> {
        match self {
            Self::WaitingDisk { ticket, .. } | Self::WaitingFilePage { ticket, .. } => Some(ticket),
            Self::WaitingSwapIn(wait) => Some(wait.ticket),
            _ => None,
        }
    }
}

fn wait_data(state: State) -> Option<(&'static str, u64)> {
    Some(match state {
        State::WaitingDisk { ticket, .. } => ("disk", ticket),
        State::WaitingFilePage { ticket, .. } => ("file-page", ticket),
        State::WaitingSwapIn(wait) => ("swap-in", wait.ticket),
        State::WaitingFutex { ticket, .. } => ("futex", ticket),
        State::WaitingMutex { ticket, .. } => ("mutex", ticket),
        State::WaitingKey(ticket) => ("key", ticket),
        State::WaitingChild(pid) => ("child", pid),
        State::WaitingPipe(_) => ("pipe", 0),
        State::WaitingPoll(_) => ("poll", 0),
        _ => return None,
    })
}
