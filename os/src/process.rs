use core::fmt::Write;

use crate::ata::{Disk, Read, ReadMode};
use crate::exec_args::ExecArgs;
use crate::files::{Descriptor, OpenFiles, EBADF, EMFILE, MAX_OPEN};
use crate::initramfs::Archive;
use crate::memory::{BackingId, Memory, ReclaimPolicy, UserRoot, OUT_OF_FRAMES, PAGE_SIZE};
use crate::pipe::{Call, End, Pipes, Request, POLLERR, POLLHUP, POLLIN, POLLNVAL};
#[cfg(smp_performance_lab)]
use crate::smp::performance;
#[cfg(smp_scheduler_lab)]
use crate::smp::Scheduler;
#[cfg(smp_scheduler_lab)]
use crate::user::RemoteSlice;
use crate::user::{FileCall, Outcome, PollRequest, Slice, Task, MAX_POLL_FDS};
use crate::vmem::{self, FutexKey};
use crate::{interrupts, journal, Serial};

#[cfg(smp_scheduler_lab)]
mod concurrent;
mod swap;
mod sync;
#[cfg(smp_scheduler_lab)]
pub(crate) use concurrent::{
    concurrent_ap, notify_ipi, park_test_on_ipi, run_concurrent, stopped_cpus, ReadyPolicy,
};

pub(crate) const CAPACITY: usize = 8;
const INIT_PID: u64 = 1;
const QUANTUM: u8 = 2;
const ENOENT: i64 = -2;
const EIO: i64 = -5;
const ENOEXEC: i64 = -8;
const ECHILD: i64 = -10;
const EAGAIN: i64 = -11;
const ENOMEM: i64 = -12;
const EFAULT: i64 = -14;
const EBUSY: i64 = -16;
const EINVAL: i64 = -22;
const ENFILE: i64 = -23;
const EOVERFLOW: i64 = -75;
const ETIMEDOUT: i64 = -110;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    #[cfg(smp_scheduler_lab)]
    BatchStopped,
    #[cfg(smp_scheduler_lab)]
    Running {
        cpu: usize,
        sequence: u64,
    },
    #[cfg(smp_scheduler_lab)]
    TrapPending {
        cpu: usize,
        sequence: u64,
    },
    WaitingKey(u64),
    WaitingDisk {
        ticket: u64,
        read: Read,
        mode: ReadMode,
    },
    WaitingFilePage {
        ticket: u64,
        backing: BackingId,
        address: u64,
        deferred: bool,
    },
    WaitingSwapIn(swap::Wait),
    WaitingChild(u64),
    WaitingPipe(Request),
    WaitingPoll(PollRequest),
    WaitingFutex {
        key: FutexKey,
        ticket: u64,
        deadline: Option<u64>,
    },
    WaitingMutex {
        key: FutexKey,
        ticket: u64,
        deadline: Option<u64>,
    },
    Exited(i64),
    PageReadFailed(u64),
}

struct Process {
    pid: u64,
    parent: u64,
    state: State,
    task: Option<Task>,
    file_page_retries: u8,
    scheduling: sync::Scheduling,
    #[cfg(smp_performance_lab)]
    perf_ready: u64,
}

struct Processes {
    slots: [Option<Process>; CAPACITY],
    next_pid: u64,
    next_reader: u64,
    next_disk: u64,
    next_futex: u64,
    cursor: usize,
    archive: &'static Archive<'static>,
    pipes: Pipes,
    files: OpenFiles,
    disk: Disk,
    pressure_swap: bool,
    swap_in_mode: swap::Mode,
    reclaim_policy: ReclaimPolicy,
    synchronization: sync::Synchronization,
    #[cfg(smp_scheduler_lab)]
    batch_sequence: u64,
    #[cfg(smp_scheduler_lab)]
    concurrent: Option<concurrent::ProcessCpus>,
    #[cfg(smp_scheduler_lab)]
    disk_completion: Option<(u64, Result<usize, i64>)>,
    #[cfg(smp_scheduler_lab)]
    observe_disk_gate: bool,
    #[cfg(smp_performance_lab)]
    perf_frames: alloc::vec::Vec<u64>,
}

pub(crate) fn run(
    memory: &mut Memory,
    init: Task,
    archive: &'static Archive<'static>,
) -> Result<Outcome, &'static str> {
    run_with_scheduler(
        memory,
        init,
        archive,
        #[cfg(smp_scheduler_lab)]
        None,
    )
}

#[cfg(smp_scheduler_lab)]
pub(crate) fn run_smp(
    memory: &mut Memory,
    init: Task,
    archive: &'static Archive<'static>,
    scheduler: &mut Scheduler,
) -> Result<Outcome, &'static str> {
    run_with_scheduler(memory, init, archive, Some(scheduler))
}

fn run_with_scheduler(
    memory: &mut Memory,
    init: Task,
    archive: &'static Archive<'static>,
    #[cfg(smp_scheduler_lab)] scheduler: Option<&mut Scheduler>,
) -> Result<Outcome, &'static str> {
    let mut processes = Processes::new(memory, init, archive)?;
    let result = processes.schedule(
        memory,
        #[cfg(smp_scheduler_lab)]
        scheduler,
    );
    processes.cleanup(memory);
    result
}

impl Processes {
    fn new(
        memory: &mut Memory,
        init: Task,
        archive: &'static Archive<'static>,
    ) -> Result<Self, &'static str> {
        let swap_in_mode = match swap::Mode::from_archive(archive) {
            Ok(mode) => mode,
            Err(error) => {
                init.release_process(memory, INIT_PID);
                return Err(error);
            }
        };
        let mut processes = Self {
            slots: [const { None }; CAPACITY],
            next_pid: INIT_PID + 1,
            next_reader: 0,
            next_disk: 1,
            next_futex: 0,
            cursor: 0,
            archive,
            pipes: Pipes::default(),
            files: OpenFiles::default(),
            disk: Disk::default(),
            pressure_swap: false,
            swap_in_mode,
            reclaim_policy: ReclaimPolicy::default(),
            synchronization: sync::Synchronization::default(),
            #[cfg(smp_scheduler_lab)]
            batch_sequence: 0,
            #[cfg(smp_scheduler_lab)]
            concurrent: None,
            #[cfg(smp_scheduler_lab)]
            disk_completion: None,
            #[cfg(smp_scheduler_lab)]
            observe_disk_gate: archive.find("/etc/observe-disk-gate").is_ok(),
            #[cfg(smp_performance_lab)]
            perf_frames: alloc::vec::Vec::new(),
        };
        processes.slots[0] = Some(Process::new(INIT_PID, 0, init));
        Ok(processes)
    }

    fn cleanup(mut self, memory: &mut Memory) {
        self.disk.abort_read();
        #[cfg(smp_performance_lab)]
        for frame in self.perf_frames.drain(..) {
            memory.smp_release_frame(frame);
        }
        for process in self.slots.into_iter().flatten() {
            if let Some(task) = process.task {
                release_task(&mut self.pipes, &mut self.files, memory, task, process.pid);
                if process.pid != INIT_PID {
                    writeln!(Serial, "process: cleanup pid={}", process.pid).ok();
                }
            }
        }
    }

    fn active_roots(&self) -> [Option<u64>; 4] {
        #[cfg(smp_scheduler_lab)]
        if let Some(cpus) = self.concurrent.as_ref() {
            return cpus.roots;
        }
        [None; 4]
    }

    fn has_waiters(&self) -> bool {
        #[cfg(smp_scheduler_lab)]
        if self.concurrent.is_some()
            && self
                .slots
                .iter()
                .flatten()
                .any(|process| process.state.disk_ticket().is_some())
        {
            return true;
        }
        self.has_futex_deadlines()
            || self.has_mutex_deadlines()
            || self.has_timed_poll()
            || self.oldest_reader().is_some()
            || self.disk.busy()
    }

    fn has_address_space_owner(&self, root: u64) -> bool {
        self.active_roots().contains(&Some(root))
    }

    fn queue_disk_read(&self) -> bool {
        #[cfg(smp_scheduler_lab)]
        if self.concurrent.is_some() {
            return true;
        }
        self.disk.busy()
    }
}

