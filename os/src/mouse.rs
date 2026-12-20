//! PS/2 Auxiliary Mouse Driver (i8042 + IRQ 12 -> vector 44).
//!
//! Tracks absolute screen cursor coordinates clamped to 800x600 and button state
//! (`left=1, right=2, middle=4`) atomically for Ring-3 interactive desktop apps.

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering};

use crate::{inb, interrupts, outb, Serial};

const PS2_DATA: u16 = 0x60;
const PS2_STATUS: u16 = 0x64;
const PS2_COMMAND: u16 = 0x64;

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static CYCLE: AtomicU8 = AtomicU8::new(0);
static PKT0: AtomicU8 = AtomicU8::new(0);
static PKT1: AtomicU8 = AtomicU8::new(0);

static MOUSE_X: AtomicI32 = AtomicI32::new(400);
static MOUSE_Y: AtomicI32 = AtomicI32::new(300);
static MOUSE_BUTTONS: AtomicU8 = AtomicU8::new(0);
static PACKETS: AtomicU32 = AtomicU32::new(0);

fn wait_write() {
    for _ in 0..100_000 {
        if inb(PS2_STATUS) & 0x02 == 0 {
            return;
        }
        core::hint::spin_loop();
    }
}

fn wait_read() -> bool {
    for _ in 0..100_000 {
        if inb(PS2_STATUS) & 0x01 != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn mouse_write(byte: u8) {
    wait_write();
    outb(PS2_COMMAND, 0xd4);
    wait_write();
    outb(PS2_DATA, byte);
    if wait_read() {
        let _ = inb(PS2_DATA); // ACK (0xFA)
    }
}

/// Enable i8042 auxiliary PS/2 mouse port and unmask IRQ 12 (vector 44).
pub(crate) fn ensure_init() {
    if INITIALIZED.swap(true, Ordering::AcqRel) {
        return;
    }
    // Enable auxiliary device
    wait_write();
    outb(PS2_COMMAND, 0xa8);

    // Enable IRQ12 (bit 1) in i8042 controller configuration byte
    wait_write();
    outb(PS2_COMMAND, 0x20);
    let status = if wait_read() { inb(PS2_DATA) } else { 0 };
    let new_status = (status | 0x02) & !0x20;
    wait_write();
    outb(PS2_COMMAND, 0x60);
    wait_write();
    outb(PS2_DATA, new_status);

    // Set defaults & enable packet streaming
    mouse_write(0xf6);
    mouse_write(0xf4);

    // Unmask IRQ 12 on slave PIC (+ cascade IRQ 2 on master)
    interrupts::unmask_irq(12);
    writeln!(Serial, "mouse: ps2 irq12 enabled x=400 y=300").ok();
}

/// Handle IRQ 12 (vector 44) PS/2 auxiliary mouse byte.
pub(crate) fn on_irq() {
    let status = inb(PS2_STATUS);
    if status & 0x21 != 0x21 {
        return;
    }
    let byte = inb(PS2_DATA);
    match CYCLE.load(Ordering::Relaxed) {
        0 => {
            // Bit 3 is always set in valid PS/2 packet byte 0
            if byte & 0x08 != 0 {
                PKT0.store(byte, Ordering::Relaxed);
                CYCLE.store(1, Ordering::Relaxed);
            }
        }
        1 => {
            PKT1.store(byte, Ordering::Relaxed);
            CYCLE.store(2, Ordering::Relaxed);
        }
        _ => {
            CYCLE.store(0, Ordering::Relaxed);
            let flags = PKT0.load(Ordering::Relaxed);
            let raw_dx = PKT1.load(Ordering::Relaxed);
            let raw_dy = byte;
            if flags & 0xc0 != 0 {
                // Overflow bits set; discard packet
                return;
            }
            let dx = if flags & 0x10 != 0 {
                i32::from(raw_dx) - 256
            } else {
                i32::from(raw_dx)
            };
            let dy = if flags & 0x20 != 0 {
                i32::from(raw_dy) - 256
            } else {
                i32::from(raw_dy)
            };
            let nx = (MOUSE_X.load(Ordering::Relaxed) + dx).clamp(0, 799);
            let ny = (MOUSE_Y.load(Ordering::Relaxed) - dy).clamp(0, 599);
            MOUSE_X.store(nx, Ordering::Relaxed);
            MOUSE_Y.store(ny, Ordering::Relaxed);
            MOUSE_BUTTONS.store(flags & 0x07, Ordering::Relaxed);
            PACKETS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Pack `(packets_low16 << 48) | (buttons << 32) | (y << 16) | x` for `SYS_MOUSE_STATE` (88).
pub(crate) fn packed_state() -> i64 {
    ensure_init();
    let x = MOUSE_X.load(Ordering::Acquire) as u64 & 0xffff;
    let y = MOUSE_Y.load(Ordering::Acquire) as u64 & 0xffff;
    let btn = u64::from(MOUSE_BUTTONS.load(Ordering::Acquire));
    let pkts = u64::from(PACKETS.load(Ordering::Acquire) & 0x7fff);
    ((pkts << 48) | (btn << 32) | (y << 16) | x) as i64
}
