use alloc::alloc::{alloc, Layout};
use core::arch::{asm, global_asm, x86_64::__cpuid};
use core::fmt::Write;
use core::ptr::{copy_nonoverlapping, read_volatile, write_volatile};
use core::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};

use crate::interrupts;
use crate::memory::Memory;
use crate::Serial;

#[cfg(smp_scheduler_lab)]
pub(crate) mod address_space;
#[cfg(smp_scheduler_lab)]
mod concurrent;
#[cfg(smp_performance_lab)]
pub(crate) mod performance;
#[cfg(smp_scheduler_lab)]
mod scheduler;
#[cfg(smp_scheduler_lab)]
mod shootdown;
#[cfg(smp_scheduler_lab)]
pub(crate) use crate::spin::SpinLock;
#[cfg(smp_scheduler_lab)]
pub(crate) use scheduler::execute as run_slice;
#[cfg(smp_scheduler_lab)]
pub(crate) use scheduler::on_shootdown_ipi;
#[cfg(smp_scheduler_lab)]
pub(crate) use scheduler::{run_scheduler_lab, Scheduler};
#[cfg(smp_scheduler_lab)]
pub(crate) use shootdown::on_range_ipi;
#[cfg(smp_scheduler_lab)]
pub(crate) use shootdown::{RangeBatch, RangeRequest};

#[cfg(smp_scheduler_lab)]
pub(crate) fn lapic_eoi() {
    lapic_write(LAPIC + 0xb0, 0);
}

#[cfg(smp_scheduler_lab)]
pub(crate) fn notify(cpu: usize) -> Result<(), &'static str> {
    send_interrupt(cpu as u32, 0xf4)
}

#[cfg(smp_scheduler_lab)]
pub(crate) fn idle_when(idle: impl FnOnce() -> bool) {
    unsafe { asm!("cli", options(nostack)) };
    if idle() {
        unsafe { asm!("sti", "hlt", options(nostack)) };
    } else {
        interrupts::enable();
    }
}

const TRAMPOLINE: usize = 0x8000;
const LAPIC: u64 = 0xffff_8000_fee0_0000;
const ICR_LOW: u64 = LAPIC + 0x300;
const ICR_HIGH: u64 = LAPIC + 0x310;
const APIC_ID: u64 = LAPIC + 0x20;
const TEST_PAGE: u64 = 0x4000_6000;
const LITMUS_ROUNDS: u32 = 10_000;
// APs can commit process traps on this stack, including VM and ATA paths.
const STACK_SIZE: usize = 32 * 1024;
// kernel.ld keeps the linked image below this BSP stack reservation.
const BSP_STACK_BASE: u64 = 0x80000;
const STACK_SENTINEL: u64 = 0x5149_414e_5354_414b;
const SAMPLE: u64 = 0x544c_425f_5445_5354;
const PING: u32 = 1;
const INVALIDATE: u32 = 2;
const WARM: u32 = 3;
const PROBE: u32 = 4;
const LITMUS: u32 = 5;
const DELAY_INVALIDATE: u32 = 6;
const CHECK_STACK: u32 = 7;
const PING_TIMEOUT: u32 = 8;

static ONLINE: AtomicU32 = AtomicU32::new(0);
static BSP_STACK_CANARY: AtomicU64 = AtomicU64::new(0);
static AP_RESULT: AtomicU64 = AtomicU64::new(0);
static REQUEST: AtomicU32 = AtomicU32::new(0);
static PENDING: AtomicU32 = AtomicU32::new(0);
static SEQUENCE: AtomicU32 = AtomicU32::new(0);
static ACK: AtomicU32 = AtomicU32::new(0);
static ARRIVED: AtomicU32 = AtomicU32::new(0);
static RELEASE: AtomicU32 = AtomicU32::new(0);
static IRQ_STACK: AtomicU64 = AtomicU64::new(0);
static FAULT: AtomicU32 = AtomicU32::new(0);
static FAULT_ERROR: AtomicU64 = AtomicU64::new(0);
static PROBE_ACTIVE: AtomicU32 = AtomicU32::new(0);
static CASE: AtomicU32 = AtomicU32::new(0);
static LITMUS_PHASE: AtomicU32 = AtomicU32::new(0);
static LITMUS_DONE: AtomicU32 = AtomicU32::new(0);
static LITMUS_READY: AtomicU32 = AtomicU32::new(0);
static LITMUS_R1: AtomicU32 = AtomicU32::new(0);

