use core::fmt::Write;

use crate::exec_args::ExecArgs;
use crate::files::{OpenFiles, EMFILE};
use crate::initramfs::Archive;
use crate::memory::Memory;
use crate::pipe::{Call, End, Pipes, Request};
use crate::user::{FileCall, Outcome, Slice, Task};
use crate::vmem::FutexKey;
use crate::{interrupts, Serial};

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
const EINVAL: i64 = -22;
const ENFILE: i64 = -23;
const EOVERFLOW: i64 = -75;
const ETIMEDOUT: i64 = -110;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    WaitingKey(u64),
    WaitingChild(u64),
    WaitingPipe(Request),
    WaitingFutex {
        key: FutexKey,
        ticket: u64,
        deadline: Option<u64>,
    },
    Exited(i64),
}

struct Process {
    pid: u64,
    parent: u64,
    state: State,
    task: Option<Task>,
}

struct Processes {
    slots: [Option<Process>; CAPACITY],
    next_pid: u64,
    next_reader: u64,
    next_futex: u64,
    cursor: usize,
    archive: &'static Archive<'static>,
    pipes: Pipes,
    files: OpenFiles,
}

pub(crate) fn run(
    memory: &mut Memory,
    init: Task,
    archive: &'static Archive<'static>,
) -> Result<Outcome, &'static str> {
    let mut processes = Processes {
        slots: [const { None }; CAPACITY],
        next_pid: INIT_PID + 1,
        next_reader: 0,
        next_futex: 0,
        cursor: 0,
        archive,
        pipes: Pipes::default(),
        files: OpenFiles::default(),
    };
    processes.slots[0] = Some(Process::new(INIT_PID, 0, init));
    let result = processes.schedule(memory);
    for process in processes.slots.into_iter().flatten() {
        if let Some(task) = process.task {
            release_task(
                &mut processes.pipes,
                &mut processes.files,
                memory,
                task,
                process.pid,
            );
            if process.pid != INIT_PID {
                writeln!(Serial, "process: cleanup pid={}", process.pid).ok();
            }
        }
    }
    result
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
    if error == "physical pages exhausted" {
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
        }
    }

    fn reply(&mut self, value: i64) {
        self.task.as_mut().expect("live task").return_syscall(value);
        self.state = State::Ready;
    }
}

