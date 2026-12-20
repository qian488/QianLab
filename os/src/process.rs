use core::fmt::Write;

use crate::ata::{Disk, Read, ReadMode};
use crate::files::OpenFiles;
use crate::initramfs::Archive;
use crate::memory::{BackingId, Memory, ReclaimPolicy, OUT_OF_FRAMES};
#[cfg(smp_scheduler_lab)]
use crate::memory::{CopiedDiskFilePage, CopiedSwapPage, PAGE_SIZE};
use crate::pipe::{Pipes, Request};
#[cfg(smp_performance_lab)]
use crate::smp::performance;
#[cfg(smp_scheduler_lab)]
use crate::smp::Scheduler;
#[cfg(smp_scheduler_lab)]
use crate::user::RemoteSlice;
use crate::user::{FileCall, Outcome, PollRequest, SignalCall, Slice, Task};
use crate::vmem::{self, FutexKey};
use crate::{interrupts, journal, Serial};

#[cfg(smp_scheduler_lab)]
mod concurrent;
mod fault;
mod ipc;
mod lifecycle;
mod swap;
mod sync;
#[cfg(smp_scheduler_lab)]
pub(crate) use concurrent::{
    concurrent_ap, notify_ipi, park_test_on_ipi, run_concurrent, stopped_cpus, ReadyPolicy,
};
use ipc::read_futex_word;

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
    #[cfg(smp_scheduler_lab)]
    PreparingFault {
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
        wait: FilePageWait,
        deferred: bool,
    },
    WaitingSwapIn(swap::Wait),
    #[cfg(smp_scheduler_lab)]
    WaitingPressure(u64),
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

impl State {
    fn is_wait_record(&self) -> bool {
        let waiting = matches!(
            self,
            Self::WaitingKey(_)
                | Self::WaitingDisk { .. }
                | Self::WaitingFilePage { .. }
                | Self::WaitingSwapIn(_)
                | Self::WaitingChild(_)
                | Self::WaitingPipe(_)
                | Self::WaitingPoll(_)
                | Self::WaitingFutex { .. }
                | Self::WaitingMutex { .. }
        );
        #[cfg(smp_scheduler_lab)]
        if matches!(self, Self::WaitingPressure(_)) {
            return true;
        }
        waiting
    }

    fn disk_ticket(&self) -> Option<u64> {
        match self {
            Self::WaitingDisk { ticket, .. } | Self::WaitingFilePage { ticket, .. } => {
                Some(*ticket)
            }
            Self::WaitingSwapIn(wait) => Some(wait.ticket),
            _ => None,
        }
    }

