use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt::Write;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::initramfs::Archive;
use crate::memory::{read_cr3, Memory, PAGE_SIZE};
use crate::user::{self, Outcome, RemoteContext, RemoteSlice, Slice, Task};
use crate::{interrupts, Serial};

use super::{
    lapic_eoi, lapic_id, lapic_write, qemu_cpu_count, send_interrupt, start_aps, wait_value, LAPIC,
};

const CONTROL: u64 = 0x6000_0000;
const TARGET: u64 = CONTROL + PAGE_SIZE;
const PEER_STACK: u64 = TARGET + PAGE_SIZE;
const PEER_ENTRY: u64 = 0x4000_5100;
const LVT_TIMER: u64 = LAPIC + 0x320;
const TIMER_INITIAL: u64 = LAPIC + 0x380;
const TIMER_DIVIDE: u64 = LAPIC + 0x3e0;
const TIMER_PERIOD: u32 = 100_000;
const TIMER_MASKED: u32 = (1 << 16) | interrupts::LOCAL_TIMER_VECTOR as u32;
const QUANTUM: u8 = 2;
const SHOOTDOWN_VECTOR: u32 = 0xf3;

struct Job {
    sequence: u32,
    context: RemoteContext,
    kernel_root: u64,
    quantum: u8,
}

struct Reply {
    sequence: u32,
    result: Result<RemoteSlice, &'static str>,
}

struct Mailbox {
    request: UnsafeCell<MaybeUninit<Job>>,
    reply: UnsafeCell<MaybeUninit<Reply>>,
    state: AtomicU32,
}

// BSP writes jobs while idle. AP reads each published job and writes the reply.
// BSP reads that reply before returning the mailbox to idle.
unsafe impl Sync for Mailbox {}

const IDLE: u32 = 0;
const DISPATCHED: u32 = 1;
const STOPPED: u32 = 2;

static MAILBOX: Mailbox = Mailbox {
    request: UnsafeCell::new(MaybeUninit::uninit()),
    reply: UnsafeCell::new(MaybeUninit::uninit()),
    state: AtomicU32::new(IDLE),
};
static SHOOT_ROOT: AtomicU64 = AtomicU64::new(0);
static SHOOT_VA: AtomicU64 = AtomicU64::new(0);
static SHOOT_REQUEST: AtomicU32 = AtomicU32::new(0);
static SHOOT_ACK: AtomicU32 = AtomicU32::new(0);
static AP_MODE: AtomicU32 = AtomicU32::new(0);

pub(crate) struct Scheduler {
    cpus: usize,
    kernel_root: u64,
    sequence: u32,
    pending: Option<u32>,
}

impl Scheduler {
    fn start(
        memory: &mut Memory,
        maximum: usize,
        missing: Option<u32>,
    ) -> Result<Self, &'static str> {
        if core::arch::x86_64::__cpuid(1).edx & (1 << 9) == 0 {
            return Err("local APIC not available");
        }
        let cpus = usize::from(qemu_cpu_count());
        if !(1..=maximum).contains(&cpus) {
            return Err("unsupported CPU count for the selected scheduler");
        }
        memory.smp_map_mmio(LAPIC, 0xfee0_0000)?;
        if lapic_id() != 0 {
            return Err("scheduler lab requires BSP APIC ID 0");
        }
        start_aps(memory.root(), cpus, missing)?;
        interrupts::use_local_timer();
        lapic_write(LAPIC + 0x80, 0);
        lapic_write(LAPIC + 0xf0, 0x1ff);
        Ok(Self {
            cpus,
            kernel_root: memory.root(),
            sequence: 0,
            pending: None,
        })
    }

    pub(crate) fn cpu_count(&self) -> usize {
        self.cpus
    }

    pub(crate) fn kernel_root(&self) -> u64 {
        self.kernel_root
    }

    fn next_sequence(&mut self) -> u32 {
        self.sequence = self
            .sequence
            .checked_add(1)
            .expect("SMP dispatch sequence overflow");
        self.sequence
    }

    pub(crate) fn dispatch_ap(
        &mut self,
        context: RemoteContext,
        quantum: u8,
    ) -> Result<(), &'static str> {
        if self.cpus != 2 || self.pending.is_some() || MAILBOX.state.load(Ordering::Acquire) != IDLE
        {
            return Err("scheduler AP is unavailable");
        }
        if context.root() == self.kernel_root {
            return Err("scheduler AP task must use a user root");
        }
        let sequence = self.next_sequence();
        let job = Job {
            sequence,
            context,
            kernel_root: self.kernel_root,
            quantum,
        };
        unsafe { (*MAILBOX.request.get()).write(job) };
        self.pending = Some(sequence);
        MAILBOX.state.store(DISPATCHED, Ordering::Release);
        Ok(())
    }

    pub(crate) fn run_local(
        &self,
        context: RemoteContext,
        quantum: u8,
    ) -> Result<RemoteSlice, &'static str> {
        execute(context, self.kernel_root, quantum)
    }

    pub(crate) fn collect_ap(&mut self) -> Result<RemoteSlice, &'static str> {
        let sequence = self.pending.ok_or("no task was dispatched to AP")?;
        wait_value(&MAILBOX.state, STOPPED, "scheduler AP task did not stop")?;
        if unsafe { (*MAILBOX.reply.get()).assume_init_ref().sequence } != sequence {
            return Err("scheduler AP returned the wrong dispatch sequence");
        }
        let reply = unsafe { (*MAILBOX.reply.get()).assume_init_read() };
        self.pending = None;
        MAILBOX.state.store(IDLE, Ordering::Release);
        reply.result
    }
}

