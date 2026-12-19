use core::sync::atomic::{AtomicU64, Ordering};

use crate::{inb, interrupts, outb};

const PIT_HZ: u32 = 1_193_182;
static STOP_AT_TICK: AtomicU64 = AtomicU64::new(0);

pub(crate) fn play_timed(freq: u16, duration_ms: u16) {
    if freq < 20 || duration_ms == 0 {
        stop();
        return;
    }
    let divisor = (PIT_HZ / u32::from(freq)).clamp(1, 0xffff) as u16;
    outb(0x43, 0xb6);
    outb(0x42, (divisor & 0xff) as u8);
    outb(0x42, (divisor >> 8) as u8);
    let gate = inb(0x61);
    if gate & 0x03 != 0x03 {
        outb(0x61, gate | 0x03);
    }
    let ticks = u64::from(duration_ms).div_ceil(10).max(1);
    let deadline = interrupts::ticks().saturating_add(ticks).max(1);
    STOP_AT_TICK.store(deadline, Ordering::Release);
}

pub(crate) fn stop() {
    STOP_AT_TICK.store(0, Ordering::Release);
    let gate = inb(0x61);
    if gate & 0x03 != 0 {
        outb(0x61, gate & !0x03);
    }
}

pub(crate) fn on_tick(now: u64) {
    let deadline = STOP_AT_TICK.load(Ordering::Acquire);
    if deadline != 0 && now >= deadline {
        stop();
    }
}
