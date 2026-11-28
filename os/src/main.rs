#![no_std]
#![no_main]

use core::fmt::{self, Write};

use bootloader::{entry_point, BootInfo};
use x86_64::instructions::hlt;
use x86_64::instructions::port::Port;

entry_point!(kernel_main);

/// The first M5 milestone only needs a reliable serial line. QEMU's default
/// emulated COM1 address is 0x3f8, so the same binary can be used by the
/// interactive and smoke-test commands in `os/build.ps1`.
struct SerialPort {
    data: Port<u8>,
    line_status: Port<u8>,
}

impl SerialPort {
    fn new() -> Self {
        // The 16550-compatible UART is configured for 115200 8N1. All port
        // access is isolated here so the rest of the kernel stays safe Rust.
        unsafe {
            let mut interrupt_enable = Port::<u8>::new(0x3f9);
            let mut line_control = Port::<u8>::new(0x3fb);
            let mut fifo_control = Port::<u8>::new(0x3fa);
            let mut modem_control = Port::<u8>::new(0x3fc);
            let mut divisor_low = Port::<u8>::new(0x3f8);
            let mut divisor_high = Port::<u8>::new(0x3f9);

            interrupt_enable.write(0);
            line_control.write(0x80);
            divisor_low.write(1);
            divisor_high.write(0);
            line_control.write(0x03);
            fifo_control.write(0xc7);
            modem_control.write(0x0b);
        }

        Self {
            data: Port::new(0x3f8),
            line_status: Port::new(0x3fd),
        }
    }
}

impl Write for SerialPort {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for byte in text.bytes() {
            // Wait until the transmit holding register can accept a byte. The
            // check keeps the serial output deterministic on slower hosts.
            while unsafe { self.line_status.read() } & 0x20 == 0 {
                core::hint::spin_loop();
            }
            unsafe { self.data.write(byte) };
        }
        Ok(())
    }
}

fn kernel_main(_boot_info: &'static BootInfo) -> ! {
    let mut serial = SerialPort::new();
    writeln!(serial, "Hello OS").expect("serial output must be available");
    writeln!(serial, "qian-kernel-lab: booted").expect("serial output must be available");

    loop {
        hlt();
    }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {
        hlt();
    }
}