pub(crate) const MAX_CPUS: usize = 4;

struct ApStartup {
    stack_base: AtomicU64,
    stack_pointer: AtomicU64,
    root: AtomicU64,
}

static AP_STARTUP: [ApStartup; MAX_CPUS] = [const {
    ApStartup {
        stack_base: AtomicU64::new(0),
        stack_pointer: AtomicU64::new(0),
        root: AtomicU64::new(0),
    }
}; MAX_CPUS];

#[repr(align(64))]
struct CacheLine(AtomicU32);
static LITMUS_X: CacheLine = CacheLine(AtomicU32::new(0));
static LITMUS_Y: CacheLine = CacheLine(AtomicU32::new(0));

global_asm!(
    r#"
.section .rodata
.code16
.p2align 4
.global qian_ap_trampoline_start
.global qian_ap_trampoline_end
.global qian_ap_trampoline_cr3
.global qian_ap_trampoline_stacks
.global qian_ap_trampoline_entry
qian_ap_trampoline_start:
    cli
    xor ax, ax
    mov ds, ax
    lgdt [0x8fe0]
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    .byte 0xea
    .word 0x8000 + tramp_protected - qian_ap_trampoline_start
    .word 0x18
.code32
tramp_protected:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov eax, cr4
    or eax, (1 << 5) | (1 << 9) | (1 << 10)
    mov cr4, eax
    mov eax, [0x8fe8]
    mov cr3, eax
    mov ecx, 0xc0000080
    rdmsr
    or eax, (1 << 8)
    wrmsr
    mov eax, cr0
    and eax, ~((1 << 2) | (1 << 3))
    or eax, (1 << 31) | (1 << 16) | (1 << 1) | 1
    mov cr0, eax
    .byte 0xea
    .long 0x8000 + tramp_long - qian_ap_trampoline_start
    .word 0x08
.code64
tramp_long:
    cld
    mov eax, 1
    cpuid
    shr ebx, 24
    cmp ebx, {max_cpus}
    jae 1f
    mov rsp, [rbx * 8 + 0x8f80]
    test rsp, rsp
    jz 1f
    mov rax, [0x8ff8]
    call rax
1:  hlt
    jmp 1b

.org qian_ap_trampoline_start + 0xf80
qian_ap_trampoline_stacks:
    .zero {max_cpus} * 8

.org qian_ap_trampoline_start + 0xfc0
tramp_gdt:
    .quad 0
    .quad 0x00af9a000000ffff
    .quad 0x00cf92000000ffff
    .quad 0x00cf9a000000ffff
tramp_gdt_ptr:
    .word tramp_gdt_ptr - tramp_gdt - 1
    .long 0x8fc0
    .word 0

qian_ap_trampoline_cr3: .long 0
                        .long 0
                        .quad 0
qian_ap_trampoline_entry: .quad 0
qian_ap_trampoline_end:

.section .text
.global qian_smp_probe
.global qian_smp_probe_fault
.global qian_smp_probe_resume
qian_smp_probe:
qian_smp_probe_fault:
    mov rax, [rdi]
    ret
qian_smp_probe_resume:
    xor eax, eax
    ret
"#,
    max_cpus = const MAX_CPUS,
);

extern "C" {
    static qian_ap_trampoline_start: u8;
    static qian_ap_trampoline_end: u8;
    static qian_ap_trampoline_cr3: u8;
    static qian_ap_trampoline_stacks: u8;
    static qian_ap_trampoline_entry: u8;
    fn qian_smp_probe(address: u64) -> u64;
    static qian_smp_probe_fault: u8;
    static qian_smp_probe_resume: u8;
}