pub(super) fn ap_loop() -> ! {
    loop {
        match AP_MODE.load(Ordering::Acquire) {
            1 => super::concurrent::ap_loop(),
            2 => crate::process::concurrent_ap(lapic_id() as usize),
            _ => {}
        }
        if lapic_id() != 1 {
            core::hint::spin_loop();
            continue;
        }
        if super::shootdown::run_ap_command() {
            continue;
        }
        if MAILBOX.state.load(Ordering::Acquire) != DISPATCHED {
            core::hint::spin_loop();
            continue;
        }
        let Job {
            sequence,
            context,
            kernel_root,
            quantum,
        } = unsafe { (*MAILBOX.request.get()).assume_init_read() };
        let result = execute(context, kernel_root, quantum);
        unsafe { (*MAILBOX.reply.get()).write(Reply { sequence, result }) };
        MAILBOX.state.store(STOPPED, Ordering::Release);
    }
}

pub(crate) fn execute(
    context: RemoteContext,
    root: u64,
    quantum: u8,
) -> Result<RemoteSlice, &'static str> {
    disarm_timer()?;
    if quantum != 0 {
        lapic_write(TIMER_DIVIDE, 0x3);
        lapic_write(
            LVT_TIMER,
            (1 << 17) | u32::from(interrupts::LOCAL_TIMER_VECTOR),
        );
        lapic_write(TIMER_INITIAL, TIMER_PERIOD);
    }
    let result = unsafe { user::run_remote(context, root, quantum) };
    disarm_timer()?;
    result
}

fn disarm_timer() -> Result<(), &'static str> {
    lapic_write(LVT_TIMER, TIMER_MASKED);
    lapic_write(TIMER_INITIAL, 0);
    let vector = u64::from(interrupts::LOCAL_TIMER_VECTOR);
    let irr = (LAPIC + 0x200 + (vector / 32) * 16) as *const u32;
    let pending = 1 << (vector % 32);
    // A previously latched timer interrupt can outlive the LVT mask. Drain
    // it on the kernel stack before a different task gets a fresh time slice.
    for _ in 0..1024 {
        if unsafe { irr.read_volatile() } & pending == 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("scheduler local timer did not drain")
}

pub(crate) fn on_shootdown_ipi() {
    let sequence = SHOOT_REQUEST.load(Ordering::Acquire);
    let root = SHOOT_ROOT.load(Ordering::Relaxed);
    let address = SHOOT_VA.load(Ordering::Relaxed);
    if sequence != 0 && read_cr3() == root {
        unsafe { asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags)) };
        SHOOT_ACK.store(sequence, Ordering::Release);
    }
    lapic_eoi();
}

