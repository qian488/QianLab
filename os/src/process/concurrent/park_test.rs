//! Hold the first AP at the final empty check so a real IPI arrives before HLT.

use core::fmt::Write;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use crate::{initramfs::Archive, interrupts, Serial};

use super::fatal;

const TARGET: usize = 1;
const EXPECTED_PID: u64 = 2;
const TIMEOUT_TICKS: u64 = 100;

const DISABLED: u8 = 0;
const ARMED: u8 = 1;
const WINDOW_OPEN: u8 = 2;
const IPI_SENT: u8 = 3;
const ENTERING_HALT: u8 = 4;
const IPI_RECEIVED: u8 = 5;
const RESUMED: u8 = 6;
const DISPATCHED: u8 = 7;

static PHASE: AtomicU8 = AtomicU8::new(DISABLED);
static GENERATION: AtomicU64 = AtomicU64::new(0);

pub(super) fn configure(
    archive: &Archive<'_>,
    cpus: usize,
    affinity: bool,
) -> Result<(), &'static str> {
    match archive.find("/etc/smp-test-park-window") {
        Ok(file) if file.data == b"1" && cpus == 2 && affinity => {
            PHASE.store(ARMED, Ordering::Release);
            Ok(())
        }
        Ok(_) => Err("park window test requires two CPUs and affinity scheduling"),
        Err("initramfs file not found") => Ok(()),
        Err(error) => Err(error),
    }
}

/// Call on the BSP after publishing RUNTIME, before running init.
pub(super) fn await_ap_window() {
    if PHASE.load(Ordering::Acquire) != DISABLED {
        wait_for(WINDOW_OPEN, "AP did not reach the final idle check");
    }
}

/// Call after the last empty check with IF clear and all scheduler locks released.
pub(super) fn before_halt(cpu: usize) -> bool {
    if cpu != TARGET || PHASE.load(Ordering::Acquire) != ARMED {
        return false;
    }
    writeln!(Serial, "smp-locality: park window cpu={cpu}").ok();
    PHASE.store(WINDOW_OPEN, Ordering::Release);
    wait_for(
        IPI_SENT,
        "targeted notification did not reach the park window",
    );
    PHASE.store(ENTERING_HALT, Ordering::Release);
    writeln!(Serial, "smp-locality: park halted cpu={cpu}").ok();
    true
}

/// Publish the fixture's generation after the actual APIC send succeeds.
pub(super) fn after_notify(source: usize, target: usize, pid: u64, generation: u64) {
    if target != TARGET || PHASE.load(Ordering::Acquire) != WINDOW_OPEN {
        return;
    }
    if source != 0 || pid != EXPECTED_PID || generation == 0 {
        fatal("park window notification did not match the first child");
    }
    GENERATION.store(generation, Ordering::Relaxed);
    writeln!(
        Serial,
        "smp-locality: park sent source={source} target={target} pid={pid} generation={generation}"
    )
    .ok();
    PHASE.store(IPI_SENT, Ordering::Release);
}

pub(crate) fn on_ipi(cpu: usize) {
    if cpu == TARGET && PHASE.load(Ordering::Acquire) == ENTERING_HALT {
        PHASE.store(IPI_RECEIVED, Ordering::Release);
    }
}

/// Call on return from the guarded STI/HLT pair.
pub(super) fn after_halt(cpu: usize) {
    if PHASE.load(Ordering::Acquire) != IPI_RECEIVED {
        fatal("park window returned without a reschedule interrupt");
    }
    let generation = GENERATION.load(Ordering::Relaxed);
    writeln!(
        Serial,
        "smp-locality: park resumed cpu={cpu} generation={generation}"
    )
    .ok();
    PHASE.store(RESUMED, Ordering::Release);
}

/// Match the next actual task claim against the generation that woke the AP.
pub(super) fn on_dispatch(cpu: usize, pid: u64, generation: u64) {
    if cpu != TARGET || PHASE.load(Ordering::Acquire) != RESUMED {
        return;
    }
    if pid != EXPECTED_PID || generation != GENERATION.load(Ordering::Relaxed) {
        fatal("park window dispatch did not match the notification");
    }
    writeln!(
        Serial,
        "smp-locality: park dispatched cpu={cpu} pid={pid} generation={generation}"
    )
    .ok();
    PHASE.store(DISPATCHED, Ordering::Release);
}

fn wait_for(phase: u8, error: &'static str) {
    let deadline = interrupts::ticks().saturating_add(TIMEOUT_TICKS);
    while PHASE.load(Ordering::Acquire) != phase {
        if interrupts::ticks() >= deadline {
            fatal(error);
        }
        core::hint::spin_loop();
    }
}
