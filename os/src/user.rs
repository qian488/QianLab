use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::ptr::{addr_of, addr_of_mut, copy_nonoverlapping, null_mut};
use core::sync::atomic::{AtomicPtr, Ordering};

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
static ACTIVE_RUN: AtomicPtr<RunState> = AtomicPtr::new(null_mut());

extern "C" {
    fn qian_enter_user(entry: u64, stack: u64, kernel_root: u64) -> u64;
    fn qian_user_interrupt();
    static qian_user_program_start: u8;
    static qian_user_program_end: u8;
    static qian_user_fault_start: u8;
    static qian_user_fault_end: u8;
    static qian_user_write_start: u8;
    static qian_user_write_end: u8;
    static qian_user_execute_start: u8;
    static qian_user_execute_end: u8;
    static qian_user_invalid_opcode_start: u8;
    static qian_user_invalid_opcode_end: u8;
}

pub enum Fault {
    SupervisorRead,
    ReadOnlyWrite,
    NonExecutableJump,
    InvalidOpcode,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Exit {
        status: u64,
        output: Option<i64>,
    },
    Fault {
        vector: u64,
        error: u64,
        rip: u64,
        cr2: Option<u64>,
    },
}

#[derive(Default)]
struct RunState {
    output: Option<i64>,
    fault: Option<Outcome>,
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
    body: &[u8],
    value: u8,
) -> Result<(), &'static str> {
    if !(1..=PAGE).contains(&body.len()) {
        return Err("user program does not fit in a page");
    }
    let code = memory.map_user_page(root, USER_CODE, false, true)?;
    memory.map_user_page(root, USER_STACK, true, false)?;
    let data = memory.map_user_page(root, USER_DATA, false, false)?;
    unsafe {
        copy_nonoverlapping(body.as_ptr(), code, body.len());
        data.write(value);
    }
    Ok(())
}

fn run(memory: &Memory, root: &UserRoot) -> Result<Outcome, &'static str> {
    let mut state = RunState::default();
    ACTIVE_RUN
        .compare_exchange(
            null_mut(),
            addr_of_mut!(state),
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .map_err(|_| "a ring 3 program is already running")?;
    memory.activate_user_root(root);
    let status = unsafe { qian_enter_user(USER_CODE, USER_STACK + PAGE as u64, memory.root()) };
    ACTIVE_RUN.store(null_mut(), Ordering::Release);
    Ok(state.fault.unwrap_or(Outcome::Exit {
        status,
        output: state.output,
    }))
}

fn built_in_body(start: *const u8, end: *const u8) -> Result<&'static [u8], &'static str> {
    let size = (end as usize)
        .checked_sub(start as usize)
        .filter(|size| (1..=PAGE).contains(size))
        .ok_or("user program does not fit in a page")?;
    // The assembly labels bound one immutable built-in program in kernel rodata.
    Ok(unsafe { core::slice::from_raw_parts(start, size) })
}

pub fn run_native(memory: &mut Memory, code: &[u8]) -> Result<Outcome, &'static str> {
    let initial_pages = memory.available_pages();
    let root = memory.create_user_root()?;
    let result = program(memory, &root, code, 0).and_then(|()| run(memory, &root));
    memory.release_user_root(root);
    if memory.available_pages() != initial_pages {
        return Err("user address-space teardown leaked a page");
    }
    result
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
        let body = built_in_body(start, end)?;
        program(memory, first, body, b'A')?;
        program(memory, &second, body, b'B')?;
        let expected = Outcome::Exit {
            status: 7,
            output: None,
        };
        if run(memory, first)? != expected || run(memory, &second)? != expected {
            return Err("a user program returned an unexpected outcome");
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

pub fn probe_fault(memory: &mut Memory, fault: Fault) -> Result<Outcome, &'static str> {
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
        Fault::InvalidOpcode => (
            addr_of!(qian_user_invalid_opcode_start),
            addr_of!(qian_user_invalid_opcode_end),
            "invalid opcode",
        ),
    };
    writeln!(Serial, "user: probing {label}").ok();
    run_native(memory, built_in_body(start, end)?)
}

pub(crate) fn record_fault(vector: u64, error: u64, rip: u64, cr2: Option<u64>) -> bool {
    let state = ACTIVE_RUN.load(Ordering::Acquire);
    if state.is_null() {
        return false;
    }
    // The boot CPU owns the context, and its interrupt gate masks external interrupts.
    unsafe {
        (*state).fault = Some(Outcome::Fault {
            vector,
            error,
            rip,
            cr2,
        })
    };
    true
}

#[no_mangle]
extern "C" fn qian_user_dispatch(number: u64, argument: u64, cs: u64) -> i64 {
    let state = ACTIVE_RUN.load(Ordering::Acquire);
    if cs & 3 != 3 || state.is_null() {
        return -1;
    }
    match number {
        0 if argument <= u8::MAX.into() => {
            writeln!(Serial, "user: write_byte={argument:#04x}").ok();
            0
        }
        0 => -22,
        1 => -4096,
        2 => {
            unsafe { (*state).output = Some(argument as i64) };
            0
        }
        _ => -38,
    }
}
