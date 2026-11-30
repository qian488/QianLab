use core::arch::asm;
use core::fmt::Write;

use crate::{memory::Memory, Serial};

const AD_IDLE: u64 = 0x4000_4000;
const AD_READ: u64 = 0x4000_5000;
const AD_WRITE: u64 = 0x4000_6000;

pub(crate) fn verify(memory: &mut Memory) -> Result<(), &'static str> {
    let pages = memory.available_pages();
    verify_accessed_dirty(memory)?;
    verify_accessed_dirty(memory)?;
    if memory.available_pages() != pages {
        return Err("page-table experiment leaked physical frames");
    }
    writeln!(Serial, "advanced: pte-ad complete").ok();
    Ok(())
}

fn verify_accessed_dirty(memory: &mut Memory) -> Result<(), &'static str> {
    let root = memory.create_user_root()?;
    let idle = memory.map_user_page(&root, AD_IDLE, false, false)?;
    let read = memory.map_user_page(&root, AD_READ, false, false)?;
    let write = memory.map_user_page(&root, AD_WRITE, true, false)?;
    unsafe {
        idle.write(0x10);
        read.write(0x20);
        write.write(0x30);
    }
    memory.clear_accessed_dirty(&root, AD_IDLE);
    memory.clear_accessed_dirty(&root, AD_READ);
    memory.clear_accessed_dirty(&root, AD_WRITE);
    memory.activate_kernel_root();
    unsafe {
        asm!("mov cr3, {}", in(reg) root.physical_address(), options(nostack, preserves_flags))
    };
    unsafe {
        asm!("mov al, [{0}]", const AD_READ, out("al") _, options(nostack, preserves_flags));
        asm!("mov byte ptr [{0}], 0x31", const AD_WRITE, options(nostack, preserves_flags));
    }
    memory.activate_kernel_root();
    let idle_flags = memory
        .pte_flags(&root, AD_IDLE)
        .ok_or("A/D idle PTE missing")?;
    let read_flags = memory
        .pte_flags(&root, AD_READ)
        .ok_or("A/D read PTE missing")?;
    let write_flags = memory
        .pte_flags(&root, AD_WRITE)
        .ok_or("A/D write PTE missing")?;
    let values = (idle_flags & 0x60, read_flags & 0x60, write_flags & 0x60);
    memory.release_user_root(root);
    if values != (0, 0x20, 0x60) {
        return Err("CPU did not report expected accessed/dirty bits");
    }
    writeln!(
        Serial,
        "pte-ad: idle={:#x} read={:#x} write={:#x} clear=ok",
        values.0, values.1, values.2
    )
    .ok();
    Ok(())
}