pub fn run(memory: &mut Memory) -> Result<(), &'static str> {
    let features = __cpuid(1);
    if features.edx & (1 << 9) == 0 {
        return Err("local APIC not available");
    }
    let count = qemu_cpu_count();
    memory.smp_map_mmio(LAPIC, 0xfee0_0000)?;
    let bsp = lapic_id();
    let bsp_guard = STACK_SENTINEL;
    let bsp_stack = &bsp_guard as *const u64 as u64;
    writeln!(
        Serial,
        "smp: bsp apic={bsp} stack={bsp_stack:#x} cpus={count}"
    )
    .ok();
    if count == 1 {
        writeln!(Serial, "smp: complete cpus=1").ok();
        return Ok(());
    }
    if count != 2 || bsp != 0 {
        return Err("SMP experiment requires QEMU APIC IDs 0 and 1");
    }

    start_aps(memory.root(), count as usize, None)?;

    let sequence = interrupt_ap(PING)?;
    wait_value(&ACK, sequence, "IPI acknowledgement timed out")?;
    let irq_stack = IRQ_STACK.load(Ordering::Acquire);
    if !(ap_stack_base_for(1)..ap_stack_top_for(1)).contains(&irq_stack)
        || AP_RESULT.load(Ordering::Acquire) != u64::from(sequence)
    {
        return Err("invalid IPI response or stack");
    }
    writeln!(
        Serial,
        "smp: ipi ack apic=1 seq={sequence} stack={irq_stack:#x}"
    )
    .ok();
    let sequence = interrupt_ap(PING_TIMEOUT)?;
    let deadline = interrupts::ticks() + 2;
    while interrupts::ticks() < deadline {
        if ACK.load(Ordering::Acquire) == sequence {
            return Err("unexpected IPI acknowledgement");
        }
        core::hint::spin_loop();
    }
    if ARRIVED.load(Ordering::Acquire) != sequence {
        return Err("timeout control IPI was not delivered");
    }
    writeln!(
        Serial,
        "smp: ipi timeout seq={sequence} deadline={deadline} tick={}",
        interrupts::ticks()
    )
    .ok();

    litmus_lab()?;
    // Exercise the per-CPU cache refill path before the TLB fixtures populate
    // the cache with frames returned from a shootdown.
    let cache_probe = memory.smp_allocate_page()?;
    memory.smp_release_frame(cache_probe);
    tlb_lab(memory, false)?;
    tlb_lab(memory, true)?;
    memory.smp_frame_cache_report();
    let sequence = command_ap(CHECK_STACK);
    wait_value(&ACK, sequence, "AP stack check timed out")?;
    if unsafe { read_volatile(&bsp_guard) } != STACK_SENTINEL
        || AP_RESULT.load(Ordering::Acquire) != STACK_SENTINEL
    {
        return Err("SMP stack sentinel changed");
    }
    writeln!(
        Serial,
        "smp: stack sentinels bsp={STACK_SENTINEL:#x} ap={STACK_SENTINEL:#x}"
    )
    .ok();
    writeln!(Serial, "smp: complete cpus=2").ok();
    Ok(())
}

fn install_trampoline(root: u64, count: usize) -> Result<(), &'static str> {
    let start = &raw const qian_ap_trampoline_start;
    let size = (&raw const qian_ap_trampoline_end as usize)
        .checked_sub(start as usize)
        .ok_or("invalid AP trampoline")?;
    if size != 0x1000 || root > u64::from(u32::MAX) {
        return Err("invalid AP trampoline or CR3 address");
    }
    // These stacks keep AP call frames live until the guest halts.
    let layout =
        Layout::from_size_align((count - 1) * STACK_SIZE, 16).expect("AP boot stack layout");
    let stacks = unsafe { alloc(layout) };
    if stacks.is_null() {
        return Err("unable to allocate AP bootstrap stacks");
    }
    unsafe {
        copy_nonoverlapping(start, TRAMPOLINE as *mut u8, size);
        let patch = |symbol: *const u8, value: u64| {
            let offset = symbol as usize - start as usize;
            (TRAMPOLINE as *mut u8)
                .add(offset)
                .cast::<u64>()
                .write_unaligned(value);
        };
        patch(&raw const qian_ap_trampoline_cr3, root);
        patch(
            &raw const qian_ap_trampoline_entry,
            ap_main as *const () as u64,
        );
        let table = TRAMPOLINE + (&raw const qian_ap_trampoline_stacks as usize - start as usize);
        for (apic, state) in AP_STARTUP.iter().enumerate().take(count).skip(1) {
            let base = stacks.add((apic - 1) * STACK_SIZE);
            let top = base.add(STACK_SIZE);
            write_volatile(base.cast::<u64>(), STACK_SENTINEL);
            (table as *mut u64).add(apic).write(top as u64);
            state.stack_base.store(base as u64, Ordering::Relaxed);
        }
    }
    fence(Ordering::SeqCst);
    Ok(())
}

