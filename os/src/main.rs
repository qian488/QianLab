#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::fmt::{self, Write};
use core::panic::PanicInfo;

mod allocator;
mod console;
mod demo;
mod interrupts;
mod memory;
mod screen;
mod user;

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
    "    call {main}",
    main = sym kernel_main,
);

struct Serial;

impl Serial {
    const DATA: u16 = 0x3f8;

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
        for byte in text.bytes() {
            while inb(Self::DATA + 5) & 0x20 == 0 {
                core::hint::spin_loop();
            }
            outb(Self::DATA, byte);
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
    if cfg!(memory_lab) {
        user::init();
    }
    interrupts::enable();

    if cfg!(memory_lab) {
        memory_lab(&mut memory);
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
            writeln!(Serial, "memory: error {error}").ok();
            halt();
        }
    }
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
            Some(0x3d) => lab_result(user::probe_fault(memory, user::Fault::SupervisorRead)),
            Some(0x3e) => lab_result(user::probe_fault(memory, user::Fault::ReadOnlyWrite)),
            Some(0x3f) => lab_result(user::probe_fault(memory, user::Fault::NonExecutableJump)),
            _ => idle(),
        }
    }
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
    writeln!(Serial, "kernel panic: {info}").ok();
    halt();
}