fn release_task(
    pipes: &mut Pipes,
    files: &mut OpenFiles,
    memory: &mut Memory,
    task: Task,
    pid: u64,
) {
    for end in task.files().pipe_ends() {
        pipes.close(end);
    }
    files.release_all(task.files());
    task.release_process(memory, pid);
}

fn lookup_errno(error: &'static str) -> i64 {
    if error == "invalid initramfs path" {
        EINVAL
    } else {
        ENOENT
    }
}

fn image_errno(error: &'static str) -> i64 {
    if error == OUT_OF_FRAMES {
        ENOMEM
    } else {
        ENOEXEC
    }
}

impl Process {
    fn new(pid: u64, parent: u64, task: Task) -> Self {
        Self {
            pid,
            parent,
            state: State::Ready,
            task: Some(task),
            file_page_retries: 0,
            scheduling: sync::Scheduling::default(),
            #[cfg(smp_performance_lab)]
            perf_ready: 0,
        }
    }

    fn reply(&mut self, value: i64) {
        #[cfg(smp_performance_lab)]
        if let State::WaitingFutex { ticket, .. } = self.state {
            self.perf_ready = performance::ready(self.pid, ticket);
        }
        self.task.as_mut().expect("live task").return_syscall(value);
        self.state = State::Ready;
    }
}