impl Processes {
    fn schedule(&mut self, memory: &mut Memory) -> Result<Outcome, &'static str> {
        loop {
            self.wake_futex_timeouts();
            self.wake_readers();
            self.wake_pipe_waiters(memory);
            let older_reader = self.oldest_reader().is_some();
            let Some(index) = self.next_ready() else {
                if !older_reader && !self.has_futex_waiters() {
                    return Err("process table has no runnable process or device waiter");
                }
                interrupts::idle_until_key();
                continue;
            };
            let event = self.run_task(memory, index, older_reader)?;
            let current = self.slots[index].as_mut().expect("ready process");
            let task = current.task.as_mut().expect("ready task");
            match event {
                Slice::Preempted { .. } => {}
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
                Slice::Wait(pid) => self.wait(index, pid),
                Slice::File(..) => unreachable!("file calls finish within the task slice"),
                Slice::Pipe(call) => self.pipe_call(memory, index, call),
                Slice::Vmem(call) => {
                    let result = task.vmem_call(memory, current.pid, call);
                    current.reply(result);
                }
                Slice::FutexWait {
                    address,
                    expected,
                    timeout,
                } => {
                    self.futex_wait(memory, index, address, expected, timeout);
                }
                Slice::FutexWake { address, limit } => self.futex_wake(index, address, limit),
                Slice::Stopped(outcome) => {
                    if let Outcome::Fault {
                        vector: 14,
                        error,
                        cr2: Some(address),
                        ..
                    } = outcome
                    {
                        if task.resolve_page_fault(memory, current.pid, address, error) {
                            continue;
                        }
                    }
                    if current.pid == INIT_PID {
                        Self::log_outcome(INIT_PID, &outcome);
                        return Ok(outcome);
                    }
                    self.finish_child(memory, index, outcome);
                }
            }
        }
    }

    fn run_task(
        &mut self,
        memory: &mut Memory,
        index: usize,
        older_reader: bool,
    ) -> Result<Slice, &'static str> {
        let process = self.slots[index].as_mut().expect("ready process");
        let task = process.task.as_mut().expect("ready task");
        let mut ticks_left = QUANTUM;
        loop {
            let event = task.process_slice(memory, ticks_left, older_reader)?;
            let Slice::File(call, remaining) = event else {
                return Ok(event);
            };
            let result = match call {
                FileCall::Open(path) => {
                    self.files
                        .open(task.files_mut(), self.archive, path.as_str())
                }
                FileCall::Read(request) => {
                    self.files
                        .read(memory, task.user_root(), process.pid, task.files(), request)
                }
                FileCall::Close(fd) => self.files.close(task.files_mut(), fd),
            };
            // File I/O runs under the kernel root so it can update COW mappings.
            // Complete it within the same quantum as a synchronous syscall.
            task.return_syscall(result);
            ticks_left = remaining;
        }
    }

    fn next_ready(&mut self) -> Option<usize> {
        let index = (0..CAPACITY)
            .map(|offset| (self.cursor + offset) % CAPACITY)
            .find(|&index| {
                self.slots[index]
                    .as_ref()
                    .is_some_and(|p| p.state == State::Ready)
            })?;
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
        let mut value = [0; 4];
        if memory
            .copy_from_task(task.user_root(), address, &mut value)
            .is_err()
        {
            process.reply(EFAULT);
            return;
        }
        let actual = u32::from_le_bytes(value);
        let pid = process.pid;
        if actual != expected {
            process.reply(EAGAIN);
            writeln!(Serial, "futex: mismatch pid={pid} object={object} offset={offset:#x} expected={expected} actual={actual}").ok();
            return;
        }
        let deadline = match timeout {
            Some(duration) => match interrupts::ticks().checked_add(duration) {
                Some(deadline) => Some(deadline),
                None => {
                    process.reply(EINVAL);
                    return;
                }
            },
            None => None,
        };
        if deadline == Some(interrupts::ticks()) {
            process.reply(ETIMEDOUT);
            writeln!(
                Serial,
                "futex: timeout pid={pid} object={object} offset={offset:#x} deadline={} tick={}",
                deadline.expect("zero timeout deadline"),
                interrupts::ticks()
            )
            .ok();
            return;
        }
        // This scheduler runs on one CPU. No user writer or futex wake can
        // run between reading the word and marking the caller as waiting.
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

    fn has_futex_waiters(&self) -> bool {
        self.slots.iter().flatten().any(|process| {
            matches!(process.state, State::WaitingFutex { .. })
        })
    }

    fn wake_futex_timeouts(&mut self) {
        let now = interrupts::ticks();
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
                key.object,
                key.offset
            )
            .ok();
        }
    }

    fn futex_wake(&mut self, index: usize, address: u64, limit: u32) {
        let process = self.slots[index].as_mut().expect("futex caller");
        let task = process.task.as_ref().expect("live task");
        let Some(key @ FutexKey { object, offset }) = task.futex_key(address) else {
            process.reply(EINVAL);
            return;
        };
        let pid = process.pid;
        let mut woken = 0;
        while woken < limit {
            let oldest = self
                .slots
                .iter_mut()
                .flatten()
                .filter_map(|process| match process.state {
                    State::WaitingFutex {
                        key: waiting_key,
                        ticket,
                        ..
                    } if waiting_key == key => Some((ticket, process)),
                    _ => None,
                })
                .min_by_key(|(ticket, _)| *ticket);
            let Some((_, waiter)) = oldest else {
                break;
            };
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
        writeln!(
            Serial,
            "futex: wake pid={pid} object={object} offset={offset:#x} limit={limit} woken={woken}"
        )
        .ok();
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
        loop {
            let mut completed = false;
            for process in self.slots.iter_mut().flatten() {
                let State::WaitingPipe(request) = process.state else {
                    continue;
                };
                let task = process.task.as_ref().expect("waiting task");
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
        let child = self.slots[index].as_mut().expect("exiting process");
        let pid = child.pid;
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