fn start_ap(apic: u32) -> Result<(), &'static str> {
    send_interrupt(apic, 0x4500)?;
    wait_ticks(1);
    send_interrupt(apic, 0x4608)?;
    wait_ticks(1);
    if online_mask() & (1 << apic) == 0 {
        send_interrupt(apic, 0x4608)?;
    }
    Ok(())
}

pub(crate) fn start_aps(root: u64, count: usize, missing: Option<u32>) -> Result<(), &'static str> {
    if !(1..=MAX_CPUS).contains(&count) {
        return Err("unsupported QEMU CPU count");
    }
    if missing.is_some_and(|apic| !(1..count as u32).contains(&apic)) {
        return Err("startup test APIC ID is outside the topology");
    }
    if lapic_id() != 0 {
        return Err("SMP startup requires BSP APIC ID 0");
    }
    BSP_STACK_CANARY.store(STACK_SENTINEL, Ordering::Release);
    AP_STARTUP[0]
        .stack_base
        .store(BSP_STACK_BASE, Ordering::Relaxed);
    ONLINE.store(1, Ordering::Release);
    if count == 1 {
        return Ok(());
    }
    install_trampoline(root, count)?;
    for apic in 1..count as u32 {
        if missing != Some(apic) {
            start_ap(apic)?;
        }
        if !wait_online(apic) {
            writeln!(
                Serial,
                "smp: missing apic={apic} online={:#x}",
                online_mask()
            )
            .ok();
            return Err("AP startup timed out");
        }
        let state = &AP_STARTUP[apic as usize];
        let stack = state.stack_pointer.load(Ordering::Relaxed);
        let ap_root = state.root.load(Ordering::Relaxed);
        if !(ap_stack_base_for(apic)..ap_stack_top_for(apic)).contains(&stack) || ap_root != root {
            return Err("AP did not select the expected stack and page tables");
        }
        writeln!(
            Serial,
            "smp: ap online apic={apic} stack={stack:#x} cr3={ap_root:#x}",
        )
        .ok();
    }
    Ok(())
}

pub(crate) fn online_mask() -> u32 {
    ONLINE.load(Ordering::Acquire)
}

#[cfg(smp_scheduler_lab)]
pub(crate) fn checked_boot_stack(cpu: usize) -> Result<u64, &'static str> {
    let state = AP_STARTUP.get(cpu).ok_or("invalid CPU stack index")?;
    if online_mask() & (1 << cpu) == 0 {
        return Err("CPU bootstrap stack is unavailable");
    }
    let base = state.stack_base.load(Ordering::Relaxed);
    let sentinel = if cpu == 0 {
        BSP_STACK_CANARY.load(Ordering::Acquire)
    } else {
        unsafe { read_volatile(base as *const u64) }
    };
    if sentinel != STACK_SENTINEL {
        writeln!(
            Serial,
            "smp: boot stack sentinel cpu={cpu} base={base:#x} value={sentinel:#x}"
        )
        .ok();
        return Err("CPU boot stack sentinel changed");
    }
    Ok(base)
}

fn command_ap(request: u32) -> u32 {
    let sequence = next_sequence();
    REQUEST.store(request, Ordering::Release);
    sequence
}

fn interrupt_ap(request: u32) -> Result<u32, &'static str> {
    let sequence = next_sequence();
    PENDING.store(request, Ordering::Release);
    writeln!(Serial, "smp: ipi send apic=1 seq={sequence} kind={request}").ok();
    send_interrupt(1, 0xf1)?;
    Ok(sequence)
}

fn next_sequence() -> u32 {
    // The BSP is the sole publisher and sends at most one command at a time.
    SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1
}

