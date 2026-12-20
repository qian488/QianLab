use core::arch::global_asm;
use core::fmt::Write;
use core::ptr::addr_of;

use crate::memory::Memory;
use crate::user::{built_in_body, Outcome, Slice, Task};
use crate::{interrupts, Serial};

global_asm!(include_str!("scheduler_programs.S"));
global_asm!(include_str!("keyboard_programs.S"));

const QUANTUM: u8 = 2;

pub(crate) fn run_elf(memory: &mut Memory, mut task: Task) -> Result<Outcome, &'static str> {
    let result = loop {
        match task.slice(memory, QUANTUM, false) {
            Ok(Slice::Preempted { .. }) => {}
            Ok(Slice::Blocked { .. }) => loop {
                if let Some(code) = interrupts::key() {
                    task.deliver_key(code);
                    break;
                }
                interrupts::idle_until_key();
            },
            Ok(Slice::Stopped(outcome)) => break Ok(outcome),
            Ok(
                Slice::Spawn(..)
                | Slice::Exec(..)
                | Slice::Fork
                | Slice::Thread { .. }
                | Slice::SetTls(_)
                | Slice::SwapOut(_)
                | Slice::EnablePressureSwap
                | Slice::SetReclaimPolicy(_)
                | Slice::ReclaimFile(_)
                | Slice::Wait(_)
                | Slice::File(..)
                | Slice::Pipe(_)
                | Slice::Vmem(_)
                | Slice::FileMap { .. }
                | Slice::FutexWait { .. }
                | Slice::FutexWake { .. }
                | Slice::Sync(_)
                | Slice::Signal(_)
                | Slice::Poll(_)
                | Slice::EpollWait { .. }
                | Slice::Dup2 { .. },
            ) => break Err("unexpected process request"),
            #[cfg(smp_scheduler_lab)]
            Ok(Slice::ObserveDiskGate) => break Err("unexpected disk request"),
            #[cfg(smp_performance_lab)]
            Ok(Slice::PerformanceMarker { .. }) => break Err("unexpected performance request"),
            Ok(Slice::ReadDiskAsync(..) | Slice::ReleaseDiskGate) => {
                break Err("unexpected disk request")
            }
            Err(error) => break Err(error),
        }
    };
    task.release(memory);
    result
}

extern "C" {
    static qian_scheduler_a_start: u8;
    static qian_scheduler_a_end: u8;
    static qian_scheduler_b_start: u8;
    static qian_scheduler_b_end: u8;
    static qian_scheduler_fault_start: u8;
    static qian_scheduler_fault_end: u8;
    static qian_scheduler_survivor_start: u8;
    static qian_scheduler_survivor_end: u8;
    static qian_keyboard_reader_start: u8;
    static qian_keyboard_reader_end: u8;
    static qian_keyboard_worker_start: u8;
    static qian_keyboard_worker_end: u8;
}

struct Program {
    name: &'static str,
    body: &'static [u8],
    data: u8,
    expected_output: Option<i64>,
}

pub(crate) fn verify(memory: &mut Memory) -> Result<(), &'static str> {
    let a = Program {
        name: "A",
        body: built_in_body(
            addr_of!(qian_scheduler_a_start),
            addr_of!(qian_scheduler_a_end),
        )?,
        data: b'A',
        expected_output: Some(65),
    };
    let b = Program {
        name: "B",
        body: built_in_body(
            addr_of!(qian_scheduler_b_start),
            addr_of!(qian_scheduler_b_end),
        )?,
        data: b'B',
        expected_output: Some(66),
    };
    let survivor = Program {
        name: "survivor",
        body: built_in_body(
            addr_of!(qian_scheduler_survivor_start),
            addr_of!(qian_scheduler_survivor_end),
        )?,
        data: b'C',
        expected_output: Some(67),
    };
    let fault = Program {
        name: "fault",
        body: built_in_body(
            addr_of!(qian_scheduler_fault_start),
            addr_of!(qian_scheduler_fault_end),
        )?,
        data: 0,
        expected_output: None,
    };
    suite(memory, "scheduler", "suite=normal", [a, b])?;
    suite(memory, "scheduler", "suite=fault", [survivor, fault])?;
    writeln!(Serial, "scheduler: done").ok();
    Ok(())
}

