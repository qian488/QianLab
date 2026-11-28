use core::fmt::Write;

use crate::memory::Memory;
use crate::user::{Outcome, Task};
use crate::{scheduler, Serial};

pub(crate) fn run(
    memory: &mut Memory,
    mut bundle: &[u8],
    test_exhaustion: bool,
) -> Result<(), &'static str> {
    let pages = memory.available_pages();
    let mut index = 0;
    while !bundle.is_empty() {
        let (size, rest) = bundle
            .split_first_chunk::<4>()
            .ok_or("missing ELF program size")?;
        let size = u32::from_le_bytes(*size) as usize;
        let (bytes, remaining) = rest.split_at_checked(size).ok_or("truncated ELF bundle")?;
        if index == 0 && test_exhaustion {
            verify_exhaustion(memory, bytes)?;
        }

        let result = match Task::from_elf(memory, bytes) {
            Ok(task) => Ok(scheduler::run_elf(memory, task)?),
            Err(error) => Err(error),
        };
        if memory.available_pages() != pages {
            return Err("ELF load or execution leaked a page");
        }
        match result {
            Ok(Outcome::Exit { status, output: Some(output) }) => {
                writeln!(Serial, "elf: case={index} exit status={status} output={output} pages={pages}")
            }
            Ok(Outcome::Exit { status, output: None }) => {
                writeln!(Serial, "elf: case={index} exit status={status} output=none pages={pages}")
            }
            Ok(Outcome::Fault { vector, error, rip, cr2: Some(address) }) => {
                writeln!(Serial, "elf: case={index} fault vector={vector} error={error:#x} rip={rip:#x} cr2={address:#x} pages={pages}")
            }
            Ok(Outcome::Fault { vector, error, rip, cr2: None }) => {
                writeln!(Serial, "elf: case={index} fault vector={vector} error={error:#x} rip={rip:#x} cr2=none pages={pages}")
            }
            Err(reason) => writeln!(Serial, "elf: case={index} reject reason={reason} pages={pages}"),
        }
        .ok();
        index += 1;
        bundle = remaining;
    }
    writeln!(Serial, "elf: complete cases={index} pages={pages}").ok();
    Ok(())
}

fn verify_exhaustion(memory: &mut Memory, bytes: &[u8]) -> Result<(), &'static str> {
    let baseline = memory.available_pages();
    let reservation = memory.create_user_root()?;
    let result = (|| {
        let mut address = 0x5000_0000;
        // Leave enough frames for a root and at least one mapping, but fewer
        // than the complete fixture needs, so the allocator fails mid-load.
        while memory.available_pages() > 6 {
            memory.map_user_page(&reservation, address, true, false)?;
            address += 4096;
        }
        let before = memory.available_pages();
        if before < 5 {
            return Err("too few pages remain to exercise a partial ELF load");
        }
        match Task::from_elf(memory, bytes) {
            Err("physical pages exhausted") => {}
            Err(error) => return Err(error),
            Ok(task) => {
                task.release(memory);
                return Err("ELF fixture unexpectedly fit in the remaining pages");
            }
        }
        let after = memory.available_pages();
        if after != before {
            return Err("failed ELF load did not return all partially allocated pages");
        }
        Ok((before, after))
    })();
    memory.release_user_root(reservation);
    if memory.available_pages() != baseline {
        return Err("ELF exhaustion test did not return all reserved pages");
    }
    let (before, after) = result?;
    writeln!(
        Serial,
        "elf: allocation-failure before={before} after={after} restored={baseline}"
    )
    .ok();
    Ok(())
}
