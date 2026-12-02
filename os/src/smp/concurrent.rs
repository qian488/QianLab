use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::initramfs::Archive;
use crate::memory::Memory;
use crate::user::{Outcome, RemoteContext, RemoteSlice, Slice, Task};
use crate::{interrupts, Serial};

use super::scheduler::{activate_concurrent, load_task, Scheduler};
use super::{idle_when, notify, run_slice, SpinLock};

const CONTROL: u64 = 0x6000_0000;
const QUANTUM: u8 = 2;
const MAX_EVENTS: usize = 8192;
const NAMES: [&str; 2] = ["left", "right"];

#[derive(Clone, Copy)]
enum Event {
    Dispatch {
        cpu: usize,
        task: usize,
        seq: u64,
        root: u64,
    },
    Stop {
        cpu: usize,
        task: usize,
        seq: u64,
        reason: &'static str,
        ticks: u8,
    },
    Syscall {
        cpu: usize,
        task: usize,
        seq: u64,
        number: u64,
        result: i64,
    },
    Gate {
        event: &'static str,
        cpu: usize,
    },
    Exit {
        cpu: usize,
        task: usize,
        status: u64,
        checksum: i64,
    },
}

impl Event {
    fn write(self) {
        match self {
            Self::Dispatch { cpu, task, seq, root } => writeln!(
                Serial, "smp-concurrent: dispatch cpu={cpu} task={} seq={seq} root={root:#x}", NAMES[task],
            ),
            Self::Stop { cpu, task, seq, reason, ticks } => writeln!(
                Serial, "smp-concurrent: stop cpu={cpu} task={} seq={seq} reason={reason} ticks={ticks}", NAMES[task],
            ),
            Self::Syscall { cpu, task, seq, number, result } => writeln!(
                Serial, "smp-concurrent: syscall cpu={cpu} task={} seq={seq} number={number} result={result}", NAMES[task],
            ),
            Self::Gate { event, cpu } => writeln!(Serial, "smp-concurrent: gate {event} cpu={cpu}"),
            Self::Exit { cpu, task, status, checksum } => writeln!(
                Serial, "smp-concurrent: exit cpu={cpu} task={} status={status} checksum={checksum}", NAMES[task],
            ),
        }.ok();
    }
}

struct Worker {
    task: Task,
    owner: Option<(usize, u64)>,
    preemptions: u32,
    checksum: i64,
}

struct Lab {
    memory: Memory,
    workers: [Worker; 2],
    ready: [VecDeque<usize>; 2],
    events: Vec<Event>,
    sequence: u64,
    exited: usize,
    left: usize,
    cpus: usize,
    kernel_root: u64,
    control: usize,
    migrate: bool,
    gate: bool,
}

static STATE: SpinLock<Option<Lab>> = SpinLock::new(None);
static GATE_RELEASED: AtomicU32 = AtomicU32::new(0);

impl Lab {
    fn event(&mut self, event: Event) {
        assert!(self.events.len() < MAX_EVENTS, "concurrent trace overflow");
        self.events.push(event);
    }

    fn push(&mut self, cpu: usize, task: usize) {
        assert!(self.workers[task].owner.is_none());
        assert!(!self.ready.iter().any(|queue| queue.contains(&task)));
        self.ready[cpu].push_back(task);
    }

    fn take(&mut self, cpu: usize) -> Option<(usize, u64, RemoteContext)> {
        let task = self.ready[cpu].pop_front()?;
        self.sequence += 1;
        let seq = self.sequence;
        let worker = &mut self.workers[task];
        assert!(worker.owner.replace((cpu, seq)).is_none());
        let context = worker.task.remote_context();
        self.event(Event::Dispatch {
            cpu,
            task,
            seq,
            root: context.root(),
        });
        Some((task, seq, context))
    }

    fn finish(&mut self, cpu: usize, task: usize, seq: u64, slice: RemoteSlice) -> Option<usize> {
        let syscall = slice.syscall();
        let preempted = slice.is_preempted();
        let reason = if preempted {
            "preempted"
        } else if syscall.is_some() {
            "syscall"
        } else {
            "fault"
        };
        self.event(Event::Stop {
            cpu,
            task,
            seq,
            reason,
            ticks: slice.ticks(),
        });
        let worker = &mut self.workers[task];
        assert_eq!(worker.owner.take(), Some((cpu, seq)));
        if let Some((number, argument)) = syscall {
            let event = worker.task.complete_remote(&self.memory, slice, false);
            let result = match (number, event) {
                (0, None) => 0,
                (1, Some(Slice::Stopped(Outcome::Exit { status, .. }))) => {
                    assert_eq!(status, 0, "concurrent worker failed");
                    let checksum = worker.checksum;
                    self.event(Event::Syscall {
                        cpu,
                        task,
                        seq,
                        number,
                        result: 0,
                    });
                    self.event(Event::Exit {
                        cpu,
                        task,
                        status,
                        checksum,
                    });
                    self.exited += 1;
                    return None;
                }
                (2, None) => {
                    worker.checksum = argument as i64;
                    0
                }
                (25, Some(Slice::SetTls(base))) => worker.task.set_tls(&self.memory, base),
                (37, Some(Slice::Sync(_))) if argument == 0 => worker.task.cpu_ticks as i64,
                _ => panic!("unexpected concurrent worker syscall"),
            };
            worker.task.return_syscall(result);
            self.event(Event::Syscall {
                cpu,
                task,
                seq,
                number,
                result,
            });
            if self.gate && cpu == 1 && (number, argument) == (0, u64::from(b'R')) {
                self.event(Event::Gate {
                    event: "release",
                    cpu,
                });
                GATE_RELEASED.store(1, Ordering::Release);
            }
            self.push(cpu, task);
            return Some(cpu);
        }
        assert!(preempted, "concurrent worker faulted");
        worker.task.complete_remote(&self.memory, slice, false);
        worker.preemptions += 1;
        let target = if self.migrate && worker.preemptions <= 2 {
            1 - cpu
        } else {
            cpu
        };
        self.push(target, task);
        Some(target)
    }
}

