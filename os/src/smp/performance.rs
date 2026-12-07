//! Instrumentation for ordinary-process benchmarks. Only the clock IPI runs
//! in interrupt context, and it uses atomics without taking a lock.
use alloc::vec::Vec;
use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::{initramfs::Archive, interrupts, spin::SpinLock, Serial};

use super::{lapic_eoi, lapic_id, send_interrupt, MAX_CPUS};

pub(crate) const CLOCK_VECTOR: u32 = 0xf6;
const CLOCK_SAMPLES: usize = 32;
const EVENTS_PER_CPU: usize = 2048;
static ENABLED: AtomicBool = AtomicBool::new(false);
static SCALING: AtomicBool = AtomicBool::new(false);
static TRACE: AtomicBool = AtomicBool::new(false);
static SCOPED_HOLD: AtomicBool = AtomicBool::new(false);
static SUSTAINED_HOLD: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static CLOCK_REPLIES: [ClockReply; MAX_CPUS] = [const {
    ClockReply {
        ack: AtomicU32::new(0),
        tsc: AtomicU64::new(0),
    }
}; MAX_CPUS];
static EVENTS: [SpinLock<Vec<Event>>; MAX_CPUS] = [const { SpinLock::new(Vec::new()) }; MAX_CPUS];
static OVERFLOW: AtomicBool = AtomicBool::new(false);
static CPUS: AtomicU32 = AtomicU32::new(0);
static MEASUREMENT: SpinLock<Measurement> = SpinLock::new(Measurement {
    start: None,
    end: None,
    units: 0,
    checksum: 0,
    clocks: [[[Clock::EMPTY; CLOCK_SAMPLES]; MAX_CPUS - 1]; 2],
});
static WAIT_EPISODES: AtomicU64 = AtomicU64::new(0);
static RECHECKS: AtomicU64 = AtomicU64::new(0);
static LOCK_WAIT: AtomicU64 = AtomicU64::new(0);
static LOCK_HOLD: AtomicU64 = AtomicU64::new(0);
static ATA_LOCK_HOLD: AtomicU64 = AtomicU64::new(0);
static FAULT_LOCK_HOLD: AtomicU64 = AtomicU64::new(0);
static FIRST_SWAP_ATA_HOLD: AtomicU64 = AtomicU64::new(0);
static FIRST_SWAP_FAULT_HOLD: AtomicU64 = AtomicU64::new(0);
static FIRST_SWAP_COUNT: AtomicU64 = AtomicU64::new(0);
static ROOT_WAIT: AtomicU64 = AtomicU64::new(0);
static IPIS: AtomicU64 = AtomicU64::new(0);
static RECLAIMS: AtomicU64 = AtomicU64::new(0);
static SWAPS: AtomicU64 = AtomicU64::new(0);
static MIGRATIONS: AtomicU64 = AtomicU64::new(0);
static READY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct ClockReply {
    ack: AtomicU32,
    tsc: AtomicU64,
}

#[derive(Clone, Copy)]
struct Stamp {
    tsc: u64,
    tick: u64,
}

impl Stamp {
    fn read() -> Self {
        Self {
            tsc: timestamp(),
            tick: interrupts::ticks(),
        }
    }
}

#[derive(Clone, Copy)]
struct Clock {
    before: u64,
    remote: u64,
    after: u64,
}

impl Clock {
    const EMPTY: Self = Self {
        before: 0,
        remote: 0,
        after: 0,
    };
}

struct Measurement {
    start: Option<Stamp>,
    end: Option<Stamp>,
    units: u64,
    checksum: u64,
    clocks: [[[Clock; CLOCK_SAMPLES]; MAX_CPUS - 1]; 2],
}

struct Event {
    stamp: Stamp,
    kind: &'static str,
    pid: u64,
    id: u64,
    value: u64,
}