fn litmus_lab() -> Result<(), &'static str> {
    for (case, name) in ["plain", "mfence", "locked"].into_iter().enumerate() {
        CASE.store(case as u32, Ordering::Relaxed);
        let sequence = command_ap(LITMUS);
        let mut counts = [0; 4];
        for round in 1..=LITMUS_ROUNDS {
            let trial = case as u32 * LITMUS_ROUNDS + round;
            LITMUS_X.0.store(0, Ordering::Relaxed);
            LITMUS_Y.0.store(0, Ordering::Relaxed);
            wait_value(&LITMUS_READY, trial, "litmus AP barrier timed out")?;
            LITMUS_PHASE.store(trial, Ordering::Release);
            let r0 = store_load(case as u32, &LITMUS_X.0, &LITMUS_Y.0);
            wait_value(&LITMUS_DONE, trial, "litmus AP trial timed out")?;
            let r1 = LITMUS_R1.load(Ordering::Relaxed);
            if r0 > 1 || r1 > 1 {
                return Err("unexpected store-buffering result");
            }
            counts[(r0 * 2 + r1) as usize] += 1;
        }
        wait_value(&ACK, sequence, "litmus AP batch timed out")?;
        let [zero, left, right, both] = counts;
        writeln!(
            Serial,
            "smp: litmus mode={name} rounds={LITMUS_ROUNDS} 00={zero} 01={left} 10={right} 11={both}"
        )
        .ok();
        if case != 0 && zero != 0 {
            return Err("ordered store-buffering test yielded 00");
        }
    }
    Ok(())
}

fn store_load(mode: u32, own: &AtomicU32, peer: &AtomicU32) -> u32 {
    let result: u32;
    match mode {
        0 => unsafe {
            asm!(
                "mov dword ptr [{own}], 1",
                "mov {result:e}, dword ptr [{peer}]",
                own = in(reg) own.as_ptr(),
                peer = in(reg) peer.as_ptr(),
                result = lateout(reg) result,
                options(nostack, preserves_flags)
            );
        },
        1 => unsafe {
            asm!(
                "mov dword ptr [{own}], 1",
                "mfence",
                "mov {result:e}, dword ptr [{peer}]",
                own = in(reg) own.as_ptr(),
                peer = in(reg) peer.as_ptr(),
                result = lateout(reg) result,
                options(nostack, preserves_flags)
            );
        },
        _ => unsafe {
            asm!(
                "mov {result:e}, 1",
                "xchg dword ptr [{own}], {result:e}",
                "mov {result:e}, dword ptr [{peer}]",
                own = in(reg) own.as_ptr(),
                peer = in(reg) peer.as_ptr(),
                result = out(reg) result,
                options(nostack, preserves_flags)
            );
        },
    }
    result
}