pub(crate) fn verify_keyboard(memory: &mut Memory, case: &str) -> Result<(), &'static str> {
    let body = built_in_body(
        addr_of!(qian_keyboard_reader_start),
        addr_of!(qian_keyboard_reader_end),
    )?;
    let reader = |name, key| Program {
        name,
        body,
        data: key,
        expected_output: Some(i64::from(key)),
    };
    match case {
        "fast" => suite(memory, "keyboard", "case=fast", [reader("reader", 0x1e)]),
        "block" => {
            let worker = Program {
                name: "worker",
                body: built_in_body(
                    addr_of!(qian_keyboard_worker_start),
                    addr_of!(qian_keyboard_worker_end),
                )?,
                data: 0,
                expected_output: Some(77),
            };
            suite(
                memory,
                "keyboard",
                "case=block",
                [reader("reader", 0x1e), worker],
            )
        }
        "fifo" => suite(
            memory,
            "keyboard",
            "case=fifo",
            [reader("first", 0x1e), reader("second", 0x30)],
        ),
        _ => Err("unknown keyboard experiment"),
    }
}

fn suite<const N: usize>(
    memory: &mut Memory,
    prefix: &str,
    name: &str,
    programs: [Program; N],
) -> Result<(), &'static str> {
    let pages = memory.available_pages();
    let mut tasks = [const { None }; N];
    let result = (|| {
        for (slot, program) in tasks.iter_mut().zip(&programs) {
            *slot = Some(Task::new(memory, program.body, program.data)?);
        }
        writeln!(Serial, "{prefix}: begin {name} pages={pages}").ok();
        if name == "case=fast" {
            writeln!(
                Serial,
                "keyboard: awaiting input tick={}",
                interrupts::ticks()
            )
            .ok();
            while !interrupts::key_pending() {
                interrupts::idle_until_key();
            }
            writeln!(Serial, "keyboard: queued tick={}", interrupts::ticks()).ok();
        }
        round_robin(memory, prefix, &mut tasks, &programs)
    })();
    for task in tasks.into_iter().flatten() {
        task.release(memory);
    }
    let remaining = memory.available_pages();
    if remaining != pages {
        return Err("scheduler task teardown leaked a page");
    }
    result?;
    writeln!(Serial, "{prefix}: complete {name} pages={remaining}").ok();
    Ok(())
}

