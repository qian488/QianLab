use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::ptr::{addr_of, addr_of_mut, copy_nonoverlapping};

use crate::memory::{Memory, UserRoot};
use crate::{interrupts, Serial};

global_asm!(include_str!("user.S"));

const USER_CODE: u64 = 0x4000_2000;
const USER_STACK: u64 = 0x4000_3000;
const USER_DATA: u64 = 0x4000_4000;
const PAGE: usize = 4096;
const TSS_SIZE: usize = 104;

#[repr(C, packed)]
struct GdtPointer {
    limit: u16,
    base: u64,
}

#[repr(C, align(16))]
struct KernelStack([u8; 16 * 1024]);

static mut GDT: [u64; 7] = [0; 7];
static mut TSS: [u8; TSS_SIZE] = [0; TSS_SIZE];
static mut ENTRY_STACK: KernelStack = KernelStack([0; 16 * 1024]);

extern "C" {
    fn qian_enter_user(entry: u64, stack: u64) -> u64;
    fn qian_user_interrupt();
    static qian_user_program_start: u8;
    static qian_user_program_end: u8;
    static qian_user_fault_start: u8;
    static qian_user_fault_end: u8;
    static qian_user_write_start: u8;
    static qian_user_write_end: u8;
    static qian_user_execute_start: u8;
    static qian_user_execute_end: u8;
}

pub enum Fault {
    SupervisorRead,
    ReadOnlyWrite,
    NonExecutableJump,
}

pub fn init() {
    // The running kernel selectors keep the same descriptors as the boot GDT.
    let tss = addr_of_mut!(TSS).cast::<u8>();
    let stack_top = addr_of!(ENTRY_STACK) as u64 + core::mem::size_of::<KernelStack>() as u64;
    let base = tss as u64;
    let limit = (TSS_SIZE - 1) as u64;
    let tss_low =
        limit | ((base & 0x00ff_ffff) << 16) | (0x89 << 40) | (((base >> 24) & 0xff) << 56);
    let pointer = GdtPointer {
        limit: (core::mem::size_of::<[u64; 7]>() - 1) as u16,
        base: addr_of!(GDT) as u64,
    };
    unsafe {
        tss.add(4).cast::<u64>().write_unaligned(stack_top);
        tss.add(102).cast::<u16>().write_unaligned(TSS_SIZE as u16);
        addr_of_mut!(GDT).write([
            0,
            0x00af_9a00_0000_ffff,
            0x00cf_9200_0000_ffff,
            0x00cf_f200_0000_ffff,
            0x00af_fa00_0000_ffff,
            tss_low,
            base >> 32,
        ]);
        asm!("lgdt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags));
        asm!("ltr ax", in("ax") 0x28u16, options(nostack, preserves_flags));
    }
    interrupts::install_user_gate(qian_user_interrupt as *const () as usize);
}

fn program(
    memory: &mut Memory,
    root: &UserRoot,
    start: *const u8,
    end: *const u8,
    value: u8,
) -> Result<(), &'static str> {
    let size = (end as usize)
        .checked_sub(start as usize)
        .filter(|size| *size > 0 && *size <= PAGE)
        .ok_or("user program does not fit in a page")?;
    let code = memory.map_user_page(root, USER_CODE, false, true)?;
    memory.map_user_page(root, USER_STACK, true, false)?;
    let data = memory.map_user_page(root, USER_DATA, false, false)?;
    unsafe {
        copy_nonoverlapping(start, code, size);
        data.write(value);
    }
    Ok(())
}

fn run(memory: &Memory, root: &UserRoot) -> u64 {
    memory.activate_user_root(root);
    let status = unsafe { qian_enter_user(USER_CODE, USER_STACK + PAGE as u64) };
    memory.activate_kernel_root();
    status
}

pub fn verify_isolation(memory: &mut Memory) -> Result<(), &'static str> {
    let initial_pages = memory.available_pages();
    let first = memory.create_user_root()?;
    let result = verify_pair(memory, &first);
    memory.release_user_root(first);
    result?;
    if memory.available_pages() != initial_pages {
        return Err("user address-space teardown leaked a page");
    }
    Ok(())
}

fn verify_pair(memory: &mut Memory, first: &UserRoot) -> Result<(), &'static str> {
    let second = memory.create_user_root()?;
    let result = (|| {
        let start = addr_of!(qian_user_program_start);
        let end = addr_of!(qian_user_program_end);
        program(memory, first, start, end, b'A')?;
        program(memory, &second, start, end, b'B')?;
        if run(memory, first) != 7 || run(memory, &second) != 7 {
            return Err("a user program returned an unexpected status");
        }
        Ok(())
    })();
    let second_address = second.physical_address();
    memory.release_user_root(second);
    result?;
    writeln!(
        Serial,
        "user: isolated address={USER_DATA:#x} roots={:#x},{second_address:#x} exits=7,7",
        first.physical_address(),
    )
    .ok();
    Ok(())
}

pub fn probe_fault(memory: &mut Memory, fault: Fault) -> Result<(), &'static str> {
    let (start, end, label) = match fault {
        Fault::SupervisorRead => (
            addr_of!(qian_user_fault_start),
            addr_of!(qian_user_fault_end),
            "supervisor address 0x10000",
        ),
        Fault::ReadOnlyWrite => (
            addr_of!(qian_user_write_start),
            addr_of!(qian_user_write_end),
            "read-only address 0x40004000",
        ),
        Fault::NonExecutableJump => (
            addr_of!(qian_user_execute_start),
            addr_of!(qian_user_execute_end),
            "non-executable address 0x40004000",
        ),
    };
    let root = memory.create_user_root()?;
    let result = program(memory, &root, start, end, 0).and_then(|()| {
        writeln!(Serial, "user: probing {label}").ok();
        run(memory, &root);
        Err("ring 3 unexpectedly returned from a protected access")
    });
    memory.release_user_root(root);
    result
}

#[no_mangle]
extern "C" fn qian_user_dispatch(number: u64, argument: u64, cs: u64) -> i64 {
    if cs & 3 != 3 {
        return -1;
    }
    match number {
        0 if argument <= u8::MAX.into() => {
            writeln!(Serial, "user: write_byte={argument:#04x}").ok();
            0
        }
        0 => -22,
        1 => -4096,
        _ => -38,
    }
}