fn tlb_lab(memory: &mut Memory, delay: bool) -> Result<(), &'static str> {
    let mode = if delay { "delayed" } else { "normal" };
    let before = memory.available_pages();
    let frame = memory.smp_map_page(TEST_PAGE)?;
    unsafe { (TEST_PAGE as *mut u64).write_volatile(SAMPLE) };
    let sequence = command_ap(WARM);
    wait_value(&ACK, sequence, "AP warmup timed out")?;
    let sample = AP_RESULT.load(Ordering::Acquire);
    if sample != SAMPLE {
        return Err("AP did not read the mapped test frame");
    }
    writeln!(
        Serial,
        "smp: tlb warm mode={mode} va={TEST_PAGE:#x} frame={frame:#x} value={sample:#x}"
    )
    .ok();

    memory.smp_unmap_page(TEST_PAGE, frame)?;
    writeln!(Serial, "smp: tlb revoke mode={mode} frame={frame:#x}").ok();
    let sequence = interrupt_ap(if delay { DELAY_INVALIDATE } else { INVALIDATE })?;
    if delay {
        wait_value(&ARRIVED, sequence, "AP invalidate IPI did not arrive")?;
        let candidates = memory.smp_allocate_batch(4)?;
        if candidates.addresses().any(|candidate| candidate == frame)
            || ACK.load(Ordering::Acquire) == sequence
        {
            return Err("frame available before remote acknowledgement");
        }
        writeln!(
            Serial,
            "smp: tlb held seq={sequence} frame={frame:#x} allocated={:#x} batch={}",
            candidates.addresses().next().expect("nonempty frame batch"),
            candidates.len()
        )
        .ok();
        memory.smp_release_batch_global(candidates);
        while interrupts::key() != Some(0x1e) {
            core::hint::spin_loop();
        }
        writeln!(Serial, "smp: tlb gate seq={sequence} key=0x1e").ok();
        RELEASE.store(sequence, Ordering::Release);
    }
    wait_value(&ACK, sequence, "AP invalidation timed out")?;
    writeln!(Serial, "smp: tlb ack mode={mode} seq={sequence} apic=1").ok();

    memory.smp_release_frame(frame);
    let recycled = memory.smp_allocate_page()?;
    if recycled != frame {
        return Err("allocator did not return the reclaimed frame");
    }
    writeln!(Serial, "smp: tlb reclaimed mode={mode} frame={recycled:#x}").ok();

    FAULT.store(0, Ordering::Relaxed);
    let sequence = command_ap(PROBE);
    wait_value(&ACK, sequence, "AP fault probe timed out")?;
    if FAULT.load(Ordering::Acquire) != 1 || AP_RESULT.load(Ordering::Acquire) != 0 {
        return Err("AP still has access to the unmapped page");
    }
    let error = FAULT_ERROR.load(Ordering::Relaxed);
    writeln!(
        Serial,
        "smp: tlb fault mode={mode} apic=1 vector=14 cr2={TEST_PAGE:#x} error={error:#x}"
    )
    .ok();
    memory.smp_release_frame(recycled);
    let after = memory.available_pages();
    if after != before {
        return Err("TLB experiment leaked a frame");
    }
    writeln!(
        Serial,
        "smp: tlb pages mode={mode} before={before} after={after}"
    )
    .ok();
    Ok(())
}

extern "C" fn ap_main() -> ! {
    interrupts::load_idt();
    lapic_write(LAPIC + 0x80, 0);
    lapic_write(LAPIC + 0xf0, 0x1ff);
    let guard = STACK_SENTINEL;
    let apic = lapic_id();
    if apic == 0 || apic >= MAX_CPUS as u32 {
        crate::halt();
    }
    #[cfg(smp_scheduler_lab)]
    unsafe {
        if crate::user::init_ap().is_err() {
            crate::halt();
        }
    }
    let state = &AP_STARTUP[apic as usize];
    state
        .stack_pointer
        .store(&guard as *const u64 as u64, Ordering::Relaxed);
    state
        .root
        .store(crate::memory::read_cr3(), Ordering::Relaxed);
    interrupts::enable();
    ONLINE.fetch_or(1 << apic, Ordering::Release);

    #[cfg(smp_scheduler_lab)]
    if cfg!(smp_scheduler_lab) {
        scheduler::ap_loop();
    }

    loop {
        match REQUEST.swap(0, Ordering::Acquire) {
            0 => {
                core::hint::spin_loop();
                continue;
            }
            request => {
                let sequence = SEQUENCE.load(Ordering::Relaxed);
                match request {
                    WARM => {
                        let value = unsafe { (TEST_PAGE as *const u64).read_volatile() };
                        AP_RESULT.store(value, Ordering::Relaxed);
                    }
                    PROBE => {
                        PROBE_ACTIVE.store(1, Ordering::Release);
                        let result = unsafe { qian_smp_probe(TEST_PAGE) };
                        PROBE_ACTIVE.store(0, Ordering::Release);
                        AP_RESULT.store(result, Ordering::Relaxed);
                    }
                    CHECK_STACK => {
                        let bottom =
                            unsafe { read_volatile(ap_stack_base_for(apic) as *const u64) };
                        let local = unsafe { read_volatile(&guard) };
                        let checked = if bottom == STACK_SENTINEL && local == STACK_SENTINEL {
                            local
                        } else {
                            0
                        };
                        AP_RESULT.store(checked, Ordering::Relaxed);
                    }
                    LITMUS => {
                        let case = CASE.load(Ordering::Relaxed);
                        for round in 1..=LITMUS_ROUNDS {
                            let trial = case * LITMUS_ROUNDS + round;
                            LITMUS_READY.store(trial, Ordering::Release);
                            while LITMUS_PHASE.load(Ordering::Acquire) != trial {
                                core::hint::spin_loop();
                            }
                            let result = store_load(case, &LITMUS_Y.0, &LITMUS_X.0);
                            LITMUS_R1.store(result, Ordering::Relaxed);
                            LITMUS_DONE.store(trial, Ordering::Release);
                        }
                    }
                    _ => crate::halt(),
                }
                ACK.store(sequence, Ordering::Release);
            }
        }
    }
}

