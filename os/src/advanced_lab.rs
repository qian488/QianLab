use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::{memory::Memory, Serial};

const AD_IDLE: u64 = 0x4000_8000;
const AD_READ: u64 = 0x4000_5000;
const AD_WRITE: u64 = 0x4000_6000;
const PERMISSION: u64 = 0x4000_7000;
static PROTECTED_FAULT: AtomicBool = AtomicBool::new(false);

global_asm!(
    ".global qian_local_write, qian_local_store, qian_local_resume",
    "qian_local_write:",
    "qian_local_store:",
    "mov byte ptr [rdi], 2",
    "qian_local_resume:",
    "ret",
);

extern "C" {
    fn qian_local_write(address: u64);
    static qian_local_store: u8;
    static qian_local_resume: u8;
    static qian_ad_user_start: u8;
    static qian_ad_user_end: u8;
}

global_asm!(
    ".pushsection .rodata",
    ".global qian_ad_user_start, qian_ad_user_end",
    "qian_ad_user_start:",
    "mov al, byte ptr [{read}]",
    "mov byte ptr [{write}], 0x31",
    "xor edi, edi",
    "mov eax, 1",
    "int 0x80",
    "ud2",
    "qian_ad_user_end:",
    ".popsection",
    read = const AD_READ,
    write = const AD_WRITE,
);

pub(crate) fn recover_permission_fault(error: u64, rip: u64, address: u64) -> Option<u64> {
    if error == 3 && address == PERMISSION && rip == (&raw const qian_local_store) as u64 {
        PROTECTED_FAULT.store(true, Ordering::Relaxed);
        return Some((&raw const qian_local_resume) as u64);
    }
    None
}

pub(crate) fn verify(memory: &mut Memory) -> Result<(), &'static str> {
    let pages = memory.available_pages();
    verify_accessed_dirty(memory)?;
    verify_permission_invalidation(memory)?;
    if memory.available_pages() != pages {
        return Err("page-table experiment leaked physical frames");
    }
    writeln!(Serial, "advanced: page-table checks complete").ok();
    Ok(())
}

fn verify_accessed_dirty(memory: &mut Memory) -> Result<(), &'static str> {
    let root = memory.create_user_root()?;
    let result = (|| {
        let body =
            crate::user::built_in_body(&raw const qian_ad_user_start, &raw const qian_ad_user_end)?;
        crate::user::program(memory, &root, body, 0)?;
        for page in [AD_IDLE, AD_READ, AD_WRITE] {
            memory.map_user_page(&root, page, page == AD_WRITE, false)?;
        }
        for _ in 0..2 {
            // Activate this root and warm all three translations before clearing
            // A/D. Enter ring 3 with the same CR3 so only INVLPG resets them.
            unsafe {
                asm!("mov cr3, {}", in(reg) root.physical_address(), options(nostack, preserves_flags))
            };
            for page in [AD_IDLE, AD_READ, AD_WRITE] {
                unsafe { (page as *const u8).read_volatile() };
            }
            for page in [AD_IDLE, AD_READ, AD_WRITE] {
                if !memory.clear_accessed_dirty(&root, page) {
                    return Err("A/D test PTE missing");
                }
            }
            if crate::user::run(memory, &root)?
                != (crate::user::Outcome::Exit {
                    status: 0,
                    output: None,
                })
            {
                return Err("A/D user program did not exit normally");
            }
            let values = [AD_IDLE, AD_READ, AD_WRITE]
                .map(|page| memory.pte_flags(&root, page).unwrap() & 0x60);
            if values != [0, 0x20, 0x60] {
                return Err("CPU did not report expected accessed/dirty bits");
            }
            writeln!(
                Serial,
                "pte-ad: idle={:#x} read={:#x} write={:#x} clear=ok",
                values[0], values[1], values[2]
            )
            .ok();
        }
        Ok(())
    })();
    memory.activate_kernel_root();
    memory.release_user_root(root);
    result
}

fn verify_permission_invalidation(memory: &mut Memory) -> Result<(), &'static str> {
    let root = memory.create_user_root()?;
    if let Err(error) = memory.map_user_page(&root, PERMISSION, true, false) {
        memory.release_user_root(root);
        return Err(error);
    }
    PROTECTED_FAULT.store(false, Ordering::Relaxed);
    let active_root = root.physical_address();
    unsafe { asm!("mov cr3, {}", in(reg) active_root, options(nostack, preserves_flags)) };
    let page = PERMISSION as *mut u8;
    unsafe { page.write_volatile(1) };
    memory.set_user_writable(&root, PERMISSION, false);
    let before = unsafe { page.read_volatile() };
    unsafe { qian_local_write(PERMISSION) };
    let after = unsafe { page.read_volatile() };
    let same_root = crate::memory::read_cr3() == active_root;
    memory.activate_kernel_root();
    memory.release_user_root(root);
    if !PROTECTED_FAULT.load(Ordering::Relaxed) || before != 1 || after != 1 || !same_root {
        return Err("local invalidation did not enforce read-only protection");
    }
    writeln!(Serial, "tlb-local: root={active_root:#x} address={PERMISSION:#x} writable->read-only invlpg read=1 write-fault=0x3").ok();
    Ok(())
}