pub(crate) fn run_scheduler_lab(
    mut memory: Memory,
    initramfs: &'static [u8],
) -> Result<(), &'static str> {
    let archive = alloc::boxed::Box::leak(alloc::boxed::Box::new(Archive::parse(initramfs)?));
    let mode = match archive.find("/etc/smp-scheduler-mode") {
        Ok(file) => file.data,
        Err("initramfs file not found") if cfg!(smp_balanced_default) => b"balanced-process",
        Err("initramfs file not found") if cfg!(smp_concurrent_default) => b"concurrent-process",
        Err("initramfs file not found") => b"process",
        Err(error) => return Err(error),
    };
    let balanced = mode == b"balanced-process";
    let missing = if balanced {
        match archive.find("/etc/smp-test-missing-ap") {
            Ok(file) if file.data == b"3" => Some(3),
            Ok(_) => return Err("invalid startup test CPU"),
            Err("initramfs file not found") => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let mut scheduler = Scheduler::start(
        &mut memory,
        if balanced { super::MAX_CPUS } else { 2 },
        missing,
    )?;
    if balanced {
        for cpu in 0..scheduler.cpus {
            let stack = super::checked_boot_stack(cpu)?;
            let entry = user::checked_entry_stack(cpu)?;
            writeln!(
                Serial,
                "smp-scale: online cpu={cpu} apic={cpu} stack={stack:#x} entry={entry:#x}"
            )
            .ok();
        }
    }
    #[cfg(smp_performance_lab)]
    if balanced || matches!(mode, b"process" | b"concurrent-process") {
        super::performance::configure(archive, scheduler.cpus, balanced)?;
        // Keep the benchmark's historical allocator semantics while the
        // per-CPU cache is measured by the dedicated SMP lab.
        memory.smp_set_frame_cache_enabled(false);
    }
    let before = memory.available_pages();
    let concurrent = mode.starts_with(b"concurrent");
    match mode {
        b"concurrent" | b"concurrent-gate" | b"concurrent-migrate" | b"concurrent-stress" => {
            memory = super::concurrent::run_lab(memory, archive, &scheduler, mode)?;
        }
        b"concurrent-shootdown" => super::shootdown::run_lab(&mut memory, archive, &mut scheduler)?,
        b"concurrent-process" | b"balanced-process" => {
            let policy = if balanced {
                Some(crate::process::ReadyPolicy::from_archive(archive)?)
            } else {
                None
            };
            let init = load_task(&mut memory, archive, "/bin/init")?;
            AP_MODE.store(2, Ordering::Release);
            let (returned, result) =
                crate::process::run_concurrent(memory, init, archive, &scheduler, policy);
            memory = returned;
            if !matches!(result?, Outcome::Exit { status: 0, .. }) {
                return Err("concurrent init failed");
            }
        }
        b"pinned" => execution_lab(&mut memory, archive, &mut scheduler, false)?,
        b"migrate" => execution_lab(&mut memory, archive, &mut scheduler, true)?,
        b"shootdown" | b"shootdown-delayed" | b"shootdown-timeout" => {
            shootdown_lab(
                &mut memory,
                archive,
                &mut scheduler,
                mode == b"shootdown-delayed",
                mode == b"shootdown-timeout",
            )?;
        }
        b"process" => {
            let init = load_task(&mut memory, archive, "/bin/init")?;
            if !matches!(
                crate::process::run_smp(&mut memory, init, archive, &mut scheduler)?,
                Outcome::Exit { status: 0, .. }
            ) {
                return Err("SMP init failed");
            }
        }
        _ => return Err("unknown SMP scheduler mode"),
    }
    let after = memory.available_pages();
    if before != after {
        return Err("SMP scheduler leaked physical pages");
    }
    #[cfg(smp_performance_lab)]
    super::performance::finish()?;
    if balanced {
        let online = super::online_mask();
        let stopped = crate::process::stopped_cpus();
        writeln!(Serial, "smp-scale: complete cpus={} online-mask={online:#x} stopped-mask={stopped:#x} pages-before={before} pages-after={after}", scheduler.cpus).ok();
        return Ok(());
    }
    writeln!(
        Serial,
        "{}: complete cpus={} pages-before={before} pages-after={after}",
        if concurrent {
            "smp-concurrent"
        } else {
            "smp-sched"
        },
        scheduler.cpus
    )
    .ok();
    Ok(())
}

pub(super) fn activate_concurrent() {
    AP_MODE.store(1, Ordering::Release);
}

pub(super) fn load_task(
    memory: &mut Memory,
    archive: &Archive<'static>,
    path: &str,
) -> Result<Task, &'static str> {
    Task::from_elf(memory, archive.find(path)?.data)
}