pub(crate) fn configure(
    archive: &Archive<'_>,
    cpus: usize,
    scaling: bool,
) -> Result<(), &'static str> {
    let file = match archive.find("/etc/smp-performance") {
        Ok(file) => file,
        Err("initramfs file not found") => return Ok(()),
        Err(error) => return Err(error),
    };
    match file.data {
        b"timed" => {}
        b"timed-hold" => SCOPED_HOLD.store(true, Ordering::Relaxed),
        b"timed-hold-sustained" => {
            SCOPED_HOLD.store(true, Ordering::Relaxed);
            SUSTAINED_HOLD.store(true, Ordering::Relaxed);
        }
        b"trace" => {
            for events in &EVENTS[..cpus] {
                events.lock().reserve_exact(EVENTS_PER_CPU);
            }
            SCOPED_HOLD.store(true, Ordering::Relaxed);
            TRACE.store(true, Ordering::Relaxed);
        }
        _ => return Err("invalid SMP performance mode"),
    }
    SCALING.store(scaling, Ordering::Relaxed);
    CPUS.store(cpus as u32, Ordering::Relaxed);
    ENABLED.store(true, Ordering::Release);
    Ok(())
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

pub(crate) fn running() -> bool {
    RUNNING.load(Ordering::Acquire)
}

pub(crate) fn stop_logging_suppression() {
    RUNNING.store(false, Ordering::Release);
}

pub(crate) fn timestamp() -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        asm!("lfence", "rdtsc", "lfence", out("eax") low, out("edx") high,
             options(nostack, preserves_flags))
    };
    (u64::from(high) << 32) | u64::from(low)
}

pub(crate) fn trace_timestamp() -> Option<u64> {
    (TRACE.load(Ordering::Relaxed) && running()).then(timestamp)
}

pub(crate) fn trace_elapsed(kind: &'static str, pid: u64, id: u64, start: Option<u64>) {
    if let Some(start) = start {
        event(kind, pid, id, timestamp().saturating_sub(start));
    }
}

fn sample_clock(cpu: usize, samples: &mut [Clock; CLOCK_SAMPLES]) -> Result<(), &'static str> {
    let reply = &CLOCK_REPLIES[cpu];
    for sample in samples {
        let expected = reply.ack.load(Ordering::Relaxed) + 1;
        let before = timestamp();
        send_interrupt(cpu as u32, CLOCK_VECTOR)?;
        let deadline = interrupts::ticks() + 20;
        while reply.ack.load(Ordering::Acquire) != expected {
            if interrupts::ticks() >= deadline {
                writeln!(Serial, "smp-perf: clock timeout cpu={cpu}").ok();
                return Err("benchmark clock IPI timed out");
            }
            core::hint::spin_loop();
        }
        let after = timestamp();
        *sample = Clock {
            before,
            remote: reply.tsc.load(Ordering::Relaxed),
            after,
        };
    }
    Ok(())
}

fn sample_clocks(samples: &mut [[Clock; CLOCK_SAMPLES]; MAX_CPUS - 1]) -> Result<(), &'static str> {
    let ap_count = CPUS.load(Ordering::Relaxed) as usize - 1;
    for (index, clock) in samples[..ap_count].iter_mut().enumerate() {
        sample_clock(index + 1, clock)?;
    }
    Ok(())
}

pub(crate) fn on_clock_ipi() {
    let reply = &CLOCK_REPLIES[lapic_id() as usize];
    reply.tsc.store(timestamp(), Ordering::Relaxed);
    reply.ack.fetch_add(1, Ordering::Release);
    lapic_eoi();
}

pub(crate) fn marker(phase: u64, units: u64, checksum: u64) -> Result<(), &'static str> {
    let mut measurement = MEASUREMENT.lock();
    match phase {
        0 if measurement.start.is_none() => {
            sample_clocks(&mut measurement.clocks[0])?;
            RUNNING.store(true, Ordering::Release);
            measurement.start = Some(Stamp::read());
        }
        1 if running() && units > 0 => {
            measurement.end = Some(Stamp::read());
            stop_logging_suppression();
            measurement.units = units;
            measurement.checksum = checksum;
            sample_clocks(&mut measurement.clocks[1])?;
        }
        _ => return Err("invalid benchmark measurement marker"),
    }
    Ok(())
}

