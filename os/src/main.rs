#![no_std]
#![no_main]

extern crate alloc;

use core::arch::{asm, global_asm};
use core::fmt::{self, Write};
use core::panic::PanicInfo;

mod acpi;
mod advanced_lab;
mod allocator;
mod ata;
mod buddy;
mod console;
mod demo;
mod elf;
mod elf_lab;
mod exec_args;
mod files;
mod initramfs;
mod interrupts;
mod ioapic;
mod journal;
mod lfb;
mod memory;
mod mouse;
mod net;
mod pipe;
mod process;
mod qfs;
mod scheduler;
mod screen;
#[cfg(smp_lab)]
mod smp;
mod speaker;
mod spin;
mod user;
mod virtio_blk;
mod virtio_net;
mod vmem;

const NATIVE_PROGRAMS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/native-programs.bin"));
const KEYBOARD_CASE: &str = env!("QIAN_OS_KEYBOARD_CASE");
const ELF_PROGRAMS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/elf-programs.bin"));
const INITRAMFS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/initramfs.cpio"));

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    cld",
    "    lea rdi, [rip + __bss_start]",
    "    lea rcx, [rip + __bss_end]",
    "    sub rcx, rdi",
    "    xor eax, eax",
    "    rep stosb",
    "    mov rsp, {stack_top}",
    "    mov rax, {stack_sentinel}",
    "    mov qword ptr [{stack_base}], rax",
    "    call {main}",
    stack_base = const allocator::BSP_STACK_BASE,
    stack_top = const allocator::BSP_STACK_TOP,
    stack_sentinel = const allocator::STACK_SENTINEL,
    main = sym kernel_main,
);

struct Serial;

#[cfg(smp_scheduler_lab)]
static SERIAL_OUTPUT: spin::SpinLock<()> = spin::SpinLock::new(());

impl Serial {
    const DATA: u16 = 0x3f8;

    fn enabled() -> bool {
        #[cfg(smp_performance_lab)]
        {
            !smp::performance::running()
        }
        #[cfg(not(smp_performance_lab))]
        {
            true
        }
    }

    fn init() {
        outb(Self::DATA + 1, 0);
        outb(Self::DATA + 3, 0x80);
        outb(Self::DATA, 1);
        outb(Self::DATA + 1, 0);
        outb(Self::DATA + 3, 0x03);
        outb(Self::DATA + 2, 0xc7);
        outb(Self::DATA + 4, 0x0b);
    }
}

impl Write for Serial {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.write_fmt(format_args!("{text}"))
    }

    #[inline(never)]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> fmt::Result {
        if !Self::enabled() {
            return Ok(());
        }
        #[cfg(smp_scheduler_lab)]
        let flags: u64;
        #[cfg(smp_scheduler_lab)]
        unsafe {
            asm!("pushfq", "pop {}", "cli", out(reg) flags);
        }
        #[cfg(smp_scheduler_lab)]
        let output = SERIAL_OUTPUT.lock();
        let result = SerialPort.write_fmt(args);
        #[cfg(smp_scheduler_lab)]
        {
            drop(output);
            if flags & (1 << 9) != 0 {
                interrupts::enable();
            }
        }
        result
    }
}

struct SerialPort;

impl Write for SerialPort {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for byte in text.bytes() {
            while inb(Serial::DATA + 5) & 0x20 == 0 {
                core::hint::spin_loop();
            }
            outb(Serial::DATA, byte);
        }
        Ok(())
    }
}