fn round_robin<const N: usize>(
    memory: &mut Memory,
    prefix: &str,
    tasks: &mut [Option<Task>; N],
    programs: &[Program; N],
) -> Result<(), &'static str> {
    let mut waiting = [None; N];
    let mut next_ticket = 0u64;
    while tasks.iter().any(Option::is_some) {
        for (index, program) in programs.iter().enumerate() {
            wake_readers(prefix, tasks, programs, &mut waiting);
            if waiting[index].is_some() {
                continue;
            }
            let slot = &mut tasks[index];
            let Some(task) = slot.as_mut() else {
                continue;
            };
            let name = program.name;
            writeln!(
                Serial,
                "{prefix}: dispatch task={name} tick={} cr3={:#x}",
                interrupts::ticks(),
                task.root(),
            )
            .ok();
            match task.slice(memory, QUANTUM, waiting.iter().any(Option::is_some))? {
                Slice::Preempted {
                    tick,
                    rip,
                    syscalls,
                } => {
                    if prefix == "scheduler" {
                        writeln!(Serial, "{prefix}: preempt task={name} tick={tick} rip={rip:#x} syscalls={syscalls}").ok();
                    } else {
                        writeln!(Serial, "{prefix}: preempt task={name} tick={tick}").ok();
                    }
                }
                Slice::Blocked { tick, syscalls } => {
                    waiting[index] = Some(next_ticket);
                    next_ticket += 1;
                    writeln!(
                        Serial,
                        "{prefix}: block task={name} tick={tick} syscalls={syscalls}"
                    )
                    .ok();
                }
                Slice::Stopped(outcome) => {
                    if let Some(task) = slot.take() {
                        task.release(memory);
                    }
                    check_outcome(prefix, program, outcome)?;
                }
                Slice::Spawn(..)
                | Slice::Exec(..)
                | Slice::Fork
                | Slice::Thread { .. }
                | Slice::SetTls(_)
                | Slice::SwapOut(_)
                | Slice::EnablePressureSwap
                | Slice::SetReclaimPolicy(_)
                | Slice::ReclaimFile(_)
                | Slice::Wait(_)
                | Slice::File(..)
                | Slice::Pipe(_)
                | Slice::Vmem(_)
                | Slice::FileMap { .. }
                | Slice::FutexWait { .. }
                | Slice::FutexWake { .. }
                | Slice::Sync(_)
                | Slice::Signal(_)
                | Slice::Poll(_)
                | Slice::EpollWait { .. }
                | Slice::Dup2 { .. }
                | Slice::ReadDiskAsync(..)
                | Slice::ReleaseDiskGate => return Err("unexpected process request"),
                #[cfg(smp_scheduler_lab)]
                Slice::ObserveDiskGate => return Err("unexpected process request"),
                #[cfg(smp_performance_lab)]
                Slice::PerformanceMarker { .. } => return Err("unexpected performance request"),
            }
        }
        if waiting.iter().any(Option::is_some)
            && tasks
                .iter()
                .zip(&waiting)
                .all(|(task, wait)| task.is_none() || wait.is_some())
        {
            idle_for_input(prefix);
        }
    }
    Ok(())
}

fn wake_readers<const N: usize>(
    prefix: &str,
    tasks: &mut [Option<Task>; N],
    programs: &[Program; N],
    waiting: &mut [Option<u64>; N],
) {
    while let Some(index) = waiting
        .iter()
        .enumerate()
        .filter_map(|(index, ticket)| ticket.map(|ticket| (ticket, index)))
        .min()
        .map(|(_, index)| index)
    {
        let Some(code) = interrupts::key() else {
            return;
        };
        let task = tasks[index].as_mut().expect("a waiting reader owns a task");
        task.deliver_key(code);
        waiting[index] = None;
        writeln!(
            Serial,
            "{prefix}: wake task={} code={code:#x} tick={}",
            programs[index].name,
            interrupts::ticks()
        )
        .ok();
    }
}

fn idle_for_input(prefix: &str) {
    let start = interrupts::ticks();
    let mut reported = false;
    while !interrupts::key_pending() {
        let tick = interrupts::ticks();
        if !reported && tick.wrapping_sub(start) >= 3 {
            writeln!(Serial, "{prefix}: idle tick={tick}").ok();
            reported = true;
        }
        interrupts::idle_until_key();
    }
}

fn check_outcome(prefix: &str, program: &Program, outcome: Outcome) -> Result<(), &'static str> {
    let name = program.name;
    match outcome {
        Outcome::Exit {
            status,
            output: Some(value),
        } => {
            writeln!(
                Serial,
                "{prefix}: exit task={name} status={status} output={value}"
            )
            .ok();
            if status == 0 && program.expected_output == Some(value) {
                return Ok(());
            }
        }
        Outcome::Fault {
            vector,
            error,
            rip,
            cr2: Some(address),
        } => {
            writeln!(Serial, "{prefix}: fault task={name} vector={vector} error={error:#x} rip={rip:#x} cr2={address:#x}").ok();
            if program.expected_output.is_none() && (vector, error, address) == (14, 5, 0x10000) {
                return Ok(());
            }
        }
        outcome => {
            writeln!(
                Serial,
                "{prefix}: unexpected task={name} outcome={outcome:?}"
            )
            .ok();
        }
    }
    Err("a scheduled task did not complete its checks")
}
