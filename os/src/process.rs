use core::fmt::Write;

use crate::initramfs::Archive;
use crate::memory::Memory;
use crate::user::{Outcome, Slice, Task};
use crate::{interrupts, Serial};

const CAPACITY: usize = 8;
const INIT_PID: u64 = 1;
const QUANTUM: u8 = 2;
const ENOENT: i64 = -2;
const EIO: i64 = -5;
const ENOEXEC: i64 = -8;
const ECHILD: i64 = -10;
const EAGAIN: i64 = -11;
const ENOMEM: i64 = -12;
const EINVAL: i64 = -22;
const EOVERFLOW: i64 = -75;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    WaitingKey(u64),
    WaitingChild(u64),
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
    cursor: usize,
    archive: &'static Archive<'static>,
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
        cursor: 0,
        archive,
    };
    processes.slots[0] = Some(Process::new(INIT_PID, 0, init, archive));
    let result = processes.schedule(memory);
    for process in processes.slots.into_iter().flatten() {
        if let Some(task) = process.task {
            task.release(memory);
            if process.pid != INIT_PID {
                writeln!(Serial, "process: cleanup pid={}", process.pid).ok();
            }
        }
    }
    result
}

impl Process {
    fn new(pid: u64, parent: u64, mut task: Task, archive: &'static Archive<'static>) -> Self {
        task.set_archive(archive);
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
            self.wake_readers();
            let older_reader = self.oldest_reader().is_some();
            let Some(index) = self.next_ready() else {
                if !older_reader {
                    return Err("process table has no runnable process or device waiter");
                }
                interrupts::idle_until_key();
                continue;
            };
            let current = self.slots[index].as_mut().expect("ready process");
            let task = current.task.as_mut().expect("ready task");
            match task.process_slice(memory, QUANTUM, older_reader)? {
                Slice::Preempted { .. } => {}
                Slice::Blocked { .. } => {
                    current.state = State::WaitingKey(self.next_reader);
                    self.next_reader += 1;
                    writeln!(Serial, "process: block pid={} on=keyboard", current.pid).ok();
                }
                Slice::Spawn(path) => {
                    let parent = current.pid;
                    let result = match self.spawn(memory, parent, path.as_str()) {
                        Ok(pid) => pid as i64,
                        Err(errno) => errno,
                    };
                    self.slots[index]
                        .as_mut()
                        .expect("parent process")
                        .reply(result);
                }
                Slice::Wait(pid) => self.wait(index, pid),
                Slice::Finished(outcome) => {
                    if current.pid == INIT_PID {
                        Self::log_outcome(INIT_PID, &outcome);
                        return Ok(outcome);
                    }
                    self.finish_child(memory, index, outcome);
                }
            }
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

    fn spawn(&mut self, memory: &mut Memory, parent: u64, path: &str) -> Result<u64, i64> {
        let file = self.archive.find(path).map_err(|error| {
            if error == "invalid initramfs path" {
                EINVAL
            } else {
                ENOENT
            }
        })?;
        let index = self.slots.iter().position(Option::is_none).ok_or(EAGAIN)?;
        let pid = self.next_pid;
        if pid > i64::MAX as u64 {
            return Err(EAGAIN);
        }
        let task = Task::from_elf(memory, file.data).map_err(|error| {
            if error == "physical pages exhausted" {
                ENOMEM
            } else {
                ENOEXEC
            }
        })?;
        self.slots[index] = Some(Process::new(pid, parent, task, self.archive));
        self.next_pid += 1;
        writeln!(
            Serial,
            "process: spawn parent={parent} pid={pid} path={}",
            file.path
        )
        .ok();
        Ok(pid)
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
        child.task.take().expect("exiting task").release(memory);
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