pub(crate) fn on_ipi() {
    let request = PENDING.swap(0, Ordering::Acquire);
    let sequence = SEQUENCE.load(Ordering::Relaxed);
    let stack: u64;
    unsafe { asm!("mov {}, rsp", out(reg) stack, options(nomem, nostack, preserves_flags)) };
    IRQ_STACK.store(stack, Ordering::Relaxed);
    ARRIVED.store(sequence, Ordering::Release);
    match request {
        PING => AP_RESULT.store(u64::from(sequence), Ordering::Relaxed),
        DELAY_INVALIDATE | INVALIDATE => {
            while request == DELAY_INVALIDATE && RELEASE.load(Ordering::Acquire) != sequence {
                core::hint::spin_loop();
            }
            unsafe { asm!("invlpg [{}]", in(reg) TEST_PAGE, options(nostack, preserves_flags)) };
        }
        _ => {}
    }
    lapic_write(LAPIC + 0xb0, 0);
    if request != PING_TIMEOUT {
        ACK.store(sequence, Ordering::Release);
    }
}

pub(crate) fn recover_probe(error: u64, instruction: u64, address: u64) -> Option<u64> {
    if PROBE_ACTIVE.load(Ordering::Acquire) != 1
        || address != TEST_PAGE
        || instruction != &raw const qian_smp_probe_fault as u64
        || error != 0
        || lapic_id() != 1
    {
        return None;
    }
    FAULT_ERROR.store(error, Ordering::Relaxed);
    FAULT.store(1, Ordering::Release);
    Some(&raw const qian_smp_probe_resume as u64)
}

fn send_interrupt(apic: u32, command: u32) -> Result<(), &'static str> {
    #[cfg(smp_performance_lab)]
    performance::ipi(apic, command);
    lapic_write(ICR_HIGH, apic << 24);
    lapic_write(ICR_LOW, command);
    let deadline = interrupts::ticks() + 20;
    while unsafe { read_volatile(ICR_LOW as *const u32) } & (1 << 12) != 0 {
        if interrupts::ticks() >= deadline {
            return Err("APIC delivery status timed out");
        }
        core::hint::spin_loop();
    }
    Ok(())
}

pub(crate) fn lapic_id() -> u32 {
    unsafe { read_volatile(APIC_ID as *const u32) >> 24 }
}

fn qemu_cpu_count() -> u16 {
    // FW_CFG_NB_CPUS is the little-endian count of present QEMU CPUs.
    unsafe {
        asm!("out dx, ax", in("dx") 0x510_u16, in("ax") 0x05_u16, options(nostack, preserves_flags))
    };
    u16::from_le_bytes([crate::inb(0x511), crate::inb(0x511)])
}

fn lapic_write(address: u64, value: u32) {
    unsafe { write_volatile(address as *mut u32, value) }
}

fn wait_value(value: &AtomicU32, expected: u32, error: &'static str) -> Result<(), &'static str> {
    let deadline = interrupts::ticks() + 100;
    while value.load(Ordering::Acquire) != expected {
        if interrupts::ticks() >= deadline {
            return Err(error);
        }
        core::hint::spin_loop();
    }
    Ok(())
}

fn wait_ticks(count: u64) {
    let deadline = interrupts::ticks() + count;
    while interrupts::ticks() < deadline {
        core::hint::spin_loop();
    }
}

fn ap_stack_base_for(apic: u32) -> u64 {
    AP_STARTUP[apic as usize].stack_base.load(Ordering::Relaxed)
}

fn ap_stack_top_for(apic: u32) -> u64 {
    ap_stack_base_for(apic).saturating_add(STACK_SIZE as u64)
}

fn wait_online(apic: u32) -> bool {
    let deadline = interrupts::ticks() + 100;
    while online_mask() & (1 << apic) == 0 {
        if interrupts::ticks() >= deadline {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}