extern "C" fn kernel_main() -> ! {
    Serial::init();
    writeln!(Serial, "Hello OS\nqian-kernel-lab: booted").ok();
    allocator::init();
    interrupts::init();
    let mut memory = lab_result(memory::init());
    if cfg!(memory_lab)
        || cfg!(scheduler_lab)
        || cfg!(advanced_lab)
        || !KEYBOARD_CASE.is_empty()
        || !NATIVE_PROGRAMS.is_empty()
        || !ELF_PROGRAMS.is_empty()
        || !INITRAMFS.is_empty()
    {
        user::init();
    }
    interrupts::enable();
    if cfg!(smp_lab) {
        #[cfg(smp_lab)]
        {
            #[cfg(smp_scheduler_lab)]
            if cfg!(smp_scheduler_lab) {
                lab_result(smp::run_scheduler_lab(memory, INITRAMFS));
                halt();
            }
            lab_result(smp::run(&mut memory));
            halt();
        }
    }

    if !INITRAMFS.is_empty() {
        if let Err(error) = boot_initramfs(&mut memory) {
            writeln!(Serial, "fs: error {error}").ok();
        }
        halt();
    }

    if cfg!(scheduler_lab) {
        lab_result(scheduler::verify(&mut memory));
        halt();
    }
    if cfg!(advanced_lab) {
        lab_result(advanced_lab::verify(&mut memory));
        halt();
    }
    if !KEYBOARD_CASE.is_empty() {
        lab_result(scheduler::verify_keyboard(&mut memory, KEYBOARD_CASE));
        halt();
    }
    if !ELF_PROGRAMS.is_empty() {
        lab_result(elf_lab::run(
            &mut memory,
            ELF_PROGRAMS,
            cfg!(elf_failure_test),
        ));
        halt();
    }

    if cfg!(memory_lab) {
        memory_lab(&mut memory);
    }
    if !NATIVE_PROGRAMS.is_empty() {
        lab_result(run_native_programs(&mut memory, NATIVE_PROGRAMS));
        halt();
    }

    if let Err(error) = console::boot() {
        writeln!(Serial, "console: error {error}").ok();
        halt();
    }

    let mut cursor = screen::Cursor::draw();
    demo::run();
    writeln!(Serial, "framebuffer: 320x200 ready").ok();
    writeln!(Serial, "keyboard: arrows or WASD move, space changes color").ok();

    let mut reported_timer = false;
    loop {
        if !reported_timer && interrupts::ticks() != 0 {
            writeln!(Serial, "interrupt: timer tick").ok();
            reported_timer = true;
        }
        if let Some(code) = interrupts::key() {
            if code == 0x3b {
                // F1 enters the exception handler for the lab diagnostic.
                unsafe { asm!("ud2", options(noreturn)) };
            }
            if cursor.handle_key(code) {
                writeln!(
                    Serial,
                    "keyboard: x={} y={} color={}",
                    cursor.x, cursor.y, cursor.color
                )
                .ok();
            }
        }
        // The periodic timer also wakes the CPU if input arrives just before HLT.
        idle();
    }
}

fn lab_result<T>(result: Result<T, &'static str>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => {
            #[cfg(smp_performance_lab)]
            smp::performance::stop_logging_suppression();
            writeln!(Serial, "memory: error {error}").ok();
            halt();
        }
    }
}

fn boot_initramfs(memory: &mut memory::Memory) -> Result<(), &'static str> {
    use core::cell::OnceCell;

    static mut ARCHIVE: OnceCell<initramfs::Archive<'static>> = OnceCell::new();
    let parsed = initramfs::Archive::parse(INITRAMFS)?;
    // Only the boot CPU initializes this archive. The index stays alive once mounted.
    let archive = &raw const ARCHIVE;
    let archive: &'static _ = unsafe { &*archive }.get_or_init(|| parsed);
    let init = archive.find("/bin/init")?;
    let pages = memory.available_pages();
    writeln!(Serial, "fs: boot path={} pages={pages}", init.path).ok();
    let task = user::Task::from_elf(memory, init.data)?;
    let outcome = process::run(memory, task, archive)?;
    if memory.available_pages() != pages {
        return Err("initramfs process leaked a page");
    }
    match outcome {
        user::Outcome::Exit {
            status,
            output: Some(value),
        } => {
            writeln!(
                Serial,
                "fs: complete status={status} output={value} pages={pages}"
            )
            .ok();
        }
        user::Outcome::Exit {
            status,
            output: None,
        } => {
            writeln!(
                Serial,
                "fs: complete status={status} output=none pages={pages}"
            )
            .ok();
        }
        user::Outcome::Fault { .. } => {
            writeln!(Serial, "fs: fault cleanup pages={pages}").ok();
            return Err("initramfs process faulted");
        }
    }
    Ok(())
}