pub(crate) fn event(kind: &'static str, pid: u64, id: u64, value: u64) {
    if !TRACE.load(Ordering::Relaxed) || !running() {
        return;
    }
    let stamp = Stamp::read();
    let mut events = EVENTS[lapic_id() as usize].lock();
    if events.len() == EVENTS_PER_CPU {
        OVERFLOW.store(true, Ordering::Relaxed);
    } else {
        events.push(Event {
            stamp,
            kind,
            pid,
            id,
            value,
        });
    }
}

pub(crate) fn lock_duration(kind: &'static str, start: Option<u64>, record: bool) {
    if let Some(start) = start.filter(|_| running()) {
        let duration = timestamp().saturating_sub(start);
        let total = if kind == "lock" {
            &LOCK_WAIT
        } else {
            &LOCK_HOLD
        };
        total.fetch_add(duration, Ordering::Relaxed);
        if record {
            event(kind, 0, 0, duration);
        }
    }
}

fn hold_timestamp() -> Option<u64> {
    (SCOPED_HOLD.load(Ordering::Relaxed) && running()).then(timestamp)
}

pub(crate) struct RuntimeHold {
    start: Option<u64>,
    total: &'static AtomicU64,
}

impl RuntimeHold {
    pub(crate) fn disk() -> Self {
        Self {
            start: hold_timestamp(),
            total: &ATA_LOCK_HOLD,
        }
    }

    pub(crate) fn fault(is_page_fault: bool) -> Self {
        Self {
            start: if is_page_fault {
                hold_timestamp()
            } else {
                None
            },
            total: &FAULT_LOCK_HOLD,
        }
    }
}

impl Drop for RuntimeHold {
    fn drop(&mut self) {
        if let Some(start) = self.start.filter(|_| running()) {
            let elapsed = timestamp().saturating_sub(start);
            let previous = self.total.fetch_add(elapsed, Ordering::Relaxed);
            if SUSTAINED_HOLD.load(Ordering::Relaxed)
                && core::ptr::eq(self.total, &ATA_LOCK_HOLD)
                && FIRST_SWAP_COUNT.load(Ordering::Relaxed) == 0
            {
                let swaps = SWAPS.load(Ordering::Relaxed);
                if swaps != 0 {
                    // RUNTIME is still held, so both cumulative totals use the same boundary.
                    FIRST_SWAP_ATA_HOLD.store(previous + elapsed, Ordering::Relaxed);
                    FIRST_SWAP_FAULT_HOLD
                        .store(FAULT_LOCK_HOLD.load(Ordering::Relaxed), Ordering::Relaxed);
                    FIRST_SWAP_COUNT.store(swaps, Ordering::Relaxed);
                }
            }
        }
    }
}

pub(crate) fn root_wait(pid: u64, rechecks: u64, start: Option<u64>) {
    if running() && rechecks != 0 {
        WAIT_EPISODES.fetch_add(1, Ordering::Relaxed);
        RECHECKS.fetch_add(rechecks, Ordering::Relaxed);
        if let Some(start) = start {
            let duration = timestamp().saturating_sub(start);
            ROOT_WAIT.fetch_add(duration, Ordering::Relaxed);
            event("root-wait", pid, rechecks, duration);
        }
    }
}

pub(crate) fn ipi(target: u32, vector: u32) {
    if running() {
        IPIS.fetch_add(1, Ordering::Relaxed);
        event("ipi", 0, u64::from(target), u64::from(vector));
    }
}

pub(crate) fn migration(pid: u64, sequence: u64, source: usize, target: usize) {
    if running() && SCALING.load(Ordering::Relaxed) {
        debug_assert_eq!(lapic_id() as usize, target);
        MIGRATIONS.fetch_add(1, Ordering::Relaxed);
        event("migrate", pid, sequence, source as u64);
    }
}