impl Processes {
    fn schedule(
        &mut self,
        memory: &mut Memory,
        #[cfg(smp_scheduler_lab)] mut scheduler: Option<&mut Scheduler>,
    ) -> Result<Outcome, &'static str> {
        loop {
            let tick = interrupts::ticks();
            self.service_disk(memory);
            while let Some((index, outcome)) = self.next_page_read_failure() {
                if let Some(outcome) = self.finish_process(memory, index, outcome) {
                    return Ok(outcome);
                }
            }
            self.wake_futex_timeouts(tick);
            self.wake_mutex_timeouts(tick);
            self.wake_readers();
            self.wake_pipe_waiters(memory);
            self.wake_poll_waiters(memory, interrupts::ticks());
            let older_reader = self.oldest_reader().is_some();
            let Some(index) = self.next_ready() else {
                if !self.has_waiters() {
                    return Err("process table has no runnable process or device waiter");
                }
                let timer_sample = (self.has_futex_deadlines()
                    || self.has_mutex_deadlines()
                    || self.has_timed_poll()
                    || self.disk.busy())
                .then_some(tick);
                interrupts::idle_until_io(older_reader, timer_sample, self.disk.busy());
                continue;
            };
            #[cfg(smp_scheduler_lab)]
            if let Some(scheduler) = scheduler.as_deref_mut() {
                if let Some(outcome) = self.run_batch(memory, index, scheduler)? {
                    return Ok(outcome);
                }
                continue;
            }
            let event = self.run_task(memory, index, older_reader)?;
            if let Some(outcome) = self.handle_slice(memory, index, event) {
                return Ok(outcome);
            }
        }
    }

    fn next_page_read_failure(&self) -> Option<(usize, Outcome)> {
        self.slots.iter().enumerate().find_map(|(index, slot)| {
            let process = slot.as_ref()?;
            let State::PageReadFailed(address) = process.state else {
                return None;
            };
            let task = process.task.as_ref().expect("faulting task");
            (!self.has_address_space_owner(task.root()))
                .then(|| (index, task.disk_page_failure(address)))
        })
    }

    fn handle_slice(&mut self, memory: &mut Memory, index: usize, event: Slice) -> Option<Outcome> {
        if let Slice::Stopped(outcome) = event {
            return self.handle_stopped(memory, index, outcome);
        }
        let disk_queued = matches!(event, Slice::ReadDiskAsync(..)) && self.queue_disk_read();
        let current = self.slots[index].as_mut().expect("ready process");
        let task = current.task.as_mut().expect("ready task");
        match event {
            Slice::Preempted { .. } => {}
            #[cfg(smp_performance_lab)]
            Slice::PerformanceMarker {
                phase,
                units,
                checksum,
            } => {
                let result = match (current.pid, phase) {
                    (INIT_PID, 0 | 1) => performance::marker(phase, units, checksum).map_or_else(
                        |error| {
                            performance::stop_logging_suppression();
                            writeln!(Serial, "smp-perf: error {error}").ok();
                            EINVAL
                        },
                        |()| 0,
                    ),
                    (INIT_PID, 2) if !performance::running() && units <= 8 => {
                        if memory.available_pages() > 512 {
                            EINVAL
                        } else {
                            while memory.available_pages() as u64 > units {
                                self.perf_frames.push(
                                    memory.smp_allocate_page().expect("available test frame"),
                                );
                            }
                            0
                        }
                    }
                    _ => EINVAL,
                };
                current.reply(result);
            }
            Slice::Blocked { .. } => {
                current.state = State::WaitingKey(self.next_reader);
                self.next_reader += 1;
                writeln!(Serial, "process: block pid={} on=keyboard", current.pid).ok();
            }
            Slice::Spawn(path, inherited) => {
                let parent = current.pid;
                let result = match self.spawn(memory, parent, path.as_str(), inherited) {
                    Ok(pid) => pid as i64,
                    Err(errno) => errno,
                };
                self.slots[index]
                    .as_mut()
                    .expect("parent process")
                    .reply(result);
            }
            Slice::Exec(path, args) => self.exec(memory, index, path.as_str(), &args),
            Slice::Fork => {
                let result = self.fork(memory, index).unwrap_or_else(|error| error);
                self.slots[index]
                    .as_mut()
                    .expect("fork parent")
                    .reply(result);
            }
            Slice::Thread { entry, stack, tls } => {
                let result = self
                    .spawn_thread(memory, index, entry, stack, tls)
                    .unwrap_or_else(|error| error);
                self.slots[index]
                    .as_mut()
                    .expect("thread creator")
                    .reply(result);
            }
            Slice::SetTls(base) => {
                let result = task.set_tls(memory, base);
                current.reply(result);
            }
            Slice::SwapOut(address) => {
                let result = task.swap_out(memory, &mut self.disk, address);
                current.reply(result);
            }
            Slice::EnablePressureSwap => {
                if current.pid == INIT_PID {
                    self.pressure_swap = true;
                    current.reply(0);
                } else {
                    current.reply(-1);
                }
            }
            Slice::SetReclaimPolicy(policy) => {
                let result = match (current.pid, policy) {
                    (INIT_PID, 0) => Ok(ReclaimPolicy::Fixed),
                    (INIT_PID, 1) => Ok(ReclaimPolicy::Fifo),
                    (INIT_PID, 2) => Ok(ReclaimPolicy::Clock),
                    (INIT_PID, _) => Err(EINVAL),
                    _ => Err(-1),
                };
                match result {
                    Ok(policy) => {
                        self.reclaim_policy = policy;
                        current.reply(0);
                    }
                    Err(error) => current.reply(error),
                }
            }
            Slice::ReclaimFile(address) => self.reclaim_file(memory, index, address),
            Slice::Wait(pid) => self.wait(index, pid),
            Slice::File(call, _) => self.handle_file(memory, index, call),
            Slice::Pipe(call) => self.pipe_call(memory, index, call),
            Slice::FileMap {
                mapping,
                fd,
                offset,
            } => {
                let result = self
                    .files
                    .mapping_source(task.files(), fd)
                    .map(|data| {
                        task.vmem_call(
                            memory,
                            current.pid,
                            vmem::Call::MapFile(vmem::FileMapping {
                                mapping,
                                data,
                                offset,
                            }),
                        )
                    })
                    .unwrap_or(crate::files::EBADF);
                current.reply(result);
            }
            Slice::Vmem(call) => {
                self.sync_vmem_call(memory, index, call);
            }
            Slice::FutexWait {
                address,
                expected,
                timeout,
            } => {
                self.futex_wait(memory, index, address, expected, timeout);
            }
            Slice::FutexWake { address, limit } => self.futex_wake(index, address, limit),
            Slice::Sync(call) => self.sync_call(memory, index, call),
            Slice::Poll(request) => self.poll_call(memory, index, request),
            Slice::Dup2 { old, new } => self.duplicate_descriptor(index, old, new),
            Slice::ReadDiskAsync(read, mode) => {
                let ticket = Self::take_disk_ticket(&mut self.next_disk);
                if !disk_queued {
                    if let Err(error) = self.disk.begin_read(ticket, read.lba, read.sectors, mode) {
                        current.reply(error);
                        return None;
                    }
                } else {
                    writeln!(
                        Serial,
                        "ata-async: queued ticket={ticket} pid={}",
                        current.pid
                    )
                    .ok();
                }
                current.state = State::WaitingDisk { ticket, read, mode };
                writeln!(
                    Serial,
                    "ata-async: blocked ticket={ticket} pid={}",
                    current.pid
                )
                .ok();
            }
            #[cfg(smp_scheduler_lab)]
            Slice::ObserveDiskGate if self.observe_disk_gate => {
                current.reply(i64::from(self.disk.gated_read_ready()));
            }
            #[cfg(smp_scheduler_lab)]
            Slice::ObserveDiskGate => {
                self.disk.release_gate();
                current.reply(0);
            }
            Slice::ReleaseDiskGate => {
                self.disk.release_gate();
                current.reply(0);
            }
            Slice::Stopped(_) => unreachable!("stopped event handled before dispatch"),
        }
        None
    }

    fn handle_stopped(
        &mut self,
        memory: &mut Memory,
        index: usize,
        outcome: Outcome,
    ) -> Option<Outcome> {
        if let Outcome::Fault {
            vector: 14,
            error,
            cr2: Some(address),
            ..
        } = &outcome
        {
            let address = *address;
            let error = *error;
            if self.resolve_fault(memory, index, address, error) {
                return None;
            }
        }
        self.finish_process(memory, index, outcome)
    }

    fn finish_process(
        &mut self,
        memory: &mut Memory,
        index: usize,
        outcome: Outcome,
    ) -> Option<Outcome> {
        let pid = self.slots[index].as_ref().expect("stopped process").pid;
        if pid == INIT_PID {
            Self::log_outcome(INIT_PID, &outcome);
            Some(outcome)
        } else {
            self.finish_child(memory, index, outcome);
            None
        }
    }

    #[cfg(smp_scheduler_lab)]
    fn run_batch(
        &mut self,
        memory: &mut Memory,
        first: usize,
        scheduler: &mut Scheduler,
    ) -> Result<Option<Outcome>, &'static str> {
        let dual = scheduler.cpu_count() == 2;
        let second = if dual {
            self.pick_ready(Some(first))
        } else {
            None
        };
        self.batch_sequence += 1;
        let seq = self.batch_sequence;
        let (local, remote) = if dual && seq.is_multiple_of(2) {
            (second, Some(first))
        } else {
            (Some(first), second)
        };
        let local_context = local.map(|index| self.measured_context(index, seq, false));
        if let Some(index) = remote {
            scheduler.dispatch_ap(self.measured_context(index, seq, false), QUANTUM)?;
            self.log_batch_dispatch(1, index, seq);
        }
        let local_result = local.zip(local_context).map(|(index, context)| {
            self.log_batch_dispatch(0, index, seq);
            scheduler.run_local(context, QUANTUM)
        });
        let remote_result = remote.map(|_| {
            // A failed stop acknowledgement leaves a CPU owning task pages.
            // Halt with the process table and its roots still alive.
            scheduler.collect_ap().unwrap_or_else(|error| {
                writeln!(Serial, "smp: process stop failed {error}").ok();
                crate::halt();
            })
        });
        let local_result = local_result.map(|result| {
            result.unwrap_or_else(|error| {
                writeln!(Serial, "smp: process stop failed {error}").ok();
                crate::halt();
            })
        });
        if let Some((index, result)) = local.zip(local_result.as_ref()) {
            self.record_batch_stop(0, index, seq, result);
        }
        if let Some((index, result)) = remote.zip(remote_result.as_ref()) {
            self.record_batch_stop(1, index, seq, result);
        }

        // Apply stops in ready-queue order after both CPUs leave user CR3.
        // A syscall can now read or write user memory, revoke PTEs or free a root.
        let (first_result, second_result) = if local == Some(first) {
            (local_result, remote_result)
        } else {
            (remote_result, local_result)
        };
        let first_result = first_result.expect("first CPU result");
        // Both slices ran under the current policy and measurement window.
        self.charge_slice(first, u64::from(first_result.ticks()));
        if let Some((index, result)) = second.zip(second_result.as_ref()) {
            self.charge_slice(index, u64::from(result.ticks()));
        }
        if let Some(outcome) = self.complete_batch_slice(memory, first, first_result) {
            return Ok(Some(outcome));
        }
        Ok(second
            .zip(second_result)
            .and_then(|(index, result)| self.complete_batch_slice(memory, index, result)))
    }

    #[cfg(smp_scheduler_lab)]
    fn measured_context(
        &mut self,
        index: usize,
        sequence: u64,
        concurrent: bool,
    ) -> crate::user::RemoteContext {
        let process = self.slots[index].as_mut().expect("ready process");
        let task = process.task.as_ref().expect("ready task");
        let context = if concurrent {
            task.concurrent_context()
        } else {
            task.remote_context()
        };
        #[cfg(smp_performance_lab)]
        let context = context.measured(
            process.pid,
            sequence,
            core::mem::take(&mut process.perf_ready),
        );
        #[cfg(not(smp_performance_lab))]
        let _ = sequence;
        context
    }

    #[cfg(smp_scheduler_lab)]
    fn log_batch_dispatch(&self, cpu: u8, index: usize, seq: u64) {
        let process = self.slots[index].as_ref().expect("dispatched process");
        let root = self.ready_task(index).root();
        let pid = process.pid;
        writeln!(
            Serial,
            "smp: process dispatch cpu={cpu} pid={pid} root={root:#x} seq={seq}"
        )
        .ok();
    }

    #[cfg(smp_scheduler_lab)]
    fn record_batch_stop(&mut self, cpu: u8, index: usize, seq: u64, result: &RemoteSlice) {
        let process = self.slots[index].as_mut().expect("stopped process");
        process.state = State::BatchStopped;
        let pid = process.pid;
        let root = process.task.as_ref().expect("stopped task").root();
        writeln!(
            Serial,
            "smp: process stop cpu={cpu} pid={pid} root={root:#x} seq={seq} ticks={} preempted={} vector={:#x}",
            result.ticks(),
            result.is_preempted(),
            result.entry_vector()
        )
        .ok();
    }

    #[cfg(smp_scheduler_lab)]
    fn record_concurrent_stop(&mut self, index: usize, ticks: u8) {
        self.slots[index].as_mut().expect("stopped process").state = State::BatchStopped;
        self.charge_slice(index, u64::from(ticks));
    }

    #[cfg(smp_scheduler_lab)]
    fn complete_batch_slice(
        &mut self,
        memory: &mut Memory,
        index: usize,
        result: RemoteSlice,
    ) -> Option<Outcome> {
        let older_reader = self.oldest_reader().is_some();
        let process = self.slots[index].as_mut().expect("stopped process");
        assert!(process.state == State::BatchStopped);
        process.state = State::Ready;
        let task = self.ready_task_mut(index);
        let event = task.complete_remote(memory, result, older_reader);
        if let Some(Slice::Stopped(Outcome::Fault {
            vector: 14,
            error,
            cr2: Some(address),
            ..
        })) = &event
        {
            // A sibling sharing this root can resolve the same missing or COW
            // page first. Let hardware recheck permissions at the saved RIP.
            let root = self.ready_task(index).user_root();
            const PTE_WRITABLE: u64 = 1 << 1;
            let flags = memory.pte_flags(root, *address);
            let changed = match error {
                4 | 6 => flags.is_some(),
                7 => flags.is_none_or(|flags| flags & PTE_WRITABLE != 0),
                _ => false,
            };
            if changed {
                return None;
            }
        }
        event.and_then(|event| self.handle_slice(memory, index, event))
    }

    fn resolve_fault(
        &mut self,
        memory: &mut Memory,
        index: usize,
        address: u64,
        error: u64,
    ) -> bool {
        let mut retried_read = false;
        loop {
            let process = self.slots[index].as_ref().expect("faulting process");
            let task = process.task.as_ref().expect("faulting task");
            let pid = process.pid;
            let swapped = if self.swap_in_mode == swap::Mode::Sync {
                task.swap_in(memory, &mut self.disk, address, error)
            } else {
                if let Some(key) = task.swap_key(memory, address, error) {
                    self.wait_swap_in(index, key);
                    return true;
                }
                None
            };
            match swapped {
                Some(Ok(()) | Err(-16)) => return true,
                Some(Err(EIO)) if !retried_read => {
                    retried_read = true;
                    continue;
                }
                Some(Err(ENOMEM)) => {}
                Some(Err(_)) => return false,
                None => match task.resolve_page_fault(memory, pid, address, error) {
                    Ok(true) => return true,
                    Ok(false) => {
                        if let Some((backing, page, deferred)) = task.disk_page(address, error) {
                            self.wait_file_page(memory, index, backing, page, deferred);
                            return true;
                        }
                        return false;
                    }
                    Err(OUT_OF_FRAMES) => {}
                    Err(_) => return false,
                },
            }
            if !self.pressure_reclaim(memory, index, address) {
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

    fn reclaim_file(&mut self, memory: &mut Memory, index: usize, address: u64) {
        let page = self.slots[index]
            .as_ref()
            .and_then(|p| p.task.as_ref())
            .and_then(|task| task.file_page(address));
        if let Some((id, offset)) = page {
            let reclaimed = memory.reclaim_file_page(id, offset, self.user_roots());
            self.slots[index]
                .as_mut()
                .unwrap()
                .reply(i64::from(reclaimed));
        } else {
            self.slots[index].as_mut().unwrap().reply(EINVAL);
        }
    }

    fn user_roots(&self) -> impl Iterator<Item = &UserRoot> + Clone {
        let mut roots: [Option<&UserRoot>; CAPACITY] = [None; CAPACITY];
        let tasks = self
            .slots
            .iter()
            .flatten()
            .filter_map(|proc| proc.task.as_ref());
        let mut count = 0;
        for root in tasks.map(Task::user_root) {
            // An active address space may retain a translation to a clean
            // cache frame. Excluding its aliases also excludes that frame by
            // the file cache's alias/reference count check.
            if self.has_address_space_owner(root.physical_address()) {
                continue;
            }
            if roots[..count]
                .iter()
                .flatten()
                .all(|seen| seen.physical_address() != root.physical_address())
            {
                roots[count] = Some(root);
                count += 1;
            }
        }
        roots.into_iter().flatten()
    }

    fn reclaim_one_anonymous_page(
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

    fn pressure_reclaim(&mut self, memory: &mut Memory, index: usize, address: u64) -> bool {
        let task = self.slots[index]
            .as_ref()
            .and_then(|p| p.task.as_ref())
            .expect("faulting task");
        let protected_frame = memory.user_frame(task.user_root(), address);
        if memory.reclaim_one_file_page(self.user_roots(), self.reclaim_policy, protected_frame) {
            return true;
        }
        if !self.pressure_swap || self.disk.busy() {
            return false;
        }
        self.reclaim_one_anonymous_page(memory, index, task.root(), address & !(PAGE_SIZE - 1))
    }

    fn wait_file_page(
        &mut self,
        memory: &mut Memory,
        index: usize,
        backing: BackingId,
        address: u64,
        deferred: bool,
    ) {
        if memory.disk_page_cached(backing) {
            let result = self.map_faulted_disk_page(memory, index, backing, address, None, None);
            let proc = self.slots[index].as_mut().unwrap();
            if result.is_ok() {
                proc.file_page_retries = 0;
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
                State::WaitingFilePage {
                    ticket,
                    backing: id,
                    ..
                } if id == backing => Some(ticket),
                _ => None,
            });
        let ticket = existing.unwrap_or_else(|| Self::take_disk_ticket(&mut self.next_disk));
        let proc = self.slots[index].as_mut().unwrap();
        proc.state = State::WaitingFilePage {
            ticket,
            backing,
            address,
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
    }

    fn map_faulted_disk_page(
        &self,
        memory: &mut Memory,
        index: usize,
        backing: BackingId,
        address: u64,
        count: Option<usize>,
        ticket: Option<u64>,
    ) -> Result<u64, &'static str> {
        let proc = self.slots[index].as_ref().expect("disk page process");
        let root = proc.task.as_ref().expect("disk page task").user_root();
        loop {
            let bytes = count.map(|count| self.disk.read_result(count));
            let result = memory.map_disk_page(root, address, backing, bytes);
            if result != Err(OUT_OF_FRAMES)
                || !memory.reclaim_one_file_page(self.user_roots(), self.reclaim_policy, None)
            {
                return result;
            }
            if let Some(ticket) = ticket {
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

    fn finish_file_page(&mut self, memory: &mut Memory, ticket: u64, result: Result<usize, i64>) {
        for index in 0..CAPACITY {
            let Some(proc) = &self.slots[index] else {
                continue;
            };
            let State::WaitingFilePage {
                ticket: pending,
                backing,
                address,
                ..
            } = proc.state
            else {
                continue;
            };
            if pending != ticket {
                continue;
            }
            let task = proc.task.as_ref().expect("faulting task");
            if task
                .disk_page(address, 4)
                .is_none_or(|(id, page, _)| id != backing || page != address)
            {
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
                        Some(count),
                        Some(ticket),
                    )
                    .map_err(|_| ENOMEM)?;
                writeln!(
                    Serial,
                    "disk-file: map ticket={ticket} pid={} address={address:#x} frame={frame:#x}",
                    proc.pid
                )
                .ok();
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
    }

    fn service_disk(&mut self, memory: &mut Memory) {
        #[cfg(smp_scheduler_lab)]
        if let Some((ticket, result)) = self.disk_completion.take() {
            if !self.publish_disk_read(memory, ticket, result) {
                return;
            }
        }
        if let Some((ticket, result)) = self.disk.poll_read() {
            if !self.publish_disk_read(memory, ticket, result) {
                return;
            }
        }

        while !self.disk.busy() {
            let Some((ticket, proc)) =
                self.slots
                    .iter()
                    .flatten()
                    .filter_map(|proc| match proc.state {
                        State::WaitingDisk { ticket, .. }
                        | State::WaitingFilePage { ticket, .. } => Some((ticket, proc.state)),
                        State::WaitingSwapIn(wait) => Some((wait.ticket, proc.state)),
                        _ => None,
                    })
                    .min_by_key(|(ticket, _)| *ticket)
            else {
                break;
            };
            let (lba, sectors, mode) = match proc {
                State::WaitingDisk { read, mode, .. } => (read.lba, read.sectors, mode),
                State::WaitingFilePage { deferred, .. } => (
                    vmem::DISK_FILE_LBA,
                    8,
                    if deferred {
                        ReadMode::Deferred
                    } else {
                        ReadMode::Pio
                    },
                ),
                State::WaitingSwapIn(wait) => {
                    if self.swap_in_waiter(memory, wait).is_none() {
                        self.finish_swap_in(memory, wait, Err(EIO));
                        continue;
                    }
                    (
                        wait.key.lba(),
                        swap::SECTORS,
                        self.swap_in_mode.read_mode(wait.retried),
                    )
                }
                _ => unreachable!(),
            };
            match self.disk.begin_read(ticket, lba, sectors, mode) {
                Ok(()) => break,
                Err(error) if !self.publish_disk_read(memory, ticket, Err(error)) => break,
                Err(_) => {}
            }
        }
    }

    fn publish_disk_read(
        &mut self,
        memory: &mut Memory,
        ticket: u64,
        result: Result<usize, i64>,
    ) -> bool {
        #[cfg(smp_scheduler_lab)]
        if self
            .active_roots()
            .into_iter()
            .flatten()
            .any(|root| self.disk_wait_uses_root(ticket, root))
        {
            // The disk buffer stays reserved until all matching roots stop.
            // Dispatch skips those roots while this completion is pending.
            self.disk_completion = Some((ticket, result));
            return false;
        }
        self.finish_disk_read(memory, ticket, result);
        true
    }

    #[cfg(smp_scheduler_lab)]
    fn disk_wait_uses_root(&self, ticket: u64, root: u64) -> bool {
        self.slots.iter().flatten().any(|process| {
            process.state.disk_ticket() == Some(ticket)
                && process
                    .task
                    .as_ref()
                    .is_some_and(|task| task.root() == root)
        })
    }

    fn finish_disk_read(&mut self, memory: &mut Memory, ticket: u64, result: Result<usize, i64>) {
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
            self.finish_page_read(memory, ticket, result);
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

    fn finish_page_read(&mut self, memory: &mut Memory, ticket: u64, result: Result<usize, i64>) {
        let swap = self
            .slots
            .iter()
            .flatten()
            .find_map(|process| match process.state {
                State::WaitingSwapIn(wait) if wait.ticket == ticket => Some(wait),
                _ => None,
            });
        if let Some(wait) = swap {
            self.finish_swap_in(memory, wait, result);
        } else {
            self.finish_file_page(memory, ticket, result);
        }
    }

    fn run_task(
        &mut self,
        memory: &mut Memory,
        index: usize,
        older_reader: bool,
    ) -> Result<Slice, &'static str> {
        let start_ticks = self.ready_task(index).cpu_ticks;
        let mut ticks_left = QUANTUM;
        loop {
            let event =
                self.ready_task_mut(index)
                    .process_slice(memory, ticks_left, older_reader)?;
            let Slice::File(call, remaining) = event else {
                let elapsed = self.ready_task(index).cpu_ticks - start_ticks;
                self.charge_slice(index, elapsed);
                return Ok(event);
            };
            // Complete file syscalls within the same quantum on one CPU.
            self.handle_file(memory, index, call);
            ticks_left = remaining;
        }
    }

    fn ready_task(&self, index: usize) -> &Task {
        self.slots[index]
            .as_ref()
            .expect("ready process")
            .task
            .as_ref()
            .expect("ready task")
    }

    fn ready_task_mut(&mut self, index: usize) -> &mut Task {
        self.slots[index]
            .as_mut()
            .expect("ready process")
            .task
            .as_mut()
            .expect("ready task")
    }

    fn charge_slice(&mut self, index: usize, elapsed: u64) {
        let process = self.slots[index].as_mut().expect("ready process");
        process.scheduling.charge(elapsed);
        self.synchronization.measure(index, process.pid, elapsed);
    }

    fn handle_file(&mut self, memory: &mut Memory, index: usize, call: FileCall) {
        let process = self.slots[index].as_mut().expect("ready process");
        let task = process.task.as_mut().expect("ready task");
        let result = match call {
            FileCall::Open(path) => self
                .files
                .open(task.files_mut(), self.archive, path.as_str()),
            FileCall::Read(request) => {
                self.files
                    .read(memory, task.user_root(), process.pid, task.files(), request)
            }
            FileCall::Close(fd) => self.files.close(task.files_mut(), fd),
            FileCall::ReadDisk(request) => {
                self.disk
                    .read(memory, task.user_root(), process.pid, request)
            }
            FileCall::ReadCachedDisk(request) => {
                self.disk
                    .read_cached(memory, task.user_root(), process.pid, request)
            }
            FileCall::WriteDisk(request)
                if request.sectors == 1 && memory.swap_lba_occupied(request.lba) =>
            {
                EBUSY
            }
            FileCall::WriteDisk(request) => self.disk.write(memory, task.user_root(), request),
            FileCall::FlushDisk => self.disk.flush(),
            FileCall::CommitDisk(address) => {
                journal::commit(&mut self.disk, memory, task.user_root(), address)
            }
            FileCall::RecoverDisk => journal::recover(&mut self.disk),
        };
        process.reply(result);
    }

    fn next_ready(&mut self) -> Option<usize> {
        self.pick_ready(None)
    }

    fn pick_ready(&mut self, exclude: Option<usize>) -> Option<usize> {
        let index = (0..CAPACITY)
            .map(|offset| (self.cursor + offset) % CAPACITY)
            .filter(|&index| Some(index) != exclude)
            .filter(|&index| {
                self.slots[index]
                    .as_ref()
                    .is_some_and(|p| p.state == State::Ready)
            })
            .min_by_key(|&index| self.schedule_key(index))?;
        self.advance_virtual_clock(index);
        self.cursor = (index + 1) % CAPACITY;
        Some(index)
    }

    fn oldest_reader(&self) -> Option<usize> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(index, process)| match process.as_ref()?.state {
                State::WaitingKey(ticket) => Some((ticket, index)),
                _ => None,
            })
            .min()
            .map(|(_, index)| index)
    }

    fn wake_readers(&mut self) {
        while let Some(index) = self.oldest_reader() {
            let Some(code) = interrupts::key() else {
                break;
            };
            let reader = self.slots[index].as_mut().expect("waiting reader");
            reader.reply(i64::from(code));
            writeln!(Serial, "process: wake pid={} key={code:#x}", reader.pid).ok();
        }
    }

    fn futex_wait(
        &mut self,
        memory: &Memory,
        index: usize,
        address: u64,
        expected: u32,
        timeout: Option<u64>,
    ) {
        let process = self.slots[index].as_mut().expect("futex caller");
        let task = process.task.as_ref().expect("live task");
        let Some(FutexKey { object, offset }) = task.futex_key(address) else {
            process.reply(EINVAL);
            return;
        };
        let Ok(actual) = read_futex_word(memory, task.user_root(), address) else {
            process.reply(EFAULT);
            return;
        };
        let pid = process.pid;
        if actual != expected {
            process.reply(EAGAIN);
            writeln!(Serial, "futex: mismatch pid={pid} object={object} offset={offset:#x} expected={expected} actual={actual}").ok();
            return;
        }
        let now = interrupts::ticks();
        let deadline = match timeout {
            Some(duration) => match now.checked_add(duration) {
                Some(deadline) => Some(deadline),
                None => {
                    process.reply(EINVAL);
                    return;
                }
            },
            None => None,
        };
        if deadline == Some(now) {
            process.reply(ETIMEDOUT);
            writeln!(
                Serial,
                "futex: timeout pid={pid} object={object} offset={offset:#x} deadline={now} tick={now}"
            )
            .ok();
            return;
        }
        // The process lock keeps a remote wake from crossing this read/wait
        // transition. The user word can still change on a different CPU.
        process.state = State::WaitingFutex {
            key: FutexKey { object, offset },
            ticket: self.next_futex,
            deadline,
        };
        self.next_futex += 1;
        match deadline {
            Some(deadline) => writeln!(
                Serial,
                "futex: block pid={pid} object={object} offset={offset:#x} value={expected} deadline={deadline}"
            ),
            None => writeln!(
                Serial,
                "futex: block pid={pid} object={object} offset={offset:#x} value={expected}"
            ),
        }
        .ok();
    }

    fn has_futex_deadlines(&self) -> bool {
        self.slots.iter().flatten().any(|process| {
            matches!(
                process.state,
                State::WaitingFutex {
                    deadline: Some(_),
                    ..
                }
            )
        })
    }

    fn wake_futex_timeouts(&mut self, now: u64) {
        loop {
            let due = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| {
                    let process = slot.as_ref()?;
                    let State::WaitingFutex {
                        deadline: Some(deadline),
                        ticket,
                        ..
                    } = process.state
                    else {
                        return None;
                    };
                    (deadline <= now).then_some((deadline, ticket, index))
                })
                .min();
            let Some((deadline, _, index)) = due else {
                return;
            };
            let process = self.slots[index].as_mut().expect("timed futex waiter");
            let pid = process.pid;
            let State::WaitingFutex { key, .. } = process.state else {
                unreachable!("timed futex waiter changed state");
            };
            process.reply(ETIMEDOUT);
            writeln!(
                Serial,
                "futex: timeout pid={pid} object={} offset={:#x} deadline={deadline} tick={now}",
                key.object, key.offset
            )
            .ok();
        }
    }

    fn futex_wake(&mut self, index: usize, address: u64, limit: u32) {
        // Sample the clock again because the caller just ran in ring 3. Due
        // waiters leave the queue before this wake selects its FIFO recipients.
        let now = interrupts::ticks();
        self.wake_futex_timeouts(now);
        let process = self.slots[index].as_mut().expect("futex caller");
        let task = process.task.as_ref().expect("live task");
        let Some(key @ FutexKey { object, offset }) = task.futex_key(address) else {
            process.reply(EINVAL);
            return;
        };
        let pid = process.pid;
        let mut woken = 0;
        let mut timed = false;
        while woken < limit {
            let oldest = self
                .slots
                .iter_mut()
                .flatten()
                .filter_map(|process| match process.state {
                    State::WaitingFutex {
                        key: waiting_key,
                        ticket,
                        deadline,
                    } if waiting_key == key => Some((ticket, deadline, process)),
                    _ => None,
                })
                .min_by_key(|(ticket, _, _)| *ticket);
            let Some((_, deadline, waiter)) = oldest else {
                break;
            };
            timed |= deadline.is_some();
            waiter.reply(0);
            writeln!(
                Serial,
                "futex: ready pid={} object={object} offset={offset:#x}",
                waiter.pid
            )
            .ok();
            woken += 1;
        }
        self.slots[index]
            .as_mut()
            .expect("futex caller")
            .reply(i64::from(woken));
        write!(
            Serial,
            "futex: wake pid={pid} object={object} offset={offset:#x} limit={limit} woken={woken}"
        )
        .ok();
        if timed {
            write!(Serial, " tick={now}").ok();
        }
        writeln!(Serial).ok();
    }

    fn spawn(
        &mut self,
        memory: &mut Memory,
        parent: u64,
        path: &str,
        inherited: Option<(usize, End)>,
    ) -> Result<u64, i64> {
        let file = self.archive.find(path).map_err(lookup_errno)?;
        let index = self.slots.iter().position(Option::is_none).ok_or(EAGAIN)?;
        let pid = self.next_pid;
        if pid > i64::MAX as u64 {
            return Err(EAGAIN);
        }
        let mut task = Task::from_elf(memory, file.data).map_err(image_errno)?;
        if let Some((fd, end)) = inherited {
            task.files_mut().put_pipe(fd, end);
            self.pipes.duplicate(end);
        }
        self.slots[index] = Some(Process::new(pid, parent, task));
        self.next_pid += 1;
        writeln!(
            Serial,
            "process: spawn parent={parent} pid={pid} path={}",
            file.path
        )
        .ok();
        Ok(pid)
    }

    fn fork(&mut self, memory: &mut Memory, parent_index: usize) -> Result<i64, i64> {
        let index = self.slots.iter().position(Option::is_none).ok_or(EAGAIN)?;
        let pid = i64::try_from(self.next_pid).map_err(|_| EAGAIN)?;
        let parent = self.slots[parent_index].as_ref().expect("fork parent");
        if memory.has_swapped_pages(parent.task.as_ref().expect("fork task").user_root()) {
            return Err(-16);
        }
        let before = memory.available_pages();
        let (child, shared) = match parent.task.as_ref().expect("fork task").fork(memory) {
            Ok(forked) => forked,
            Err(_) => {
                writeln!(
                    Serial,
                    "process: fork-reject parent={} result={ENOMEM} pages-before={before} pages-after={}",
                    parent.pid, memory.available_pages()
                )
                .ok();
                return Err(ENOMEM);
            }
        };
        self.files.duplicate(child.files());
        for end in child.files().pipe_ends() {
            self.pipes.duplicate(end);
        }
        let parent_pid = parent.pid;
        self.slots[index] = Some(Process::new(pid as u64, parent_pid, child));
        self.next_pid += 1;
        writeln!(Serial, "process: fork parent={parent_pid} pid={pid} shared={shared} pages-before={before} pages-after={}", memory.available_pages()).ok();
        Ok(pid)
    }

    fn spawn_thread(
        &mut self,
        memory: &Memory,
        parent_index: usize,
        entry: u64,
        stack: u64,
        tls: u64,
    ) -> Result<i64, i64> {
        let index = self.slots.iter().position(Option::is_none).ok_or(EAGAIN)?;
        let pid = i64::try_from(self.next_pid).map_err(|_| EAGAIN)?;
        let parent = self.slots[parent_index].as_ref().expect("thread creator");
        let child = parent
            .task
            .as_ref()
            .expect("live task")
            .thread(memory, entry, stack, tls)?;
        let parent_pid = parent.pid;
        let root = child.root();
        self.files.duplicate(child.files());
        for end in child.files().pipe_ends() {
            self.pipes.duplicate(end);
        }
        self.slots[index] = Some(Process::new(pid as u64, parent_pid, child));
        self.next_pid += 1;
        writeln!(Serial, "thread: create parent={parent_pid} pid={pid} root={root:#x} stack={stack:#x} tls={tls:#x}").ok();
        Ok(pid)
    }

    fn exec(&mut self, memory: &mut Memory, index: usize, path: &str, args: &ExecArgs) {
        let process = self.slots[index].as_mut().expect("exec process");
        let pid = process.pid;
        let task = process.task.as_mut().expect("exec task");
        let old_root = task.root();
        let before = memory.available_pages();
        let result = self
            .archive
            .find(path)
            .map_err(lookup_errno)
            .and_then(|file| {
                task.replace_elf(memory, pid, file.data, args)
                    .map_err(image_errno)
            });
        let after = memory.available_pages();
        let path = path.escape_default();
        match result {
            Ok(()) => {
                writeln!(
                    Serial,
                    "process: exec pid={pid} path={path} argc={} old-root={old_root:#x} new-root={:#x} pages-before={before} pages-after={after}",
                    args.count(),
                    task.root(),
                )
                .ok();
                self.release_mutexes(pid);
            }
            Err(result) => {
                writeln!(
                    Serial,
                    "process: exec-reject pid={pid} path={path} result={result} pages-before={before} pages-after={after}"
                )
                .ok();
                process.reply(result);
            }
        }
    }

    fn pipe_call(&mut self, memory: &mut Memory, index: usize, call: Call) {
        let process = self.slots[index].as_mut().expect("running process");
        let task = process.task.as_mut().expect("running task");
        match call {
            Call::Create(address) => {
                let result = Self::create_pipe(&mut self.pipes, memory, task, process.pid, address);
                process.reply(result);
            }
            Call::Close(fd) => {
                self.pipes.close(task.files_mut().take_pipe(fd));
                process.reply(0);
            }
            Call::Transfer(request) => {
                if let Some(result) =
                    self.pipes
                        .transfer(memory, task.user_root(), process.pid, request)
                {
                    process.reply(result);
                } else {
                    process.state = State::WaitingPipe(request);
                    let op = request.end.operation.name();
                    writeln!(Serial, "pipe: block pid={} op={op}", process.pid).ok();
                }
            }
        }
    }

    fn poll_call(&mut self, memory: &mut Memory, index: usize, request: PollRequest) {
        let process = self.slots[index].as_mut().expect("poll caller");
        let task = process.task.as_ref().expect("poll task");
        if request.count != 0
            && memory
                .check_task_write(task.user_root(), request.address, request.count * 8)
                .is_err()
        {
            process.reply(EFAULT);
            return;
        }
        let now = interrupts::ticks();
        if let Some(result) = Self::poll_ready(&self.pipes, memory, process, request, now) {
            process.reply(result);
            return;
        }
        let pid = process.pid;
        process.state = State::WaitingPoll(request);
        match request.deadline {
            Some(deadline) => writeln!(
                Serial,
                "poll: block pid={pid} nfds={} deadline={deadline}",
                request.count
            ),
            None => writeln!(Serial, "poll: block pid={pid} nfds={}", request.count),
        }
        .ok();
    }

    fn poll_ready(
        pipes: &Pipes,
        memory: &mut Memory,
        process: &Process,
        request: PollRequest,
        now: u64,
    ) -> Option<i64> {
        let task = process.task.as_ref().expect("poll task");
        let mut ready = 0;
        let mut results = [0; MAX_POLL_FDS];
        for (fd, result) in request.fds[..request.count].iter().zip(&mut results) {
            let events = if fd.fd < 0 {
                0
            } else {
                match task.files().descriptor(fd.fd as u64) {
                    Some(Descriptor::Pipe(end)) => pipes.readiness(end),
                    Some(Descriptor::File(_)) => POLLIN,
                    None => POLLNVAL,
                }
            };
            *result = events & (fd.events | POLLERR | POLLHUP | POLLNVAL);
            ready += i64::from(*result != 0);
        }
        if ready == 0 && request.deadline.is_none_or(|deadline| deadline > now) {
            return None;
        }
        if request.count == 0 {
            return Some(0);
        }
        // Preserve the input fields even when another process shares the array.
        let mut bytes = [0; MAX_POLL_FDS * 8];
        let output = &mut bytes[..request.count * 8];
        if memory
            .copy_from_task(task.user_root(), request.address, output)
            .is_err()
        {
            return Some(EFAULT);
        }
        for (record, result) in output.as_chunks_mut::<8>().0.iter_mut().zip(results) {
            record[6..].copy_from_slice(&result.to_le_bytes());
        }
        if memory
            .copy_to_task(task.user_root(), request.address, output, process.pid)
            .is_err()
        {
            return Some(EFAULT);
        }
        Some(ready)
    }

    fn wake_poll_waiters(&mut self, memory: &mut Memory, now: u64) {
        let active_roots = self.active_roots();
        for process in self.slots.iter_mut().flatten() {
            let State::WaitingPoll(request) = process.state else {
                continue;
            };
            let root = process.task.as_ref().expect("poll waiter").root();
            if active_roots.contains(&Some(root)) {
                continue;
            }
            if let Some(result) = Self::poll_ready(&self.pipes, memory, process, request, now) {
                let pid = process.pid;
                process.reply(result);
                writeln!(Serial, "poll: wake pid={pid} result={result} tick={now}").ok();
            }
        }
    }

    fn has_timed_poll(&self) -> bool {
        self.slots.iter().flatten().any(|process| {
            matches!(
                process.state,
                State::WaitingPoll(PollRequest {
                    deadline: Some(_),
                    ..
                })
            )
        })
    }

    fn duplicate_descriptor(&mut self, index: usize, old: u64, new: u64) {
        let process = self.slots[index].as_mut().expect("dup2 caller");
        let task = process.task.as_mut().expect("dup2 task");
        let Some(descriptor) = task.files().descriptor(old) else {
            process.reply(EBADF);
            return;
        };
        if new >= MAX_OPEN as u64 {
            process.reply(EBADF);
            return;
        }
        if old == new {
            process.reply(new as i64);
            return;
        }
        match descriptor {
            Descriptor::File(id) => self.files.retain(id),
            Descriptor::Pipe(end) => self.pipes.duplicate(end),
        }
        let replaced = task.files_mut().replace(new as usize, descriptor);
        if let Some(replaced) = replaced {
            match replaced {
                Descriptor::File(id) => self.files.release(id),
                Descriptor::Pipe(end) => self.pipes.close(end),
            }
        }
        let pid = process.pid;
        process.reply(new as i64);
        writeln!(Serial, "fd: dup2 pid={pid} old={old} new={new}").ok();
    }

    fn create_pipe(
        pipes: &mut Pipes,
        memory: &mut Memory,
        task: &mut Task,
        pid: u64,
        address: u64,
    ) -> i64 {
        let Some([reader, writer]) = task.files_mut().free_pair() else {
            return EMFILE;
        };
        let Some(id) = pipes.free_slot() else {
            return ENFILE;
        };
        let mut output = [0; 8];
        output[..4].copy_from_slice(&(reader as u32).to_le_bytes());
        output[4..].copy_from_slice(&(writer as u32).to_le_bytes());
        if memory
            .copy_to_task(task.user_root(), address, &output, pid)
            .is_err()
        {
            return EFAULT;
        }
        let [read_end, write_end] = pipes.create(id);
        task.files_mut().put_pipe(reader, read_end);
        task.files_mut().put_pipe(writer, write_end);
        0
    }

    fn wake_pipe_waiters(&mut self, memory: &mut Memory) {
        // One transfer may make the opposite operation possible. Retest waiters
        // until a full pass leaves them unchanged. Each completion removes a waiter.
        let active_roots = self.active_roots();
        loop {
            let mut completed = false;
            for process in self.slots.iter_mut().flatten() {
                let State::WaitingPipe(request) = process.state else {
                    continue;
                };
                let task = process.task.as_ref().expect("waiting task");
                if active_roots.contains(&Some(task.root())) {
                    continue;
                }
                if let Some(result) =
                    self.pipes
                        .transfer(memory, task.user_root(), process.pid, request)
                {
                    let op = request.end.operation.name();
                    process.reply(result);
                    writeln!(
                        Serial,
                        "pipe: wake pid={} op={op} result={result}",
                        process.pid
                    )
                    .ok();
                    completed = true;
                }
            }
            if !completed {
                break;
            }
        }
    }

    fn wait(&mut self, parent_index: usize, child: u64) {
        let parent = self.slots[parent_index]
            .as_ref()
            .expect("waiting parent")
            .pid;
        let child_index = self.slots.iter().position(|slot| {
            slot.as_ref()
                .is_some_and(|process| process.pid == child && process.parent == parent)
        });
        let Some(child_index) = child_index else {
            self.slots[parent_index]
                .as_mut()
                .expect("waiting parent")
                .reply(ECHILD);
            return;
        };
        if let State::Exited(status) = self.slots[child_index]
            .as_ref()
            .expect("child process")
            .state
        {
            writeln!(Serial, "process: wait parent={parent} pid={child} ready").ok();
            self.reap(parent_index, child_index, status);
        } else {
            self.slots[parent_index]
                .as_mut()
                .expect("waiting parent")
                .state = State::WaitingChild(child);
            writeln!(Serial, "process: wait parent={parent} pid={child} blocked").ok();
        }
    }

    fn finish_child(&mut self, memory: &mut Memory, index: usize, outcome: Outcome) {
        let pid = self.slots[index].as_ref().expect("exiting process").pid;
        self.release_mutexes(pid);
        let child = self.slots[index].as_mut().expect("exiting process");
        let parent = child.parent;
        Self::log_outcome(pid, &outcome);
        let status = match outcome {
            Outcome::Exit { status, .. } => i64::try_from(status).unwrap_or(EOVERFLOW),
            Outcome::Fault { .. } => EIO,
        };
        let task = child.task.take().expect("exiting task");
        release_task(&mut self.pipes, &mut self.files, memory, task, pid);
        child.state = State::Exited(status);

        for process in self.slots.iter_mut().flatten() {
            if process.parent == pid {
                process.parent = INIT_PID;
                writeln!(
                    Serial,
                    "process: adopt pid={} previous-parent={pid} parent={INIT_PID}",
                    process.pid
                )
                .ok();
            }
        }

        if let Some(parent_index) = self.slots.iter().position(|slot| {
            slot.as_ref()
                .is_some_and(|p| p.pid == parent && p.state == State::WaitingChild(pid))
        }) {
            self.reap(parent_index, index, status);
        }
    }

    fn reap(&mut self, parent_index: usize, child_index: usize, status: i64) {
        let child = self.slots[child_index].take().expect("exited child");
        let parent = self.slots[parent_index].as_mut().expect("waiting parent");
        writeln!(
            Serial,
            "process: reap parent={} pid={} result={status}",
            parent.pid, child.pid
        )
        .ok();
        parent.reply(status);
    }

    fn log_outcome(pid: u64, outcome: &Outcome) {
        match outcome {
            Outcome::Exit { status, .. } => {
                writeln!(Serial, "process: exit pid={pid} status={status}")
            }
            Outcome::Fault { vector, .. } => {
                writeln!(Serial, "process: fault pid={pid} vector={vector}")
            }
        }
        .ok();
    }
}

fn read_futex_word(memory: &Memory, root: &UserRoot, address: u64) -> Result<u32, ()> {
    #[cfg(smp_scheduler_lab)]
    {
        memory.read_futex_word(root, address)
    }
    #[cfg(not(smp_scheduler_lab))]
    {
        let mut word = [0; 4];
        memory.copy_from_task(root, address, &mut word)?;
        Ok(u32::from_le_bytes(word))
    }
}
