use core::arch::global_asm;
use core::fmt::Write;
use core::ptr::addr_of;

use crate::memory::Memory;
use crate::user::{built_in_body, Outcome, Slice, Task};
use crate::{interrupts, Serial};

global_asm!(include_str!("scheduler_programs.S"));

const QUANTUM: u8 = 2;

extern "C" {
    static qian_scheduler_a_start: u8;
    static qian_scheduler_a_end: u8;
    static qian_scheduler_b_start: u8;
    static qian_scheduler_b_end: u8;
    static qian_scheduler_fault_start: u8;
    static qian_scheduler_fault_end: u8;
    static qian_scheduler_survivor_start: u8;
    static qian_scheduler_survivor_end: u8;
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
    suite(memory, "normal", [a, b])?;
    suite(memory, "fault", [survivor, fault])?;
    writeln!(Serial, "scheduler: done").ok();
    Ok(())
}

fn suite(memory: &mut Memory, name: &str, programs: [Program; 2]) -> Result<(), &'static str> {
    let pages = memory.available_pages();
    let mut tasks = [None, None];
    let result = (|| {
        for (slot, program) in tasks.iter_mut().zip(&programs) {
            *slot = Some(Task::new(memory, program.body, program.data)?);
        }
        writeln!(Serial, "scheduler: begin suite={name} pages={pages}").ok();
        round_robin(memory, &mut tasks, &programs)
    })();
    for task in tasks.into_iter().flatten() {
        task.release(memory);
    }
    let remaining = memory.available_pages();
    if remaining != pages {
        return Err("scheduler task teardown leaked a page");
    }
    result?;
    writeln!(Serial, "scheduler: complete suite={name} pages={remaining}").ok();
    Ok(())
}

fn round_robin(
    memory: &mut Memory,
    tasks: &mut [Option<Task>; 2],
    programs: &[Program; 2],
) -> Result<(), &'static str> {
    while tasks.iter().any(Option::is_some) {
        for (slot, program) in tasks.iter_mut().zip(programs) {
            let Some(task) = slot.as_mut() else {
                continue;
            };
            let name = program.name;
            writeln!(
                Serial,
                "scheduler: dispatch task={name} tick={} cr3={:#x}",
                interrupts::ticks(),
                task.root(),
            )
            .ok();
            match task.slice(memory, QUANTUM)? {
                Slice::Preempted {
                    tick,
                    rip,
                    syscalls,
                } => {
                    writeln!(Serial, "scheduler: preempt task={name} tick={tick} rip={rip:#x} syscalls={syscalls}").ok();
                }
                Slice::Finished(outcome) => {
                    if let Some(task) = slot.take() {
                        task.release(memory);
                    }
                    check_outcome(program, outcome)?;
                }
            }
        }
    }
    Ok(())
}

fn check_outcome(program: &Program, outcome: Outcome) -> Result<(), &'static str> {
    let name = program.name;
    match outcome {
        Outcome::Exit {
            status,
            output: Some(value),
        } => {
            writeln!(
                Serial,
                "scheduler: exit task={name} status={status} output={value}"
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
            writeln!(Serial, "scheduler: fault task={name} vector={vector} error={error:#x} rip={rip:#x} cr2={address:#x}").ok();
            if program.expected_output.is_none() && (vector, error, address) == (14, 5, 0x10000) {
                return Ok(());
            }
        }
        outcome => {
            writeln!(
                Serial,
                "scheduler: unexpected task={name} outcome={outcome:?}"
            )
            .ok();
        }
    }
    Err("a scheduled task did not complete its checks")
}