fn execution_lab(
    memory: &mut Memory,
    archive: &Archive<'static>,
    scheduler: &mut Scheduler,
    migrate: bool,
) -> Result<(), &'static str> {
    if migrate && scheduler.cpus != 2 {
        return Err("migration requires two CPUs");
    }
    let left = load_task(memory, archive, "/bin/left")?;
    let right = match load_task(memory, archive, "/bin/right") {
        Ok(task) => task,
        Err(error) => {
            left.release(memory);
            return Err(error);
        }
    };
    let mut tasks = [Some(left), Some(right)];
    let result = (|| {
        let control = unsafe {
            memory.smp_map_shared_control_page(
                tasks[0].as_ref().unwrap().user_root(),
                tasks[1].as_ref().unwrap().user_root(),
                CONTROL,
            )?
        };
        unsafe { control.cast::<AtomicU32>().as_ref().unwrap() }
            .store((scheduler.cpus == 2).into(), Ordering::Release);
        let mut cpu_for = [0, scheduler.cpus - 1];
        let mut moved = 0;
        let deadline = interrupts::ticks() + 1_000;
        let mut dispatch = 0;
        while tasks.iter().any(Option::is_some) {
            if interrupts::ticks() >= deadline {
                return Err("SMP execution lab timed out");
            }
            let mut selected = [None; 2];
            for (index, task) in tasks.iter().enumerate() {
                if task.is_some() && selected[cpu_for[index]].is_none() {
                    selected[cpu_for[index]] = Some((index, dispatch + 1));
                    dispatch += 1;
                }
            }
            for (cpu, job) in selected.iter().enumerate() {
                if let Some((index, sequence)) = job {
                    log_dispatch(
                        *index,
                        cpu,
                        *sequence,
                        tasks[*index].as_ref().unwrap().root(),
                    );
                }
            }
            if let Some((index, _)) = selected[1] {
                scheduler.dispatch_ap(tasks[index].as_ref().unwrap().remote_context(), QUANTUM)?;
            }
            let local = selected[0].map(|(index, _)| {
                scheduler.run_local(tasks[index].as_ref().unwrap().remote_context(), QUANTUM)
            });
            let remote = selected[1].map(|_| collect_or_halt(scheduler));
            let mut migrate_now = false;
            for (cpu, (job, result)) in selected
                .into_iter()
                .zip([local, remote.map(Ok)])
                .enumerate()
            {
                let Some(((index, sequence), slice)) = job.zip(result) else {
                    continue;
                };
                let slice = slice?;
                let preempted = slice.is_preempted();
                log_stop(index, cpu, sequence, &slice);
                let task = tasks[index].as_mut().unwrap();
                match task.complete_remote(memory, slice, false) {
                    Some(Slice::Stopped(Outcome::Exit { status: 0, output }))
                        if output == Some(36_000_000 + index as i64) =>
                    {
                        writeln!(
                            Serial,
                            "smp-sched: exit task={} checksum={}",
                            task_name(index),
                            output.unwrap()
                        )
                        .ok();
                        tasks[index].take().unwrap().release(memory);
                    }
                    Some(Slice::Stopped(_)) => return Err("SMP worker did not preserve its state"),
                    Some(Slice::SetTls(base)) => {
                        let result = task.set_tls(memory, base);
                        task.return_syscall(result);
                    }
                    Some(Slice::Preempted { .. }) | None => {}
                    _ => return Err("unexpected SMP fixture syscall"),
                }
                migrate_now |= index == 0 && preempted;
            }
            if migrate && migrate_now && moved < 2 {
                cpu_for.swap(0, 1);
                moved += 1;
            }
        }
        if migrate && moved != 2 {
            return Err("SMP fixture did not complete both migrations");
        }
        Ok(())
    })();
    for task in tasks.into_iter().flatten() {
        task.release(memory);
    }
    result
}

fn collect_or_halt(scheduler: &mut Scheduler) -> RemoteSlice {
    scheduler.collect_ap().unwrap_or_else(|error| {
        writeln!(Serial, "smp-sched: error {error}").ok();
        crate::halt()
    })
}

