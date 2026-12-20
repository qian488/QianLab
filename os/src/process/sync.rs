use core::{cmp::Reverse, fmt::Write};

use super::{
    read_futex_word, Process, Processes, State, CAPACITY, EAGAIN, EFAULT, EINVAL, ETIMEDOUT,
    INIT_PID,
};
use crate::interrupts;
use crate::memory::Memory;
use crate::user::SyncCall;
use crate::vmem::{self, FutexKey};
use crate::Serial;

const EPERM: i64 = -1;
const EBUSY: i64 = -16;
const ENOSPC: i64 = -28;
const EDEADLK: i64 = -35;
const EOWNERDEAD: i64 = -130;
const ENOTRECOVERABLE: i64 = -131;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Policy {
    #[default]
    RoundRobin,
    Priority,
    Inheritance,
    Weighted,
}

impl Policy {
    fn from_number(number: u64) -> Option<Self> {
        Some(match number {
            0 => Self::RoundRobin,
            1 => Self::Priority,
            2 => Self::Inheritance,
            3 => Self::Weighted,
            _ => return None,
        })
    }
}

pub(super) struct Scheduling {
    priority: u8,
    effective: u8,
    weight: u16,
    virtual_runtime: u64,
}

impl Default for Scheduling {
    fn default() -> Self {
        Self {
            priority: 1,
            effective: 1,
            weight: 1,
            virtual_runtime: 0,
        }
    }
}