    fn waits_for_swap(&self, wait: &swap::Wait) -> bool {
        let Self::WaitingSwapIn(current) = self else {
            return false;
        };
        if current.ticket != wait.ticket {
            return false;
        }
        // Each ticket is unique. Joining and retrying copy the same request
        // into every waiter, so the ticket identifies the complete record.
        debug_assert!(current == wait, "swap ticket has conflicting waiter data");
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FilePageWait {
    page: vmem::DiskPage,
    root: u64,
    incarnation: u64,
    version: u64,
}

impl FilePageWait {
    fn cancellation(self, task: &Task) -> Option<&'static str> {
        let (incarnation, version) = swap::address_space_stamp(task.root());
        if task.root() != self.root || incarnation != self.incarnation {
            Some("root-incarnation")
        } else if task.disk_page(self.page.address, 4) != Some(self.page) {
            Some("mapping-changed")
        } else if version != self.version {
            Some("root-version")
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
struct SignalState {
    pending: u32,
    handlers: [(u64, u64); 32],
}

impl SignalState {
    const fn new() -> Self {
        Self {
            pending: 0,
            handlers: [(0, 0); 32],
        }
    }

    fn raise(&mut self, signo: u8) {
        if (1..32).contains(&signo) {
            self.pending |= 1u32 << signo;
        }
    }

    fn pop_pending(&mut self) -> Option<u8> {
        if self.pending == 0 {
            return None;
        }
        let bit = self.pending.trailing_zeros() as u8;
        self.pending &= !(1u32 << bit);
        Some(bit)
    }

    fn reset_handlers(&mut self) {
        self.handlers = [(0, 0); 32];
    }
}

#[derive(Clone, Copy)]
struct LoadedLib {
    base: u64,
    bytes: &'static [u8],
    backing: BackingId,
}

struct Process {
    pid: u64,
    parent: u64,
    state: State,
    task: Option<Task>,
    signals: SignalState,
    loaded_libs: [Option<LoadedLib>; 2],
    rlimit_pages: Option<usize>,
    rlimit_cpu_ticks: Option<u64>,
    cpu_ticks_used: u64,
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
    // Keep the in-flight command identifiable even after its last waiter exits.
    swap_read: Option<swap::InFlightRead>,
    reclaim_policy: ReclaimPolicy,
    synchronization: sync::Synchronization,
    #[cfg(smp_scheduler_lab)]
    batch_sequence: u64,
    #[cfg(smp_scheduler_lab)]
    concurrent: Option<concurrent::ProcessCpus>,
    #[cfg(smp_scheduler_lab)]
    disk_completion: Option<(u64, Result<usize, i64>)>,
    #[cfg(smp_scheduler_lab)]
    staged_swap: Option<CopiedSwapPage>,
    #[cfg(smp_scheduler_lab)]
    staged_file: Option<CopiedDiskFilePage>,
    #[cfg(smp_scheduler_lab)]
    observe_disk_gate: bool,
    #[cfg(smp_performance_lab)]
    perf_frames: alloc::vec::Vec<u64>,
}

struct DiskRead {
    ticket: u64,
    lba: u64,
    sectors: u64,
    mode: ReadMode,
    #[cfg(smp_performance_lab)]
    swap: bool,
}

impl DiskRead {
    fn start(self, disk: &mut Disk) -> Option<(u64, Result<usize, i64>)> {
        #[cfg(smp_performance_lab)]
        if self.swap {
            performance::event("swap-submit", 0, self.ticket, 0);
        }
        disk.begin_read(self.ticket, self.lba, self.sectors, self.mode)
            .err()
            .map(|error| (self.ticket, Err(error)))
    }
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
            swap_read: None,
            reclaim_policy: ReclaimPolicy::default(),
            synchronization: sync::Synchronization::default(),
            #[cfg(smp_scheduler_lab)]
            batch_sequence: 0,
            #[cfg(smp_scheduler_lab)]
            concurrent: None,
            #[cfg(smp_scheduler_lab)]
            disk_completion: None,
            #[cfg(smp_scheduler_lab)]
            staged_swap: None,
            #[cfg(smp_scheduler_lab)]
            staged_file: None,
            #[cfg(smp_scheduler_lab)]
            observe_disk_gate: archive.find("/etc/observe-disk-gate").is_ok(),
            #[cfg(smp_performance_lab)]
            perf_frames: alloc::vec::Vec::new(),
        };
        processes.slots[0] = Some(Process::new(INIT_PID, 0, init));
        Ok(processes)
    }

    fn cleanup(mut self, memory: &mut Memory) {
        let task_slots_before = self.slots.iter().flatten().count();
        let wait_records_before = self
            .slots
            .iter()
            .flatten()
            .filter(|process| process.state.is_wait_record())
            .count();
        let memory_before = memory.cleanup_inventory();
        self.disk.abort_read();
        #[cfg(smp_scheduler_lab)]
        if let Some(page) = self.staged_swap.take() {
            memory
                .finish_swap_page(None, page, false)
                .expect("release staged swap page");
        }
        #[cfg(smp_scheduler_lab)]
        if let Some(page) = self.staged_file.take() {
            memory.release_copied_disk_file_page(page);
        }
        if let Some(read) = self.swap_read.take() {
            memory.unpin_swap_read(read.wait.key);
        }
        for process in self.slots.iter().flatten() {
            if let State::WaitingSwapIn(wait) = process.state {
                Self::log_swap_cancellation(wait, process.pid, "process-cleanup");
            }
        }
        #[cfg(smp_scheduler_lab)]
        if let Some((ticket, _)) = self.disk_completion {
            writeln!(
                Serial,
                "disk-request: cancel ticket={ticket} reason=process-cleanup"
            )
            .ok();
        }
        #[cfg(smp_performance_lab)]
        for frame in self.perf_frames.drain(..) {
            memory.smp_release_frame(frame);
        }
        for slot in &mut self.slots {
            let Some(process) = slot.take() else {
                continue;
            };
            if let Some(task) = process.task {
                release_task(&mut self.pipes, &mut self.files, memory, task, process.pid);
                if process.pid != INIT_PID {
                    writeln!(Serial, "process: cleanup pid={}", process.pid).ok();
                }
            }
            for lib in process.loaded_libs.into_iter().flatten() {
                memory.release_backing(lib.backing);
            }
        }
        let task_slots_after = self.slots.iter().flatten().count();
        let wait_records_after = self
            .slots
            .iter()
            .flatten()
            .filter(|process| process.state.is_wait_record())
            .count();
        let memory_after = memory.cleanup_inventory();
        writeln!(
            Serial,
            "smp-cleanup: inventory task-slots-before={task_slots_before} task-slots-after={task_slots_after} wait-records-before={wait_records_before} wait-records-after={wait_records_after} swap-slots-before={} swap-slots-after={} swap-pins-before={} swap-pins-after={} resident-cache-before={} resident-cache-after={}",
            memory_before.swap_slots,
            memory_after.swap_slots,
            memory_before.swap_pins,
            memory_after.swap_pins,
            memory_before.resident_cache,
            memory_after.resident_cache,
        )
        .ok();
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
            || self.has_socket_poll_waiter()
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
            signals: SignalState::new(),
            loaded_libs: [None; 2],
            rlimit_pages: None,
            rlimit_cpu_ticks: None,
            cpu_ticks_used: 0,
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

    // Share one implementation between submission and completion.
    #[inline(never)]
    fn swap_in_waiter_permissions(
        &self,
        memory: &Memory,
        wait: &swap::Wait,
        submitting: bool,
    ) -> Option<bool> {
        #[cfg(smp_performance_lab)]
        let start = performance::trace_timestamp();
        let permissions = (|| {
            let task = self.task.as_ref()?;
            if !wait.matches_root(task.root()) {
                return None;
            }
            // The root version covers region changes under RUNTIME. Roots
            // without a registered incarnation must look up permissions again.
            let cached = (wait.root_incarnation != 0).then_some(wait.writable);
            if submitting && cached.is_some() {
                // Pinning a live swap slot is sufficient to read its sectors.
                // Check the target PTE when the root is quiescent at publication.
                return (task.root() == wait.key.root && memory.swap_key_is_live(wait.key))
                    .then_some(wait.writable);
            }
            task.swap_in_permissions(memory, wait.key, cached)
        })();
        #[cfg(smp_performance_lab)]
        performance::trace_elapsed("swap-waiter-validate", self.pid, wait.ticket, start);
        permissions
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
            self.service_ctrl_c();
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
                    || self.has_socket_poll_waiter()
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
            match self.deliver_pending_signal(memory, index) {
                SignalDelivery::Terminated(Some(outcome)) => return Ok(outcome),
                SignalDelivery::Terminated(None) => continue,
                SignalDelivery::Continue => {}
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

    #[inline(never)]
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
            Slice::Signal(call) => self.signal_call(memory, index, call),
            Slice::Poll(request) => self.poll_call(memory, index, request),
            Slice::EpollWait {
                epfd,
                address,
                max_events,
                deadline,
            } => self.epoll_wait_call(memory, index, epfd, address, max_events, deadline),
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

    #[inline(never)]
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
        if let Some(outcome) = self.complete_batch_slice(memory, first, first_result, false) {
            return Ok(Some(outcome));
        }
        Ok(second
            .zip(second_result)
            .and_then(|(index, result)| self.complete_batch_slice(memory, index, result, false)))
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
        fault_published: bool,
    ) -> Option<Outcome> {
        let older_reader = result.syscall().is_some() && self.oldest_reader().is_some();
        let process = self.slots[index].as_mut().expect("stopped process");
        assert!(process.state == State::BatchStopped);
        process.state = State::Ready;
        let task = self.ready_task_mut(index);
        let event = task.complete_remote(memory, result, older_reader);
        if fault_published {
            return None;
        }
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
                let pid = self.slots[index].as_ref().expect("faulting process").pid;
                let root = root.physical_address();
                let version = {
                    #[cfg(smp_scheduler_lab)]
                    {
                        crate::smp::address_space::version(root)
                    }
                    #[cfg(not(smp_scheduler_lab))]
                    {
                        0
                    }
                };
                let reason = if *error == 7 {
                    "cow-merged"
                } else {
                    "fault-recheck"
                };
                let page = address & !(PAGE_SIZE - 1);
                writeln!(
                    Serial,
                    "smp-cow: merge pid={pid} root={root:#x} version={version} address={page:#x} error={error:#x} reason={reason}"
                )
                .ok();
                return None;
            }
        }
        match event {
            Some(Slice::Stopped(outcome)) => self.handle_stopped(memory, index, outcome),
            Some(event) => self.handle_slice(memory, index, event),
            None => None,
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
        process.cpu_ticks_used = process.cpu_ticks_used.saturating_add(elapsed);
        if let Some(limit) = process.rlimit_cpu_ticks {
            if process.cpu_ticks_used >= limit {
                writeln!(
                    Serial,
                    "rlimit: sigxcpu pid={} ticks={} limit={limit}",
                    process.pid, process.cpu_ticks_used
                )
                .ok();
                process.signals.raise(24); // SIGXCPU -> exit 152
            }
        }
        self.synchronization.measure(index, process.pid, elapsed);
    }

    fn handle_file(&mut self, memory: &mut Memory, index: usize, call: FileCall) {
        let process = self.slots[index].as_mut().expect("ready process");
        let task = process.task.as_mut().expect("ready task");
        let result = match call {
            FileCall::Open(path, flags) => {
                self.files
                    .open(task.files_mut(), self.archive, path.as_str(), flags)
            }
            FileCall::Read(request) => {
                self.files
                    .read(memory, task.user_root(), process.pid, task.files(), request)
            }
            FileCall::Write(request) => {
                self.files
                    .write(memory, task.user_root(), task.files(), request)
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
            FileCall::SockListen(port) => self.files.open_tcp_listen(task.files_mut(), port),
            FileCall::SockAccept(fd) => self.files.open_tcp_accept(task.files_mut(), fd),
            FileCall::DlOpen { path, base } => {
                let res = self.dlopen(memory, index, path.as_str(), base);
                self.slots[index]
                    .as_mut()
                    .expect("dlopen caller")
                    .reply(res);
                return;
            }
            FileCall::DlSym { base, name } => {
                let res = self.dlsym(index, base, name.as_str());
                self.slots[index].as_mut().expect("dlsym caller").reply(res);
                return;
            }
            FileCall::EpollCreate => self.files.open_epoll(task.files_mut()),
            FileCall::EpollCtl {
                epfd,
                op,
                target_fd,
                events,
            } => self
                .files
                .epoll_ctl(task.files(), epfd, op, target_fd, events),
            FileCall::HwIoapicLab => crate::ioapic::run_lab(memory),
            FileCall::SetRlimit { resource, limit } => match resource {
                0 => {
                    process.rlimit_pages = (limit > 0).then_some(limit as usize);
                    writeln!(Serial, "rlimit: set pid={} as_pages={limit}", process.pid).ok();
                    0
                }
                1 => {
                    process.rlimit_cpu_ticks = (limit > 0).then_some(limit);
                    writeln!(Serial, "rlimit: set pid={} cpu_ticks={limit}", process.pid).ok();
                    0
                }
                _ => EINVAL,
            },
            FileCall::NetDns {
                server_ip,
                server_port,
                name,
            } => crate::net::dns_resolve(server_ip, server_port, name.as_str())
                .map(i64::from)
                .unwrap_or_else(|e| e),
            FileCall::GfxComposite { address, count } => {
                let sz = core::mem::size_of::<crate::lfb::WindowSpec>();
                let mut raw = alloc::vec![0u8; count * sz];
                if memory
                    .copy_from_task(task.user_root(), address, &mut raw)
                    .is_err()
                {
                    EFAULT
                } else {
                    let mut specs = alloc::vec::Vec::with_capacity(count);
                    for chunk in raw.chunks_exact(sz) {
                        specs.push(crate::lfb::WindowSpec {
                            x: u16::from_le_bytes([chunk[0], chunk[1]]),
                            y: u16::from_le_bytes([chunk[2], chunk[3]]),
                            w: u16::from_le_bytes([chunk[4], chunk[5]]),
                            h: u16::from_le_bytes([chunk[6], chunk[7]]),
                            bg_rgb: u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]),
                            title_rgb: u32::from_le_bytes([
                                chunk[12], chunk[13], chunk[14], chunk[15],
                            ]),
                            border_rgb: u32::from_le_bytes([
                                chunk[16], chunk[17], chunk[18], chunk[19],
                            ]),
                            accent_rgb: u32::from_le_bytes([
                                chunk[20], chunk[21], chunk[22], chunk[23],
                            ]),
                        });
                    }
                    match crate::lfb::composite_windows(memory, &specs) {
                        Ok(hash) => i64::from(hash),
                        Err(err) => err,
                    }
                }
            }
            FileCall::GfxDesktop { address } => {
                let sz = core::mem::size_of::<crate::lfb::DesktopScene>();
                let mut raw = alloc::vec![0u8; sz];
                if memory
                    .copy_from_task(task.user_root(), address, &mut raw)
                    .is_err()
                {
                    EFAULT
                } else {
                    let scene = unsafe {
                        core::ptr::read_unaligned(raw.as_ptr() as *const crate::lfb::DesktopScene)
                    };
                    match crate::lfb::composite_desktop(memory, &scene) {
                        Ok(hash) => i64::from(hash),
                        Err(err) => err,
                    }
                }
            }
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

    fn dlopen(&mut self, memory: &mut Memory, index: usize, path: &str, base: u64) -> i64 {
        use crate::elf::{SharedObject, R_X86_64_GLOB_DAT, R_X86_64_JUMP_SLOT, R_X86_64_RELATIVE};
        let pid = self.slots[index].as_ref().expect("dlopen caller").pid;
        let base = if base == 0 {
            let mut chosen = 0x5000_0000u64;
            for attempt in 0..16u64 {
                let rnd = crate::user::hardware_random_u64(pid.wrapping_add(attempt));
                let slot = rnd % 3840; // 3840 * 64 KiB = 240 MiB ASLR window in 0x5000_0000..0x5F00_0000
                let cand = 0x5000_0000u64 + slot * 0x10000;
                let collides = self.slots[index]
                    .as_ref()
                    .expect("dlopen caller")
                    .loaded_libs
                    .iter()
                    .flatten()
                    .any(|lib| lib.base == cand);
                if !collides {
                    chosen = cand;
                    break;
                }
            }
            writeln!(Serial, "aslr: dlopen pid={pid} base={chosen:#x}").ok();
            chosen
        } else {
            base
        };
        if !base.is_multiple_of(4096) || !(0x4000_0000..0x7000_0000).contains(&base) {
            return EINVAL;
        }
        let Ok(file) = self.archive.find(path) else {
            return ENOENT;
        };
        let bytes = file.data;
        let Ok(so) = SharedObject::parse(bytes) else {
            return ENOEXEC;
        };
        let lib_slot = match self.slots[index]
            .as_ref()
            .expect("dlopen caller")
            .loaded_libs
            .iter()
            .position(Option::is_none)
        {
            Some(s) => s,
            None => return ENFILE,
        };
        let Some(backing) = memory.reserve_file_backing(bytes) else {
            return ENOMEM;
        };
        let root = self.slots[index]
            .as_ref()
            .expect("dlopen caller")
            .task
            .as_ref()
            .expect("live task")
            .user_root();

        for seg in so.segments() {
            let first_page = seg.vaddr & !0xfff;
            let end = (seg.vaddr + seg.memory_size).next_multiple_of(4096);
            let mut page = first_page;
            while page < end {
                let target_va = base + page;
                if !seg.writable {
                    let file_page = (seg.file_offset + (page - first_page) as usize) / 4096;
                    match memory.map_shared_code_page(
                        root,
                        target_va,
                        backing,
                        file_page,
                        seg.executable,
                    ) {
                        Ok((frame, fresh)) => {
                            writeln!(
                                Serial,
                                "dynlink: map-rx pid={pid} base={base:#x} vaddr={target_va:#x} frame={frame:#x} shared={}",
                                u8::from(!fresh)
                            )
                            .ok();
                        }
                        Err(_) => {
                            memory.release_backing(backing);
                            return ENOMEM;
                        }
                    }
                } else {
                    let Ok(ptr) = memory.map_user_page(root, target_va, true, false) else {
                        memory.release_backing(backing);
                        return ENOMEM;
                    };
                    let seg_start = page.max(seg.vaddr);
                    let file_end = seg.vaddr + seg.bytes.len() as u64;
                    let copy_end = (page + 4096).min(file_end);
                    if seg_start < copy_end {
                        let first = (seg_start - seg.vaddr) as usize;
                        let last = (copy_end - seg.vaddr) as usize;
                        let src = &seg.bytes[first..last];
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                src.as_ptr(),
                                ptr.add((seg_start - page) as usize),
                                src.len(),
                            );
                        }
                    }
                }
                page += 4096;
            }
        }

        let mut rela_count = 0usize;
        for rela in so.relocations() {
            let val = match rela.r_type {
                R_X86_64_RELATIVE => base.wrapping_add_signed(rela.addend),
                R_X86_64_GLOB_DAT | R_X86_64_JUMP_SLOT => {
                    let Some(sym_va) = so.sym_value(rela.sym_index) else {
                        continue;
                    };
                    base.wrapping_add(sym_va).wrapping_add_signed(rela.addend)
                }
                _ => continue,
            };
            let target_va = base + rela.offset;
            if memory
                .copy_to_task(root, target_va, &val.to_le_bytes(), pid)
                .is_err()
            {
                memory.release_backing(backing);
                return EFAULT;
            }
            rela_count += 1;
        }
        writeln!(
            Serial,
            "dynlink: relocate pid={pid} path={path} base={base:#x} relas={rela_count}"
        )
        .ok();
        self.slots[index]
            .as_mut()
            .expect("dlopen caller")
            .loaded_libs[lib_slot] = Some(LoadedLib {
            base,
            bytes,
            backing,
        });
        base as i64
    }

    fn dlsym(&self, index: usize, base: u64, name: &str) -> i64 {
        use crate::elf::SharedObject;
        let process = self.slots[index].as_ref().expect("dlsym caller");
        let Some(lib) = process
            .loaded_libs
            .iter()
            .flatten()
            .find(|lib| lib.base == base)
        else {
            return ENOENT;
        };
        let Ok(so) = SharedObject::parse(lib.bytes) else {
            return ENOEXEC;
        };
        match so.lookup_symbol(name) {
            Some(off) => (base + off) as i64,
            None => ENOENT,
        }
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

    fn service_ctrl_c(&mut self) {
        if !interrupts::take_ctrl_c() {
            return;
        }
        // Deliver SIGINT (2) to the highest-PID live foreground process.
        let target_idx = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let p = slot.as_ref()?;
                (p.task.is_some() && !matches!(p.state, State::Exited(_))).then_some((p.pid, i))
            })
            .max_by_key(|&(pid, _)| pid)
            .map(|(_, i)| i);
        if let Some(idx) = target_idx {
            let p = self.slots[idx].as_mut().expect("ctrl-c target");
            let pid = p.pid;
            p.signals.raise(2);
            if matches!(p.state, State::WaitingKey(_) | State::WaitingPoll(_)) {
                p.reply(-4); // EINTR
            }
            writeln!(Serial, "signal: ctrl-c target_pid={pid} signo=2").ok();
        }
    }

    fn signal_call(&mut self, memory: &Memory, index: usize, call: SignalCall) {
        match call {
            SignalCall::Kill { pid, signo } => {
                if !(1..32).contains(&signo) {
                    self.slots[index].as_mut().expect("caller").reply(EINVAL);
                    return;
                }
                let sender_pid = self.slots[index].as_ref().expect("caller").pid;
                let target_idx = self.slots.iter().position(|slot| {
                    slot.as_ref()
                        .is_some_and(|p| p.pid == pid && p.task.is_some())
                });
                let Some(tidx) = target_idx else {
                    self.slots[index].as_mut().expect("caller").reply(-3); // ESRCH
                    return;
                };
                let target = self.slots[tidx].as_mut().expect("signal target");
                target.signals.raise(signo as u8);
                if matches!(target.state, State::WaitingKey(_) | State::WaitingPoll(_)) {
                    target.reply(-4); // EINTR
                }
                writeln!(
                    Serial,
                    "signal: send from={sender_pid} to={pid} signo={signo}"
                )
                .ok();
                self.slots[index].as_mut().expect("caller").reply(0);
            }
            SignalCall::SigAction {
                signo,
                handler,
                trampoline,
            } => {
                if !(1..32).contains(&signo) || signo == 9 {
                    self.slots[index].as_mut().expect("caller").reply(EINVAL);
                    return;
                }
                let p = self.slots[index].as_mut().expect("caller");
                p.signals.handlers[signo as usize] = (handler, trampoline);
                writeln!(
                    Serial,
                    "signal: action pid={} signo={signo} handler={handler:#x}",
                    p.pid
                )
                .ok();
                p.reply(0);
            }
            SignalCall::SigReturn => {
                let p = self.slots[index].as_mut().expect("caller");
                let pid = p.pid;
                let task = p.task.as_mut().expect("live task");
                match task.restore_signal_frame(memory) {
                    Ok(rip) => {
                        writeln!(Serial, "signal: return pid={pid} rip={rip:#x}").ok();
                    }
                    Err(()) => {
                        writeln!(Serial, "signal: bad-frame pid={pid}").ok();
                        p.reply(EFAULT);
                    }
                }
            }
        }
    }

    fn deliver_pending_signal(&mut self, memory: &mut Memory, index: usize) -> SignalDelivery {
        let Some(signo) = self.slots[index]
            .as_mut()
            .and_then(|p| p.signals.pop_pending())
        else {
            return SignalDelivery::Continue;
        };
        let (pid, handler, trampoline) = {
            let p = self.slots[index].as_ref().expect("signal target");
            let (h, t) = p.signals.handlers[signo as usize];
            (p.pid, h, t)
        };
        if signo == 9 || handler == 0 {
            let status = 128 + u64::from(signo);
            writeln!(
                Serial,
                "signal: terminate pid={pid} signo={signo} status={status}"
            )
            .ok();
            let outcome = Outcome::Exit {
                status,
                output: None,
            };
            return SignalDelivery::Terminated(self.finish_process(memory, index, outcome));
        }
        let task = self.slots[index]
            .as_mut()
            .expect("signal target")
            .task
            .as_mut()
            .expect("live task");
        match task.deliver_signal(memory, pid, signo, handler, trampoline) {
            Ok(old_rip) => {
                writeln!(
                    Serial,
                    "signal: deliver pid={pid} signo={signo} handler={handler:#x} rip={old_rip:#x}"
                )
                .ok();
                SignalDelivery::Continue
            }
            Err(()) => {
                writeln!(Serial, "signal: stack-fault pid={pid} signo={signo}").ok();
                let outcome = Outcome::Exit {
                    status: 128 + u64::from(signo),
                    output: None,
                };
                SignalDelivery::Terminated(self.finish_process(memory, index, outcome))
            }
        }
    }
}

enum SignalDelivery {
    Continue,
    Terminated(Option<Outcome>),
}
