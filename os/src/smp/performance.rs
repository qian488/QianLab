//! Instrumentation for ordinary-process benchmarks. Only the clock IPI runs
//! in interrupt context, and it uses atomics without taking a lock.
use alloc::vec::Vec;
use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::{initramfs::Archive, interrupts, spin::SpinLock, Serial};

use super::{lapic_eoi, lapic_id, send_interrupt};

pub(crate) const CLOCK_VECTOR: u32 = 0xf6;
const CLOCK_SAMPLES: usize = 32;
const EVENTS_PER_CPU: usize = 1024;
static ENABLED: AtomicBool = AtomicBool::new(false);
static TRACE: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static CLOCK_ACK: AtomicU32 = AtomicU32::new(0);
static CLOCK_TSC: AtomicU64 = AtomicU64::new(0);
static EVENTS: [SpinLock<Vec<Event>>; 2] = [const { SpinLock::new(Vec::new()) }; 2];
static OVERFLOW: AtomicBool = AtomicBool::new(false);
static CPUS: AtomicU32 = AtomicU32::new(0);
static MEASUREMENT: SpinLock<Measurement> = SpinLock::new(Measurement {
    start: None,
    end: None,
    units: 0,
    checksum: 0,
    clocks: [[Clock::EMPTY; CLOCK_SAMPLES]; 2],
});
static WAIT_EPISODES: AtomicU64 = AtomicU64::new(0);
static RECHECKS: AtomicU64 = AtomicU64::new(0);
static LOCK_WAIT: AtomicU64 = AtomicU64::new(0);
static LOCK_HOLD: AtomicU64 = AtomicU64::new(0);
static ROOT_WAIT: AtomicU64 = AtomicU64::new(0);
static IPIS: AtomicU64 = AtomicU64::new(0);
static RECLAIMS: AtomicU64 = AtomicU64::new(0);
static SWAPS: AtomicU64 = AtomicU64::new(0);
static READY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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
    clocks: [[Clock; CLOCK_SAMPLES]; 2],
}

struct Event {
    stamp: Stamp,
    kind: &'static str,
    pid: u64,
    id: u64,
    value: u64,
}

pub(crate) fn configure(archive: &Archive<'_>, cpus: usize) -> Result<(), &'static str> {
    let file = match archive.find("/etc/smp-performance") {
        Ok(file) => file,
        Err("initramfs file not found") => return Ok(()),
        Err(error) => return Err(error),
    };
    match file.data {
        b"timed" => {}
        b"trace" => {
            for events in &EVENTS[..cpus] {
                events.lock().reserve_exact(EVENTS_PER_CPU);
            }
            TRACE.store(true, Ordering::Relaxed);
        }
        _ => return Err("invalid SMP performance mode"),
    }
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

fn sample_clock(samples: &mut [Clock; CLOCK_SAMPLES]) -> Result<(), &'static str> {
    if CPUS.load(Ordering::Relaxed) == 1 {
        return Ok(());
    }
    for sample in samples {
        let expected = CLOCK_ACK.load(Ordering::Relaxed) + 1;
        let before = timestamp();
        send_interrupt(1, CLOCK_VECTOR)?;
        let deadline = interrupts::ticks() + 20;
        while CLOCK_ACK.load(Ordering::Acquire) != expected {
            if interrupts::ticks() >= deadline {
                return Err("benchmark clock IPI timed out");
            }
            core::hint::spin_loop();
        }
        let after = timestamp();
        *sample = Clock {
            before,
            remote: CLOCK_TSC.load(Ordering::Relaxed),
            after,
        };
    }
    Ok(())
}

pub(crate) fn on_clock_ipi() {
    CLOCK_TSC.store(timestamp(), Ordering::Relaxed);
    CLOCK_ACK.fetch_add(1, Ordering::Release);
    lapic_eoi();
}

pub(crate) fn marker(phase: u64, units: u64, checksum: u64) -> Result<(), &'static str> {
    let mut measurement = MEASUREMENT.lock();
    match phase {
        0 if measurement.start.is_none() => {
            sample_clock(&mut measurement.clocks[0])?;
            RUNNING.store(true, Ordering::Release);
            measurement.start = Some(Stamp::read());
        }
        1 if running() && units > 0 => {
            measurement.end = Some(Stamp::read());
            stop_logging_suppression();
            measurement.units = units;
            measurement.checksum = checksum;
            sample_clock(&mut measurement.clocks[1])?;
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
    let cpus = CPUS.load(Ordering::Relaxed) as usize;
    if cpus == 2 {
        for (phase, samples) in ["start", "end"].into_iter().zip(&measurement.clocks) {
            for Clock {
                before,
                remote,
                after,
            } in samples
            {
                writeln!(
                    Serial,
                    "smp-perf: clock phase={phase} before={before} remote={remote} after={after}"
                )
                .ok();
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