impl Scheduling {
    pub(super) fn charge(&mut self, ticks: u64) {
        self.virtual_runtime = self
            .virtual_runtime
            .saturating_add(ticks * 1024 / u64::from(self.weight));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Consistency {
    Clean,
    OwnerDead,
    Unrecoverable,
}

#[derive(Clone, Copy)]
struct Mutex {
    key: FutexKey,
    owner: Option<u64>,
    consistency: Consistency,
}

#[derive(Default)]
pub(super) struct Synchronization {
    mutexes: [Option<Mutex>; 16],
    policy: Policy,
    virtual_clock: u64,
    measurement: Measurement,
}

#[derive(Default)]
struct Measurement {
    remaining: u64,
    used: [u64; CAPACITY],
    pids: [u64; CAPACITY],
}

impl Synchronization {
    pub(super) fn measure(&mut self, index: usize, pid: u64, ticks: u64) {
        let window = &mut self.measurement;
        if window.remaining == 0 || ticks == 0 {
            return;
        }
        let ticks = ticks.min(window.remaining);
        window.remaining -= ticks;
        window.used[index] += ticks;
        window.pids[index] = pid;
        if window.remaining == 0 {
            for (&pid, used) in window.pids.iter().zip(window.used) {
                if pid != 0 {
                    writeln!(Serial, "scheduler: sample pid={pid} ticks={used}").ok();
                }
            }
        }
    }
}

impl Processes {
    pub(super) fn mapping_has_local_mutex_owner(&self, index: usize, address: u64) -> bool {
        let caller = self.ready_task(index);
        let Some(key) = caller.futex_key(address) else {
            return false;
        };
        let root = caller.root();
        self.synchronization
            .mutexes
            .iter()
            .flatten()
            .filter(|mutex| mutex.key.object == key.object)
            .filter_map(|mutex| mutex.owner)
            .any(|owner| {
                self.slots.iter().flatten().any(|process| {
                    process.pid == owner
                        && process
                            .task
                            .as_ref()
                            .is_some_and(|task| task.root() == root)
                })
            })
    }

    pub(super) fn sync_vmem_call(&mut self, memory: &mut Memory, index: usize, call: vmem::Call) {
        if let vmem::Call::Map(ref mapping) = call {
            if let Some(limit) = self.slots[index]
                .as_ref()
                .expect("mapping caller")
                .rlimit_pages
            {
                let req_pages = mapping.length.div_ceil(4096) as usize;
                if req_pages > limit {
                    let pid = self.slots[index].as_ref().expect("mapping caller").pid;
                    writeln!(
                        Serial,
                        "rlimit: enomem pid={pid} req_pages={req_pages} limit={limit}"
                    )
                    .ok();
                    self.slots[index]
                        .as_mut()
                        .expect("mapping caller")
                        .reply(super::ENOMEM);
                    return;
                }
            }
        }
        if let vmem::Call::Unmap { address, .. } = call {
            if self.mapping_has_local_mutex_owner(index, address) {
                self.slots[index]
                    .as_mut()
                    .expect("mapping caller")
                    .reply(EBUSY);
                return;
            }
        }
        let process = self.slots[index].as_mut().expect("mapping caller");
        let task = process.task.as_mut().expect("live caller");
        #[cfg(smp_scheduler_lab)]
        let operation = match call {
            vmem::Call::Unmap { .. } => Some("unmap"),
            vmem::Call::Protect { .. } => Some("protect"),
            _ => None,
        };
        let result = task.vmem_call(memory, process.pid, call);
        #[cfg(smp_scheduler_lab)]
        if let (0, Some(operation)) = (result, operation) {
            crate::smp::address_space::bump(task.root(), operation);
        }
        process.reply(result);
    }

    pub(super) fn sync_call(&mut self, memory: &Memory, index: usize, call: SyncCall) {
        let [a, b, c, d, e] = call.arguments;
        let result = match call.number {
            32 => self.requeue(
                memory,
                index,
                Requeue {
                    source: a,
                    target: b,
                    expected: c,
                    wake: d,
                    move_count: e,
                },
            ),
            33 => match self.lock_mutex(memory, index, a, b) {
                Ok(None) => return,
                Ok(Some(value)) | Err(value) => value,
            },
            34 => self.mutex_control(index, a, false),
            35 => self.mutex_control(index, a, true),
            36 => self.set_scheduler(index, a, b),
            37 => self.scheduler_value(index, a),
            38 => self.measure_scheduler(index, a),
            _ => unreachable!("non-synchronization syscall"),
        };
        self.slots[index]
            .as_mut()
            .expect("sync caller")
            .reply(result);
    }

    pub(super) fn schedule_key(&self, index: usize) -> (Reverse<u8>, u64) {
        let scheduling = &self.slots[index]
            .as_ref()
            .expect("ready process")
            .scheduling;
        match self.synchronization.policy {
            Policy::RoundRobin => (Reverse(0), 0),
            Policy::Priority | Policy::Inheritance => (Reverse(scheduling.effective), 0),
            Policy::Weighted => (
                Reverse(0),
                scheduling
                    .virtual_runtime
                    .max(self.synchronization.virtual_clock),
            ),
        }
    }

    pub(super) fn advance_virtual_clock(&mut self, index: usize) {
        if self.synchronization.policy == Policy::Weighted {
            let (_, time) = self.schedule_key(index);
            self.synchronization.virtual_clock = time;
            self.slots[index]
                .as_mut()
                .expect("ready process")
                .scheduling
                .virtual_runtime = time;
        }
    }

    fn set_scheduler(&mut self, index: usize, operation: u64, value: u64) -> i64 {
        let process = self.slots[index].as_mut().expect("scheduler caller");
        match operation {
            0 if process.pid == INIT_PID => {
                let Some(policy) = Policy::from_number(value) else {
                    return EINVAL;
                };
                self.synchronization.policy = policy;
                self.synchronization.virtual_clock = 0;
                for process in self.slots.iter_mut().flatten() {
                    process.scheduling.virtual_runtime = 0;
                }
            }
            0 => return EPERM,
            1 if (1..=31).contains(&value) => process.scheduling.priority = value as u8,
            2 if (1..=1024).contains(&value) => process.scheduling.weight = value as u16,
            _ => return EINVAL,
        }
        self.refresh_priorities();
        0
    }

    fn scheduler_value(&self, index: usize, field: u64) -> i64 {
        let process = self.slots[index].as_ref().expect("scheduler caller");
        match field {
            0 => process.task.as_ref().expect("live caller").cpu_ticks as i64,
            1 => i64::from(process.scheduling.effective),
            _ => EINVAL,
        }
    }

    fn measure_scheduler(&mut self, index: usize, ticks: u64) -> i64 {
        let measurement = &mut self.synchronization.measurement;
        if ticks == 0 {
            return measurement.remaining as i64;
        }
        if self.slots[index].as_ref().expect("sync caller").pid != INIT_PID {
            return EPERM;
        }
        if measurement.remaining != 0 || ticks > 10_000 {
            return EINVAL;
        }
        *measurement = Measurement {
            remaining: ticks,
            ..Measurement::default()
        };
        #[cfg(smp_scheduler_lab)]
        writeln!(
            Serial,
            "scheduler: sample begin pid={INIT_PID} ticks={ticks}"
        )
        .ok();
        0
    }

    fn sync_key(&self, index: usize, address: u64) -> Result<FutexKey, i64> {
        self.slots[index]
            .as_ref()
            .and_then(|process| process.task.as_ref())
            .and_then(|task| task.futex_key(address))
            .ok_or(EINVAL)
    }

    fn requeue(&mut self, memory: &Memory, index: usize, request: Requeue) -> i64 {
        let result = (|| {
            let source = self.sync_key(index, request.source)?;
            let target = self.sync_key(index, request.target)?;
            let expected = u32::try_from(request.expected).map_err(|_| EINVAL)?;
            let wake = u32::try_from(request.wake).map_err(|_| EINVAL)?;
            let move_count = u32::try_from(request.move_count).map_err(|_| EINVAL)?;
            if source == target {
                return Err(EINVAL);
            }
            let caller = self.slots[index].as_ref().expect("requeue caller");
            let pid = caller.pid;
            let root = caller.task.as_ref().expect("requeue task").user_root();
            read_futex_word(memory, root, request.target).map_err(|_| EFAULT)?;
            let actual = read_futex_word(memory, root, request.source).map_err(|_| EFAULT)?;
            if actual != expected {
                return Err(EAGAIN);
            }

            let now = interrupts::ticks();
            self.wake_futex_timeouts(now);
            let mut woken = 0;
            let mut moved = 0;
            while woken < wake || moved < move_count {
                let Some(waiter) = self.slots.iter_mut().flatten().filter(|process| {
                    matches!(process.state, State::WaitingFutex { key, .. } if key == source)
                }).min_by_key(|process| match process.state {
                    State::WaitingFutex { ticket, .. } => ticket,
                    _ => unreachable!("only futex waiters selected"),
                }) else {
                    break;
                };
                if woken < wake {
                    waiter.reply(0);
                    woken += 1;
                } else {
                    let State::WaitingFutex { deadline, .. } = waiter.state else {
                        unreachable!("only futex waiters selected");
                    };
                    waiter.state = State::WaitingFutex {
                        key: target,
                        ticket: self.next_futex,
                        deadline,
                    };
                    self.next_futex += 1;
                    moved += 1;
                }
            }
            writeln!(Serial, "futex: requeue pid={pid} source={:#x} target={:#x} woken={woken} moved={moved} tick={now}", source.offset, target.offset).ok();
            Ok(i64::from(woken + moved))
        })();
        result.unwrap_or_else(|error| error)
    }

    fn lock_mutex(
        &mut self,
        memory: &Memory,
        index: usize,
        address: u64,
        timeout: u64,
    ) -> Result<Option<i64>, i64> {
        let key = self.sync_key(index, address)?;
        // IDs are monotonic. Retire records for objects that disappeared on unmap.
        for slot in &mut self.synchronization.mutexes {
            if slot.is_some_and(|mutex| !memory.has_backing(mutex.key.object)) {
                *slot = None;
            }
        }
        let now = interrupts::ticks();
        self.wake_mutex_timeouts(now);
        let caller = self.slots[index].as_ref().expect("mutex caller");
        let pid = caller.pid;
        let deadline = if timeout == u64::MAX {
            None
        } else {
            Some(now.checked_add(timeout).ok_or(EINVAL)?)
        };
        let slot = match self.mutex_slot(key) {
            Some(slot) => slot,
            None => {
                let slot = self
                    .synchronization
                    .mutexes
                    .iter()
                    .position(Option::is_none)
                    .ok_or(ENOSPC)?;
                self.synchronization.mutexes[slot] = Some(Mutex {
                    key,
                    owner: None,
                    consistency: Consistency::Clean,
                });
                slot
            }
        };
        let mutex = self.synchronization.mutexes[slot]
            .as_mut()
            .expect("mutex record");
        if mutex.consistency == Consistency::Unrecoverable {
            return Err(ENOTRECOVERABLE);
        }
        match mutex.owner {
            None => {
                mutex.owner = Some(pid);
                let result = if mutex.consistency == Consistency::OwnerDead {
                    EOWNERDEAD
                } else {
                    0
                };
                writeln!(
                    Serial,
                    "mutex: acquire pid={pid} offset={:#x} result={result} tick={now}",
                    key.offset
                )
                .ok();
                Ok(Some(result))
            }
            Some(owner) => {
                let mut dependency = Some(owner);
                while let Some(owner) = dependency {
                    if owner == pid {
                        return Err(EDEADLK);
                    }
                    dependency = self
                        .slots
                        .iter()
                        .flatten()
                        .find(|process| process.pid == owner)
                        .and_then(|process| self.waited_mutex_owner(process.state));
                }
                if timeout == 0 {
                    return Err(ETIMEDOUT);
                }
                self.slots[index].as_mut().expect("mutex caller").state = State::WaitingMutex {
                    key,
                    ticket: self.next_futex,
                    deadline,
                };
                self.next_futex += 1;
                writeln!(
                    Serial,
                    "mutex: block pid={pid} owner={owner} offset={:#x} tick={now}",
                    key.offset
                )
                .ok();
                self.refresh_priorities();
                Ok(None)
            }
        }
    }

    fn mutex_slot(&self, key: FutexKey) -> Option<usize> {
        self.synchronization
            .mutexes
            .iter()
            .position(|slot| slot.is_some_and(|mutex| mutex.key == key))
    }

    fn waited_mutex_owner(&self, state: State) -> Option<u64> {
        let State::WaitingMutex { key, .. } = state else {
            return None;
        };
        self.synchronization.mutexes[self.mutex_slot(key)?]?.owner
    }

    fn mutex_control(&mut self, index: usize, address: u64, consistent: bool) -> i64 {
        let Ok(key) = self.sync_key(index, address) else {
            return EINVAL;
        };
        let pid = self.slots[index].as_ref().expect("mutex caller").pid;
        let now = interrupts::ticks();
        self.wake_mutex_timeouts(now);
        let Some(slot) = self.mutex_slot(key) else {
            return EPERM;
        };
        let mutex = self.synchronization.mutexes[slot]
            .as_mut()
            .expect("mutex record");
        if mutex.owner != Some(pid) {
            return EPERM;
        }
        if consistent {
            if mutex.consistency != Consistency::OwnerDead {
                return EINVAL;
            }
            mutex.consistency = Consistency::Clean;
            writeln!(
                Serial,
                "mutex: consistent pid={pid} offset={:#x}",
                key.offset
            )
            .ok();
        } else {
            mutex.owner = None;
            if mutex.consistency == Consistency::OwnerDead {
                mutex.consistency = Consistency::Unrecoverable;
            }
            writeln!(
                Serial,
                "mutex: unlock pid={pid} offset={:#x} tick={now}",
                key.offset
            )
            .ok();
            self.handoff_mutex(slot);
        }
        0
    }

    fn handoff_mutex(&mut self, slot: usize) {
        let mutex = self.synchronization.mutexes[slot]
            .as_mut()
            .expect("mutex record");
        let key = mutex.key;
        let matches = |process: &Process| matches!(process.state, State::WaitingMutex { key: waiting, .. } if waiting == key);
        if mutex.consistency == Consistency::Unrecoverable {
            for waiter in self
                .slots
                .iter_mut()
                .flatten()
                .filter(|process| matches(process))
            {
                waiter.reply(ENOTRECOVERABLE);
            }
        } else {
            let priority = self.synchronization.policy == Policy::Inheritance;
            let next = self
                .slots
                .iter_mut()
                .flatten()
                .filter(|process| matches(process))
                .min_by_key(|process| {
                    let State::WaitingMutex { ticket, .. } = process.state else {
                        unreachable!("only mutex waiters selected");
                    };
                    (
                        Reverse(if priority {
                            process.scheduling.effective
                        } else {
                            0
                        }),
                        ticket,
                    )
                });
            if let Some(waiter) = next {
                mutex.owner = Some(waiter.pid);
                let result = if mutex.consistency == Consistency::OwnerDead {
                    EOWNERDEAD
                } else {
                    0
                };
                waiter.reply(result);
                writeln!(
                    Serial,
                    "mutex: acquire pid={} offset={:#x} result={result} tick={}",
                    waiter.pid,
                    key.offset,
                    interrupts::ticks()
                )
                .ok();
            } else if mutex.consistency == Consistency::Clean {
                self.synchronization.mutexes[slot] = None;
            }
        }
        self.refresh_priorities();
    }

    pub(super) fn release_mutexes(&mut self, pid: u64) {
        self.wake_mutex_timeouts(interrupts::ticks());
        for slot in 0..self.synchronization.mutexes.len() {
            let Some(mutex) = self.synchronization.mutexes[slot]
                .as_mut()
                .filter(|mutex| mutex.owner == Some(pid))
            else {
                continue;
            };
            mutex.owner = None;
            mutex.consistency = Consistency::OwnerDead;
            writeln!(
                Serial,
                "mutex: owner-dead pid={pid} offset={:#x}",
                mutex.key.offset
            )
            .ok();
            self.handoff_mutex(slot);
        }
    }

    pub(super) fn has_mutex_deadlines(&self) -> bool {
        self.slots.iter().flatten().any(|process| {
            matches!(
                process.state,
                State::WaitingMutex {
                    deadline: Some(_),
                    ..
                }
            )
        })
    }

    pub(super) fn wake_mutex_timeouts(&mut self, now: u64) {
        let mut changed = false;
        for process in self.slots.iter_mut().flatten() {
            if let State::WaitingMutex {
                deadline: Some(deadline),
                ..
            } = process.state
            {
                if deadline <= now {
                    process.reply(ETIMEDOUT);
                    changed = true;
                    writeln!(
                        Serial,
                        "mutex: timeout pid={} deadline={deadline} tick={now}",
                        process.pid
                    )
                    .ok();
                }
            }
        }
        if changed {
            self.refresh_priorities();
        }
    }

    fn refresh_priorities(&mut self) {
        let mut priorities = self.slots.each_ref().map(|slot| {
            slot.as_ref()
                .map_or(0, |process| process.scheduling.priority)
        });
        if self.synchronization.policy == Policy::Inheritance {
            let owners = self.slots.each_ref().map(|slot| {
                let owner = self.waited_mutex_owner(slot.as_ref()?.state)?;
                self.slots
                    .iter()
                    .position(|slot| slot.as_ref().is_some_and(|process| process.pid == owner))
            });
            for _ in 0..CAPACITY {
                for (waiter, owner) in owners.iter().enumerate() {
                    if let Some(owner) = *owner {
                        priorities[owner] = priorities[owner].max(priorities[waiter]);
                    }
                }
            }
        }
        for (slot, effective) in self.slots.iter_mut().zip(priorities) {
            if let Some(process) = slot.as_mut() {
                if process.scheduling.effective != effective {
                    writeln!(
                        Serial,
                        "scheduler: priority pid={} base={} effective={effective} tick={}",
                        process.pid,
                        process.scheduling.priority,
                        interrupts::ticks()
                    )
                    .ok();
                    process.scheduling.effective = effective;
                }
            }
        }
    }
}

struct Requeue {
    source: u64,
    target: u64,
    expected: u64,
    wake: u64,
    move_count: u64,
}