fn task_name(index: usize) -> &'static str {
    ["left", "right"][index]
}

fn log_dispatch(index: usize, cpu: usize, sequence: u32, root: u64) {
    writeln!(
        Serial,
        "smp-sched: dispatch task={} cpu={cpu} seq={sequence} root={root:#x}",
        task_name(index)
    )
    .ok();
}

fn log_stop(index: usize, cpu: usize, sequence: u32, slice: &RemoteSlice) {
    let reason = if slice.is_preempted() {
        "preempted"
    } else {
        "trap"
    };
    writeln!(Serial,
        "smp-sched: stop task={} cpu={cpu} seq={sequence} reason={reason} rip={:#x} stack={:#x} cs={:#x} ticks={}",
        task_name(index), slice.rip(), slice.entry_stack(), slice.entry_cs(), slice.ticks()
    ).ok();
}

fn shootdown_lab(
    memory: &mut Memory,
    archive: &Archive<'static>,
    scheduler: &mut Scheduler,
    delayed: bool,
    timeout: bool,
) -> Result<(), &'static str> {
    let mut task = load_task(memory, archive, "/bin/shootdown")?;
    let (phase, root, mut peer) = match (|| {
        memory.map_user_page(task.user_root(), CONTROL, true, false)?;
        let target = memory.map_user_page(task.user_root(), TARGET, false, false)?;
        unsafe { target.write(0x5a) };
        memory.map_user_page(task.user_root(), PEER_STACK, true, false)?;
        let phase = unsafe { memory.smp_control_word(task.user_root(), CONTROL)? };
        let peer = task
            .thread(memory, PEER_ENTRY, PEER_STACK + PAGE_SIZE, CONTROL)
            .map_err(|_| "failed to create shootdown peer")?;
        Ok((phase, task.root(), peer))
    })() {
        Ok(value) => value,
        Err(error) => {
            task.release(memory);
            return Err(error);
        }
    };
    if let Err(error) = scheduler.dispatch_ap(task.remote_context(), 0) {
        peer.release(memory);
        task.release(memory);
        return Err(error);
    }
    let outcome = (|| {
        let phase = unsafe { &*phase };
        let deadline = interrupts::ticks() + 200;
        while phase.load(Ordering::Acquire) != 1 {
            if MAILBOX.state.load(Ordering::Acquire) == STOPPED || interrupts::ticks() >= deadline {
                return Err("AP did not warm the user mapping");
            }
            core::hint::spin_loop();
        }
        let frame = memory
            .user_frame(task.user_root(), TARGET)
            .ok_or("shootdown page is missing")?;
        writeln!(
            Serial,
            "smp-sched: shootdown warm cpu=1 root={root:#x} va={TARGET:#x} frame={frame:#x}"
        )
        .ok();
        let peer_slice = scheduler.run_local(peer.remote_context(), 0)?;
        if peer_slice.entry_cs() & 3 != 3
            || peer.root() != root
            || peer.complete_remote(memory, peer_slice, false).is_some()
        {
            return Err("shared-root peer did not report from user mode");
        }
        writeln!(Serial, "smp-sched: shootdown peer cpu=0 root={root:#x}").ok();
        if timeout {
            let pending = scheduler.pending.ok_or("missing AP dispatch")?;
            if !matches!(
                scheduler.collect_ap(),
                Err("scheduler AP task did not stop")
            ) || scheduler.pending != Some(pending)
                || MAILBOX.state.load(Ordering::Acquire) != DISPATCHED
                || scheduler
                    .dispatch_ap(peer.remote_context(), QUANTUM)
                    .is_ok()
                || memory.user_frame(task.user_root(), TARGET) != Some(frame)
            {
                return Err("stop timeout did not retain the active dispatch");
            }
            let allocated = memory.smp_allocate_page()?;
            if allocated == root || allocated == frame {
                return Err("stop timeout released an active task page");
            }
            writeln!(Serial, "smp-sched: stop timeout cpu=1 seq={pending} root={root:#x} frame={frame:#x} allocated={allocated:#x}").ok();
            memory.smp_release_frame(allocated);
        }
        let detached = unsafe { memory.smp_detach_user_page(task.user_root(), TARGET)? };
        assert_eq!(detached.physical_address(), frame);
        assert_eq!(detached.address(), TARGET);
        let sequence = scheduler.next_sequence();
        writeln!(Serial, "smp-sched: shootdown revoke root={root:#x} va={TARGET:#x} frame={frame:#x} seq={sequence}").ok();
        SHOOT_ROOT.store(root, Ordering::Relaxed);
        SHOOT_VA.store(TARGET, Ordering::Relaxed);
        SHOOT_REQUEST.store(sequence, Ordering::Release);
        if timeout {
            // Inject the previous acknowledgement where the BSP consumes it.
            // No interrupt has run for this request, so the frame must stay held.
            let previous = sequence - 1;
            SHOOT_ACK.store(previous, Ordering::Release);
            if wait_for_shoot_ack(sequence).is_ok() {
                return Err("shootdown accepted an acknowledgement before issuing the IPI");
            }
            let allocated = memory.smp_allocate_page()?;
            if allocated == frame {
                return Err("shootdown timeout freed the detached frame");
            }
            writeln!(Serial, "smp-sched: shootdown timeout seq={sequence} stale={previous} frame={frame:#x} allocated={allocated:#x}").ok();
            memory.smp_release_frame(allocated);
        }
        if delayed {
            let allocated = memory.smp_allocate_page()?;
            if allocated == frame {
                return Err("detached frame was released before shootdown");
            }
            writeln!(Serial, "smp-sched: shootdown held seq={sequence} frame={frame:#x} allocated={allocated:#x}").ok();
            let deadline = interrupts::ticks() + 800;
            while interrupts::key() != Some(0x1e) {
                if interrupts::ticks() >= deadline {
                    return Err("waiting for shootdown release key timed out");
                }
                core::hint::spin_loop();
            }
            memory.smp_release_frame(allocated);
        }
        send_interrupt(1, SHOOTDOWN_VECTOR)?;
        wait_for_shoot_ack(sequence)?;
        SHOOT_REQUEST.store(0, Ordering::Release);
        writeln!(
            Serial,
            "smp-sched: shootdown ack cpu=1 seq={sequence} root={root:#x}"
        )
        .ok();
        unsafe { memory.smp_release_detached_page(detached) };
        let recycled = memory.smp_allocate_page()?;
        if recycled != frame {
            return Err("shootdown did not release the expected frame");
        }
        writeln!(
            Serial,
            "smp-sched: shootdown reclaimed seq={sequence} frame={frame:#x}"
        )
        .ok();
        memory.smp_release_frame(recycled);
        phase.store(2, Ordering::Release);
        Ok(())
    })();
    if let Err(error) = outcome {
        // AP may still hold the task's root or a detached frame.
        writeln!(Serial, "smp-sched: error {error}").ok();
        crate::halt();
    }
    let dispatch = scheduler.pending.expect("shootdown AP dispatch");
    let stopped = collect_or_halt(scheduler);
    let result = task.complete_remote(memory, stopped, false);
    task.release(memory);
    if !matches!(
        result,
        Some(Slice::Stopped(Outcome::Fault {
            vector: 14,
            error: 4,
            cr2: Some(TARGET),
            ..
        }))
    ) {
        peer.release(memory);
        return Err("AP did not fault on the revoked user page");
    }
    writeln!(
        Serial,
        "smp-sched: shootdown fault cpu=1 seq={dispatch} root={root:#x} vector=14 cr2={TARGET:#x} error=0x4"
    )
    .ok();
    let outcome = loop {
        let slice = match scheduler.run_local(peer.remote_context(), QUANTUM) {
            Ok(slice) => slice,
            Err(error) => {
                writeln!(Serial, "smp-sched: error {error}").ok();
                crate::halt();
            }
        };
        match peer.complete_remote(memory, slice, false) {
            Some(Slice::Stopped(outcome)) => break Ok(outcome),
            Some(Slice::Preempted { .. }) | None => {}
            _ => break Err("unexpected SMP survivor syscall"),
        }
    };
    peer.release(memory);
    if outcome?
        != (Outcome::Exit {
            status: 0,
            output: Some(54321),
        })
    {
        return Err("survivor failed after remote shootdown");
    }
    Ok(())
}

fn wait_for_shoot_ack(sequence: u32) -> Result<(), &'static str> {
    wait_value(&SHOOT_ACK, sequence, "AP shootdown timed out")
}
