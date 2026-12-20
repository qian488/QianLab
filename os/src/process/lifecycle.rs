use alloc::borrow::Cow;
use core::fmt::Write;

use crate::exec_args::ExecArgs;
use crate::memory::Memory;
use crate::pipe::End;
use crate::user::{Outcome, Task};
use crate::Serial;

use super::{
    image_errno, lookup_errno, release_task, Process, Processes, State, EAGAIN, ECHILD, EIO,
    ENOMEM, EOVERFLOW, INIT_PID,
};

impl Processes {
    fn load_executable(&self, path: &str) -> Result<Cow<'static, [u8]>, i64> {
        if let Some(sub) = path.strip_prefix("/disk") {
            let sub = if sub.is_empty() { "/" } else { sub };
            if !sub.starts_with('/') {
                return Err(-2);
            }
            return crate::qfs::read_file_vec(sub).map(Cow::Owned);
        }
        self.archive
            .find(path)
            .map(|file| Cow::Borrowed(file.data))
            .map_err(lookup_errno)
    }

    pub(super) fn spawn(
        &mut self,
        memory: &mut Memory,
        parent: u64,
        path: &str,
        inherited: Option<(usize, End)>,
    ) -> Result<u64, i64> {
        let image = self.load_executable(path)?;
        let index = self.slots.iter().position(Option::is_none).ok_or(EAGAIN)?;
        let pid = self.next_pid;
        if pid > i64::MAX as u64 {
            return Err(EAGAIN);
        }
        let mut task = Task::from_elf(memory, &image).map_err(image_errno)?;
        if let Some((fd, end)) = inherited {
            task.files_mut().put_pipe(fd, end);
            self.pipes.duplicate(end);
        }
        self.slots[index] = Some(Process::new(pid, parent, task));
        self.next_pid += 1;
        writeln!(
            Serial,
            "process: spawn parent={parent} pid={pid} path={path}"
        )
        .ok();
        Ok(pid)
    }

    pub(super) fn fork(&mut self, memory: &mut Memory, parent_index: usize) -> Result<i64, i64> {
        let index = self.slots.iter().position(Option::is_none).ok_or(EAGAIN)?;
        let pid = i64::try_from(self.next_pid).map_err(|_| EAGAIN)?;
        let parent = self.slots[parent_index].as_ref().expect("fork parent");
        #[cfg(smp_scheduler_lab)]
        let parent_root = parent.task.as_ref().expect("fork task").root();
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
        #[cfg(smp_scheduler_lab)]
        crate::smp::address_space::bump(parent_root, "fork");
        self.files.duplicate(child.files());
        for end in child.files().pipe_ends() {
            self.pipes.duplicate(end);
        }
        let parent_pid = parent.pid;
        let parent_handlers = parent.signals.handlers;
        let parent_libs = parent.loaded_libs;
        for lib in parent_libs.into_iter().flatten() {
            memory.retain_backing(lib.backing);
        }
        let mut child_proc = Process::new(pid as u64, parent_pid, child);
        child_proc.signals.handlers = parent_handlers;
        child_proc.loaded_libs = parent_libs;
        self.slots[index] = Some(child_proc);
        self.next_pid += 1;
        writeln!(Serial, "process: fork parent={parent_pid} pid={pid} shared={shared} pages-before={before} pages-after={}", memory.available_pages()).ok();
        Ok(pid)
    }

    pub(super) fn spawn_thread(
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

    pub(super) fn exec(&mut self, memory: &mut Memory, index: usize, path: &str, args: &ExecArgs) {
        let image = self.load_executable(path);
        let process = self.slots[index].as_mut().expect("exec process");
        let pid = process.pid;
        let task = process.task.as_mut().expect("exec task");
        let old_root = task.root();
        let before = memory.available_pages();
        let result = image.and_then(|bytes| {
            task.replace_elf(memory, pid, &bytes, args)
                .map_err(image_errno)
        });
        let after = memory.available_pages();
        let path = path.escape_default();
        match result {
            Ok(()) => {
                process.signals.reset_handlers();
                for lib in process.loaded_libs.iter_mut() {
                    if let Some(l) = lib.take() {
                        memory.release_backing(l.backing);
                    }
                }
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

    pub(super) fn wait(&mut self, parent_index: usize, child: u64) {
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

    pub(super) fn finish_child(&mut self, memory: &mut Memory, index: usize, outcome: Outcome) {
        let pid = self.slots[index].as_ref().expect("exiting process").pid;
        self.cancel_pending_io(index, "process-exit");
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
        for lib in child.loaded_libs.iter_mut() {
            if let Some(l) = lib.take() {
                memory.release_backing(l.backing);
            }
        }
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

    pub(super) fn cancel_pending_io(&mut self, index: usize, reason: &'static str) {
        let Some((state, pid)) = self.slots[index]
            .as_ref()
            .map(|process| (process.state, process.pid))
        else {
            return;
        };
        match state {
            State::WaitingSwapIn(wait) => Self::log_swap_cancellation(wait, pid, reason),
            State::WaitingDisk { ticket, .. } | State::WaitingFilePage { ticket, .. } => {
                writeln!(
                    Serial,
                    "disk-request: cancel ticket={ticket} pid={pid} reason={reason}"
                )
                .ok();
            }
            _ => {}
        }
    }

    pub(super) fn reap(&mut self, parent_index: usize, child_index: usize, status: i64) {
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

    pub(super) fn log_outcome(pid: u64, outcome: &Outcome) {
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