pub(crate) fn swapped(pid: u64, ticket: u64) {
    if running() {
        SWAPS.fetch_add(1, Ordering::Relaxed);
        event("swap", pid, ticket, 0);
    }
}

pub(crate) fn ready(pid: u64, ticket: u64) -> u64 {
    if !TRACE.load(Ordering::Relaxed) || !running() {
        return 0;
    }
    let sequence = READY_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
    event("ready", pid, ticket, sequence);
    sequence
}

pub(crate) fn reclaimed() {
    if running() {
        RECLAIMS.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn finish() -> Result<(), &'static str> {
    if !enabled() {
        return Ok(());
    }
    stop_logging_suppression();
    if OVERFLOW.load(Ordering::Relaxed) {
        writeln!(Serial, "smp-perf: error trace overflow").ok();
        return Err("benchmark trace overflow");
    }
    let measurement = MEASUREMENT.lock();
    let start = measurement.start.ok_or("benchmark never started")?;
    let end = measurement.end.ok_or("benchmark never completed")?;
    let cycles = end
        .tsc
        .checked_sub(start.tsc)
        .filter(|cycles| *cycles > 0)
        .ok_or("benchmark clock ran backwards")?;
    let ticks = end.tick - start.tick;
    let read = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
    writeln!(
        Serial,
        "smp-perf: result units={} checksum={} cycles={cycles} ticks={ticks} waits={} rechecks={} lock-wait={} lock-hold={} root-wait={} ipis={} reclaims={} swaps={}",
        measurement.units, measurement.checksum, read(&WAIT_EPISODES), read(&RECHECKS),
        read(&LOCK_WAIT), read(&LOCK_HOLD), read(&ROOT_WAIT), read(&IPIS), read(&RECLAIMS), read(&SWAPS)
    ).ok();
    if SCOPED_HOLD.load(Ordering::Relaxed) {
        writeln!(
            Serial,
            "smp-perf: fault-lock ata={} page-fault={}",
            read(&ATA_LOCK_HOLD),
            read(&FAULT_LOCK_HOLD)
        )
        .ok();
    }
    if SUSTAINED_HOLD.load(Ordering::Relaxed) {
        writeln!(
            Serial,
            "smp-perf: fault-lock-first-swap ata={} page-fault={} swaps={}",
            read(&FIRST_SWAP_ATA_HOLD),
            read(&FIRST_SWAP_FAULT_HOLD),
            read(&FIRST_SWAP_COUNT)
        )
        .ok();
    }
    let cpus = CPUS.load(Ordering::Relaxed) as usize;
    let scaling = SCALING.load(Ordering::Relaxed);
    if scaling {
        writeln!(
            Serial,
            "smp-scale: metrics migrations={}",
            read(&MIGRATIONS)
        )
        .ok();
    }
    for (phase, samples) in ["start", "end"].into_iter().zip(&measurement.clocks) {
        for (index, clock) in samples[..cpus - 1].iter().enumerate() {
            let cpu = index + 1;
            for Clock {
                before,
                remote,
                after,
            } in clock
            {
                if scaling {
                    writeln!(
                        Serial,
                        "smp-perf: clock phase={phase} cpu={cpu} before={before} remote={remote} after={after}"
                    ).ok();
                } else {
                    writeln!(
                        Serial,
                        "smp-perf: clock phase={phase} before={before} remote={remote} after={after}"
                    ).ok();
                }
            }
        }
    }
    for (cpu, events) in EVENTS[..cpus].iter().enumerate() {
        for (seq, event) in events.lock().iter().enumerate() {
            writeln!(
                Serial,
                "smp-perf: event cpu={cpu} seq={} tsc={} tick={} kind={} pid={} id={} value={}",
                seq + 1,
                event.stamp.tsc,
                event.stamp.tick,
                event.kind,
                event.pid,
                event.id,
                event.value
            )
            .ok();
        }
    }
    writeln!(Serial, "smp-perf: complete").ok();
    Ok(())
}
