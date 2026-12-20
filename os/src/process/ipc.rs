use core::fmt::Write;

use crate::files::{Descriptor, EBADF, EMFILE, MAX_OPEN};
use crate::memory::{Memory, UserRoot};
use crate::pipe::{Call, Pipes, POLLERR, POLLHUP, POLLNVAL};
use crate::user::{PollRequest, Task, MAX_POLL_FDS};
use crate::vmem::FutexKey;
use crate::{interrupts, Serial};

use super::{Process, Processes, State, EAGAIN, EFAULT, EINVAL, ENFILE, ETIMEDOUT};

impl Processes {
    pub(super) fn futex_wait(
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

    pub(super) fn has_futex_deadlines(&self) -> bool {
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

    pub(super) fn wake_futex_timeouts(&mut self, now: u64) {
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

    pub(super) fn futex_wake(&mut self, index: usize, address: u64, limit: u32) {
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
        let record = format_args!(
            "futex: wake pid={pid} object={object} offset={offset:#x} limit={limit} woken={woken}"
        );
        if timed {
            writeln!(Serial, "{record} tick={now}").ok();
        } else {
            writeln!(Serial, "{record}").ok();
        }
    }

    #[inline(never)]
    pub(super) fn pipe_call(&mut self, memory: &mut Memory, index: usize, call: Call) {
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

    #[inline(never)]
    pub(super) fn poll_call(&mut self, memory: &mut Memory, index: usize, request: PollRequest) {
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
        if let Some(result) =
            Self::poll_ready(&self.pipes, &self.files, memory, process, request, now)
        {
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

    pub(super) fn epoll_wait_call(
        &mut self,
        memory: &mut Memory,
        index: usize,
        epfd: u64,
        address: u64,
        max_events: usize,
        deadline: Option<u64>,
    ) {
        let task = self.slots[index]
            .as_ref()
            .expect("epoll caller")
            .task
            .as_ref()
            .expect("live task");
        let interests = match self.files.epoll_interests(task.files(), epfd) {
            Ok(list) => list,
            Err(err) => {
                self.slots[index].as_mut().expect("epoll caller").reply(err);
                return;
            }
        };
        let mut fds = [crate::user::PollFd { fd: 0, events: 0 }; MAX_POLL_FDS];
        let count = interests.len().min(MAX_POLL_FDS);
        for (dst, &(fd, ev)) in fds[..count].iter_mut().zip(&interests[..count]) {
            dst.fd = fd as i32;
            dst.events = ev;
        }
        let req = PollRequest {
            address,
            count,
            max_out: max_events.min(MAX_POLL_FDS),
            is_epoll: true,
            deadline,
            fds,
        };
        self.poll_call(memory, index, req);
    }

    pub(super) fn poll_ready(
        pipes: &Pipes,
        files: &crate::files::OpenFiles,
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
                    Some(Descriptor::File(id)) => files.poll_events(id),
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
        if request.is_epoll {
            // Write compact Linux-like epoll_event array: [{ events: u32, fd: u32 }; written]
            let mut bytes = [0u8; MAX_POLL_FDS * 8];
            let mut written = 0usize;
            for (fd, &revents) in request.fds[..request.count].iter().zip(&results) {
                if revents != 0 && written < request.max_out {
                    let off = written * 8;
                    bytes[off..off + 4].copy_from_slice(&u32::from(revents).to_le_bytes());
                    bytes[off + 4..off + 8].copy_from_slice(&(fd.fd as u32).to_le_bytes());
                    written += 1;
                }
            }
            if written > 0
                && memory
                    .copy_to_task(
                        task.user_root(),
                        request.address,
                        &bytes[..written * 8],
                        process.pid,
                    )
                    .is_err()
            {
                return Some(EFAULT);
            }
            return Some(written as i64);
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

    pub(super) fn wake_poll_waiters(&mut self, memory: &mut Memory, now: u64) {
        let active_roots = self.active_roots();
        for process in self.slots.iter_mut().flatten() {
            let State::WaitingPoll(request) = process.state else {
                continue;
            };
            let root = process.task.as_ref().expect("poll waiter").root();
            if active_roots.contains(&Some(root)) {
                continue;
            }
            if let Some(result) =
                Self::poll_ready(&self.pipes, &self.files, memory, process, request, now)
            {
                let pid = process.pid;
                process.reply(result);
                writeln!(Serial, "poll: wake pid={pid} result={result} tick={now}").ok();
            }
        }
    }

    pub(super) fn has_timed_poll(&self) -> bool {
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

    pub(super) fn has_socket_poll_waiter(&self) -> bool {
        self.files.has_any_socket()
            && self
                .slots
                .iter()
                .flatten()
                .any(|process| matches!(process.state, State::WaitingPoll(_)))
    }

    pub(super) fn duplicate_descriptor(&mut self, index: usize, old: u64, new: u64) {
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
                Descriptor::File(id) => {
                    let _ = self.files.release(id);
                }
                Descriptor::Pipe(end) => self.pipes.close(end),
            }
        }
        let pid = process.pid;
        process.reply(new as i64);
        writeln!(Serial, "fd: dup2 pid={pid} old={old} new={new}").ok();
    }

    pub(super) fn create_pipe(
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

    pub(super) fn wake_pipe_waiters(&mut self, memory: &mut Memory) {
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
}

pub(super) fn read_futex_word(memory: &Memory, root: &UserRoot, address: u64) -> Result<u32, ()> {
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