fn memory_lab(memory: &mut memory::Memory) -> ! {
    writeln!(
        Serial,
        "memory: pages={} cr3={:#x}",
        memory.available_pages(),
        memory.root()
    )
    .ok();
    lab_result(memory.verify_aliases());
    lab_result(user::verify_isolation(memory));
    while interrupts::ticks() < 2 {
        idle();
    }
    writeln!(Serial, "memory: lab ready").ok();
    loop {
        match interrupts::key() {
            Some(0x3c) => {
                writeln!(
                    Serial,
                    "memory: probing unmapped {:#x}",
                    memory::FAULT_ADDRESS
                )
                .ok();
                lab_result(memory.fault_alias());
                lab_result(Err::<(), _>("unmapped read unexpectedly returned"));
            }
            Some(0x3d) => lab_result(memory_user_fault(memory, user::Fault::SupervisorRead)),
            Some(0x3e) => lab_result(memory_user_fault(memory, user::Fault::ReadOnlyWrite)),
            Some(0x3f) => lab_result(memory_user_fault(memory, user::Fault::NonExecutableJump)),
            _ => idle(),
        }
    }
}

fn recover_user_fault(memory: &mut memory::Memory, fault: user::Fault) -> Result<(), &'static str> {
    let before = memory.available_pages();
    let user::Outcome::Fault { vector, .. } = user::probe_fault(memory, fault)? else {
        return Err("a user fault probe exited normally");
    };
    let after = memory.available_pages();
    if before != after {
        return Err("a faulting user program leaked a page");
    }
    writeln!(
        Serial,
        "user: recovered vector={vector} pages={before}->{after}"
    )
    .ok();
    Ok(())
}

fn memory_user_fault(memory: &mut memory::Memory, fault: user::Fault) -> Result<(), &'static str> {
    recover_user_fault(memory, fault)?;
    user::verify_isolation(memory)?;
    writeln!(Serial, "user: follow-up passed").ok();
    Ok(())
}

fn run_native_programs(
    memory: &mut memory::Memory,
    mut programs: &[u8],
) -> Result<(), &'static str> {
    recover_user_fault(memory, user::Fault::SupervisorRead)?;
    recover_user_fault(memory, user::Fault::InvalidOpcode)?;

    let before = memory.available_pages();
    let mut count = 0;
    while !programs.is_empty() {
        let (size, payload) = programs
            .split_first_chunk::<2>()
            .ok_or("missing native program size")?;
        let size = usize::from(u16::from_le_bytes(*size));
        let (code, remaining) = payload
            .split_at_checked(size)
            .ok_or("truncated native program")?;
        let user::Outcome::Exit { status, output } = user::run_native(memory, code)? else {
            return Err("compiled native program faulted");
        };
        if memory.available_pages() != before {
            return Err("a native program leaked a page");
        }
        match output {
            Some(value) => writeln!(
                Serial,
                "native: case={count} status={status} output={value}"
            ),
            None => writeln!(Serial, "native: case={count} status={status} output=none"),
        }
        .ok();
        count += 1;
        programs = remaining;
    }
    writeln!(Serial, "native: complete cases={count} pages={before}").ok();
    Ok(())
}

fn idle() {
    unsafe { asm!("hlt", options(nomem, nostack)) };
}

fn inb(port: u16) -> u8 {
    let value;
    unsafe { asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack)) };
    value
}

fn outb(port: u16, value: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack)) };
}

fn halt() -> ! {
    unsafe { asm!("cli", "2:", "hlt", "jmp 2b", options(noreturn)) }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    #[cfg(smp_performance_lab)]
    smp::performance::stop_logging_suppression();
    writeln!(Serial, "kernel panic: {info}").ok();
    halt();
}