fn with_lab<T>(operation: impl FnOnce(&mut Lab) -> T) -> T {
    operation(STATE.lock().as_mut().expect("concurrent state published"))
}

fn cpu_loop(cpu: usize) {
    let kernel_root = with_lab(|lab| lab.kernel_root);
    loop {
        let (job, done) = with_lab(|lab| (lab.take(cpu), lab.exited == 2));
        let Some((task, seq, context)) = job else {
            if done {
                break;
            }
            idle_when(|| with_lab(|lab| lab.ready[cpu].is_empty() && lab.exited != 2));
            continue;
        };
        let slice = run_slice(context, kernel_root, QUANTUM).expect("run concurrent worker");
        if cpu == 0 && slice.syscall() == Some((0, u64::from(b'G'))) && with_lab(|lab| lab.gate) {
            with_lab(|lab| {
                lab.event(Event::Gate {
                    event: "enter",
                    cpu,
                });
                unsafe { &*((lab.control + 4) as *const AtomicU32) }.store(1, Ordering::Release);
            });
            let deadline = interrupts::ticks() + 400;
            while GATE_RELEASED.load(Ordering::Acquire) == 0 {
                assert!(interrupts::ticks() < deadline, "concurrent gate timed out");
                core::hint::spin_loop();
            }
            with_lab(|lab| {
                lab.event(Event::Gate {
                    event: "leave",
                    cpu,
                })
            });
        }
        let (target, done, cpus) = with_lab(|lab| {
            let target = lab.finish(cpu, task, seq, slice);
            (target, lab.exited == 2, lab.cpus)
        });
        if cpus == 2 && (target == Some(1 - cpu) || done) {
            notify(1 - cpu).expect("notify concurrent CPU");
        }
    }
    let cpus = with_lab(|lab| {
        lab.left += 1;
        lab.cpus
    });
    if cpus == 2 && cpu == 1 {
        notify(0).expect("notify concurrent join");
    }
}

pub(super) fn ap_loop() -> ! {
    cpu_loop(1);
    crate::halt()
}

pub(super) fn run_lab(
    mut memory: Memory,
    archive: &Archive<'static>,
    scheduler: &Scheduler,
    mode: &[u8],
) -> Result<Memory, &'static str> {
    let cpus = scheduler.cpu_count();
    let gate = mode == b"concurrent-gate";
    let migrate = mode == b"concurrent-migrate";
    if cpus != 2 && (gate || migrate) {
        return Err("concurrent gate and migration require two CPUs");
    }
    let left = load_task(&mut memory, archive, "/bin/left")?;
    let right = match load_task(&mut memory, archive, "/bin/right") {
        Ok(task) => task,
        Err(error) => {
            left.release(&mut memory);
            return Err(error);
        }
    };
    let control = match unsafe {
        memory.smp_map_shared_control_page(left.user_root(), right.user_root(), CONTROL)
    } {
        Ok(control) => control,
        Err(error) => {
            left.release(&mut memory);
            right.release(&mut memory);
            return Err(error);
        }
    };
    let flag = if mode == b"concurrent-stress" {
        2
    } else {
        u32::from(gate)
    };
    unsafe { &*control.cast::<AtomicU32>() }.store(flag, Ordering::Release);
    let mut lab = Lab {
        memory,
        workers: [left, right].map(|task| Worker {
            task,
            owner: None,
            preemptions: 0,
            checksum: 0,
        }),
        ready: [VecDeque::with_capacity(2), VecDeque::with_capacity(2)],
        events: Vec::with_capacity(MAX_EVENTS),
        sequence: 0,
        exited: 0,
        left: 0,
        cpus,
        kernel_root: scheduler.kernel_root(),
        control: control as usize,
        migrate,
        gate,
    };
    lab.push(0, 0);
    lab.push(cpus - 1, 1);
    *STATE.lock() = Some(lab);
    if cpus == 2 {
        activate_concurrent();
    }
    cpu_loop(0);
    while with_lab(|lab| lab.left) != cpus {
        idle_when(|| with_lab(|lab| lab.left) != cpus);
    }
    let lab = STATE.lock().take().expect("concurrent state joined");
    let mut memory = lab.memory;
    for worker in lab.workers {
        worker.task.release(&mut memory);
    }
    for event in lab.events {
        event.write();
    }
    Ok(memory)
}
