use core::fmt::Write;

use crate::memory::{Memory, UserRoot};
use crate::Serial;

const PIPE_SLOTS: usize = 4;
const CAPACITY: usize = 16;
const EFAULT: i64 = -14;
const EPIPE: i64 = -32;

pub(crate) const POLLIN: u16 = 0x0001;
pub(crate) const POLLOUT: u16 = 0x0004;
pub(crate) const POLLERR: u16 = 0x0008;
pub(crate) const POLLHUP: u16 = 0x0010;
pub(crate) const POLLNVAL: u16 = 0x0020;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Read,
    Write,
}

impl Operation {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct End {
    id: usize,
    pub(crate) operation: Operation,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) end: End,
    pub(crate) address: u64,
    pub(crate) length: u64,
}

pub(crate) enum Call {
    Create(u64),
    Close(usize),
    Transfer(Request),
}

struct Pipe {
    bytes: [u8; CAPACITY],
    head: usize,
    queued: usize,
    readers: usize,
    writers: usize,
}

#[derive(Default)]
pub(crate) struct Pipes {
    slots: [Option<Pipe>; PIPE_SLOTS],
}

impl Pipes {
    pub(crate) fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(Option::is_none)
    }

    pub(crate) fn create(&mut self, id: usize) -> [End; 2] {
        debug_assert!(self.slots[id].is_none());
        let pipe = Pipe {
            bytes: [0; CAPACITY],
            head: 0,
            queued: 0,
            readers: 1,
            writers: 1,
        };
        pipe.log_ends(id);
        self.slots[id] = Some(pipe);
        [
            End {
                id,
                operation: Operation::Read,
            },
            End {
                id,
                operation: Operation::Write,
            },
        ]
    }

    pub(crate) fn duplicate(&mut self, end: End) {
        let pipe = self.get(end);
        *pipe.count_mut(end.operation) += 1;
        pipe.log_ends(end.id);
    }

    pub(crate) fn close(&mut self, end: End) {
        let pipe = self.get(end);
        *pipe.count_mut(end.operation) -= 1;
        pipe.log_ends(end.id);
        if pipe.readers == 0 && pipe.writers == 0 {
            self.slots[end.id] = None;
        }
    }

    pub(crate) fn readiness(&self, end: End) -> u16 {
        let Some(pipe) = self.slots.get(end.id).and_then(Option::as_ref) else {
            return POLLNVAL;
        };
        match end.operation {
            Operation::Read => {
                let readable = if pipe.queued != 0 { POLLIN } else { 0 };
                let hangup = if pipe.writers == 0 { POLLHUP } else { 0 };
                readable | hangup
            }
            Operation::Write => {
                if pipe.readers == 0 {
                    POLLERR
                } else if pipe.queued < CAPACITY {
                    POLLOUT
                } else {
                    0
                }
            }
        }
    }

    // None means a peer must write, read or close an endpoint before this can complete.
    pub(crate) fn transfer(
        &mut self,
        memory: &mut Memory,
        root: &UserRoot,
        pid: u64,
        request: Request,
    ) -> Option<i64> {
        if request.length == 0 {
            return Some(0);
        }
        let End { id, operation } = request.end;
        let pipe = self.get(request.end);
        let count = match operation {
            Operation::Read if pipe.queued == 0 => return (pipe.writers == 0).then_some(0),
            Operation::Read => request.length.min(pipe.queued as u64) as usize,
            Operation::Write if pipe.readers == 0 => return Some(EPIPE),
            Operation::Write if pipe.queued == CAPACITY => return None,
            Operation::Write => request.length.min((CAPACITY - pipe.queued) as u64) as usize,
        };
        // Stage bytes before advancing either ring index. A failed copy leaves the ring untouched.
        let mut buffer = [0; CAPACITY];
        let bytes = &mut buffer[..count];
        match operation {
            Operation::Read => {
                for (offset, byte) in bytes.iter_mut().enumerate() {
                    *byte = pipe.bytes[(pipe.head + offset) % CAPACITY];
                }
                if memory
                    .copy_to_task(root, request.address, bytes, pid)
                    .is_err()
                {
                    return Some(EFAULT);
                }
                pipe.head = (pipe.head + count) % CAPACITY;
                pipe.queued -= count;
            }
            Operation::Write => {
                if memory.copy_from_task(root, request.address, bytes).is_err() {
                    return Some(EFAULT);
                }
                let tail = (pipe.head + pipe.queued) % CAPACITY;
                for (offset, byte) in bytes.iter().copied().enumerate() {
                    pipe.bytes[(tail + offset) % CAPACITY] = byte;
                }
                pipe.queued += count;
            }
        }
        writeln!(
            Serial,
            "pipe: transfer pid={pid} id={id} op={} count={count} queued={}",
            operation.name(),
            pipe.queued
        )
        .ok();
        Some(count as i64)
    }

    fn get(&mut self, end: End) -> &mut Pipe {
        self.slots[end.id].as_mut().expect("live pipe endpoint")
    }
}

impl Pipe {
    fn count_mut(&mut self, operation: Operation) -> &mut usize {
        match operation {
            Operation::Read => &mut self.readers,
            Operation::Write => &mut self.writers,
        }
    }

    fn log_ends(&self, id: usize) {
        writeln!(
            Serial,
            "pipe: ends id={id} readers={} writers={}",
            self.readers, self.writers
        )
        .ok();
    }
}
