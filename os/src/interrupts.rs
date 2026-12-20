use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::{ata, halt, inb, outb, user, virtio_blk, virtio_net, Serial};

global_asm!(include_str!("interrupts.S"));

const IRQ_BASE: u8 = 32;
const PIC_MASTER_COMMAND: u16 = 0x20;
const PIC_SLAVE_COMMAND: u16 = 0xa0;
const KEY_QUEUE_SIZE: usize = 16;
static TICKS: AtomicU64 = AtomicU64::new(0);
#[cfg(smp_scheduler_lab)]
pub(crate) const LOCAL_TIMER_VECTOR: u8 = 0xf2;
#[cfg(smp_scheduler_lab)]
const SHOOTDOWN_VECTOR: u8 = 0xf3;
#[cfg(smp_scheduler_lab)]
static LOCAL_TIMER: AtomicBool = AtomicBool::new(false);
static KEY_QUEUE: [AtomicU8; KEY_QUEUE_SIZE] = [const { AtomicU8::new(0) }; KEY_QUEUE_SIZE];
static KEY_HEAD: AtomicUsize = AtomicUsize::new(0);
static KEY_TAIL: AtomicUsize = AtomicUsize::new(0);
static KEY_EXTENDED: AtomicBool = AtomicBool::new(false);
static KEYS_HELD: AtomicU16 = AtomicU16::new(0);
static CTRL_HELD: AtomicBool = AtomicBool::new(false);
static CTRL_C_PENDING: AtomicBool = AtomicBool::new(false);

extern "C" {
    static qian_interrupt_handlers: [usize; 256];
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    offset_low: u16,
    code_segment: u16,
    options: u16,
    offset_middle: u16,
    offset_high: u32,
    reserved: u32,
}

impl Gate {
    const EMPTY: Self = Self {
        offset_low: 0,
        code_segment: 0,
        options: 0,
        offset_middle: 0,
        offset_high: 0,
        reserved: 0,
    };

    fn interrupt(handler: usize, options: u16) -> Self {
        Self {
            offset_low: handler as u16,
            code_segment: 0x08,
            options,
            offset_middle: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }
}

#[repr(C, packed)]
struct IdtPointer {
    limit: u16,
    address: u64,
}

static mut IDT: [Gate; 256] = [Gate::EMPTY; 256];

pub fn init() {
    // Only the boot CPU initializes the IDT, with interrupts still disabled.
    unsafe {
        let table = (&raw mut IDT).cast::<Gate>();
        for (index, handler) in qian_interrupt_handlers.iter().copied().enumerate() {
            table.add(index).write(Gate::interrupt(handler, 0x8e00));
        }
    }
    load_idt();

    // Remap the paired 8259 controllers outside the CPU exception vectors.
    for (port, value) in [
        (PIC_MASTER_COMMAND, 0x11),
        (PIC_SLAVE_COMMAND, 0x11),
        (PIC_MASTER_COMMAND + 1, IRQ_BASE),
        (PIC_SLAVE_COMMAND + 1, IRQ_BASE + 8),
        (PIC_MASTER_COMMAND + 1, 4),
        (PIC_SLAVE_COMMAND + 1, 2),
        (PIC_MASTER_COMMAND + 1, 1),
        (PIC_SLAVE_COMMAND + 1, 1),
        (PIC_MASTER_COMMAND + 1, 0xf8), // Timer, keyboard and slave cascade.
        (PIC_SLAVE_COMMAND + 1, 0x7f),  // Secondary IDE (IRQ15).
    ] {
        outb(port, value);
        outb(0x80, 0);
    }

    let divisor = 11_932u16; // 1.193182 MHz / divisor ≈ 100 Hz.
    outb(0x43, 0x34);
    outb(0x40, divisor as u8);
    outb(0x40, (divisor >> 8) as u8);

    while inb(0x64) & 1 != 0 {
        inb(0x60);
    }
}

pub(crate) fn load_idt() {
    unsafe {
        let table = (&raw const IDT).cast::<Gate>();
        let pointer = IdtPointer {
            limit: (core::mem::size_of::<[Gate; 256]>() - 1) as u16,
            address: table as u64,
        };
        asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags));
    }
}

pub fn install_user_gate(handler: usize) {
    // The experiment installs the gate on the boot CPU before enabling interrupts.
    unsafe {
        (&raw mut IDT)
            .cast::<Gate>()
            .add(0x80)
            .write(Gate::interrupt(handler, 0xee00));
    }
}

pub fn enable() {
    unsafe { asm!("sti", options(nostack)) };
}

pub(crate) fn unmask_irq(irq: u8) {
    if irq < 8 {
        let mask = inb(PIC_MASTER_COMMAND + 1) & !(1u8 << irq);
        outb(PIC_MASTER_COMMAND + 1, mask);
    } else if irq < 16 {
        let master = inb(PIC_MASTER_COMMAND + 1) & !(1u8 << 2);
        outb(PIC_MASTER_COMMAND + 1, master);
        let mask = inb(PIC_SLAVE_COMMAND + 1) & !(1u8 << (irq - 8));
        outb(PIC_SLAVE_COMMAND + 1, mask);
    }
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

#[cfg(smp_scheduler_lab)]
pub(crate) fn use_local_timer() {
    LOCAL_TIMER.store(true, Ordering::Release);
}

pub fn buttons() -> u8 {
    let keys = KEYS_HELD.load(Ordering::Relaxed);
    // Arrows and their WASD aliases have separate held-key slots.
    ((keys | (keys >> 5)) & 0x1f) as u8
}

fn track_key(code: u8) -> bool {
    if code == 0xe0 {
        KEY_EXTENDED.store(true, Ordering::Relaxed);
        return false;
    }
    let extended = KEY_EXTENDED.swap(false, Ordering::Relaxed);
    let scancode = code & 0x7f;
    let released = code & 0x80 != 0;
    if scancode == 0x1d {
        CTRL_HELD.store(!released, Ordering::Relaxed);
        return false;
    }
    if !extended && !released && scancode == 0x2e && CTRL_HELD.load(Ordering::Relaxed) {
        CTRL_C_PENDING.store(true, Ordering::Release);
        return true;
    }
    let held = match (extended, scancode) {
        (true, 0x48) => 1,
        (true, 0x50) => 2,
        (true, 0x4b) => 4,
        (true, 0x4d) => 8,
        (false, 0x39) => 16,
        (false, 0x11) => 1 << 5,
        (false, 0x1f) => 2 << 5,
        (false, 0x1e) => 4 << 5,
        (false, 0x20) => 8 << 5,
        _ => return false,
    };
    if !released {
        KEYS_HELD.fetch_or(held, Ordering::Relaxed);
    } else {
        KEYS_HELD.fetch_and(!held, Ordering::Relaxed);
    }
    false
}

pub(crate) fn take_ctrl_c() -> bool {
    CTRL_C_PENDING.swap(false, Ordering::AcqRel)
}

pub(crate) fn ctrl_c_pending() -> bool {
    CTRL_C_PENDING.load(Ordering::Acquire)
}

pub fn key() -> Option<u8> {
    let tail = KEY_TAIL.load(Ordering::Relaxed);
    if tail == KEY_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let code = KEY_QUEUE[tail].load(Ordering::Relaxed);
    KEY_TAIL.store((tail + 1) % KEY_QUEUE_SIZE, Ordering::Release);
    Some(code)
}

pub(crate) fn key_pending() -> bool {
    KEY_TAIL.load(Ordering::Relaxed) != KEY_HEAD.load(Ordering::Acquire)
}

pub(crate) fn idle_until_key() {
    idle_until_event(true, None);
}

pub(crate) fn idle_until_event(waiting_for_key: bool, timer_sample: Option<u64>) {
    idle_until_io(waiting_for_key, timer_sample, false);
}

pub(crate) fn idle_until_io(
    waiting_for_key: bool,
    timer_sample: Option<u64>,
    waiting_for_disk: bool,
) {
    // Called by the boot CPU's scheduler with interrupts normally enabled.
    // Recheck events before halting. STI's interrupt shadow lets HLT execute
    // before any IRQ that became pending while interrupts were masked.
    unsafe { asm!("cli", options(nostack)) };
    if (waiting_for_key && key_pending())
        || ctrl_c_pending()
        || virtio_net::irq_pending()
        || timer_sample.is_some_and(|tick| tick != ticks())
        || (waiting_for_disk && ata::irq_pending())
    {
        enable();
    } else {
        unsafe { asm!("sti", "hlt", options(nostack)) };
    }
}

fn enqueue_key(code: u8) {
    let head = KEY_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % KEY_QUEUE_SIZE;
    if next != KEY_TAIL.load(Ordering::Acquire) {
        KEY_QUEUE[head].store(code, Ordering::Relaxed);
        KEY_HEAD.store(next, Ordering::Release);
    }
}

#[no_mangle]
extern "C" fn qian_interrupt_dispatch(
    vector: u64,
    error: u64,
    instruction: u64,
    cs: u64,
    address: u64,
    frame: *const user::Context,
) -> bool {
    match vector {
        #[cfg(smp_scheduler_lab)]
        vector if vector == u64::from(LOCAL_TIMER_VECTOR) => {
            crate::smp::lapic_eoi();
            return cs & 3 == 3 && unsafe { user::on_user_tick(ticks(), frame) };
        }
        #[cfg(smp_scheduler_lab)]
        vector if vector == u64::from(SHOOTDOWN_VECTOR) => {
            crate::smp::on_shootdown_ipi();
            return false;
        }
        #[cfg(smp_scheduler_lab)]
        0xf4 => {
            crate::process::notify_ipi(crate::smp::lapic_id() as usize);
            crate::process::park_test_on_ipi(crate::smp::lapic_id() as usize);
            crate::smp::lapic_eoi();
            return false;
        }
        #[cfg(smp_scheduler_lab)]
        0xf5 => {
            crate::smp::on_range_ipi();
            return false;
        }
        #[cfg(smp_performance_lab)]
        vector if vector == u64::from(crate::smp::performance::CLOCK_VECTOR) => {
            crate::smp::performance::on_clock_ipi();
            return false;
        }
        #[cfg(smp_lab)]
        0xf1 => {
            crate::smp::on_ipi();
            return false;
        }
        0x50 => {
            crate::ioapic::on_irq();
            return false;
        }
        0xff => return false,
        32 => {
            let tick = TICKS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            crate::speaker::on_tick(tick);
            outb(PIC_MASTER_COMMAND, 0x20);
            #[cfg(smp_scheduler_lab)]
            if LOCAL_TIMER.load(Ordering::Acquire) {
                return false;
            }
            // Only a user interrupt has a resumable task frame.
            return cs & 3 == 3 && unsafe { user::on_user_tick(tick, frame) };
        }
        41..=43 => {
            virtio_net::on_irq();
            virtio_blk::on_irq();
            outb(PIC_SLAVE_COMMAND, 0x20);
            outb(PIC_MASTER_COMMAND, 0x20);
        }
        44 => {
            crate::mouse::on_irq();
            outb(PIC_SLAVE_COMMAND, 0x20);
            outb(PIC_MASTER_COMMAND, 0x20);
        }
        47 => {
            ata::on_irq();
            outb(PIC_SLAVE_COMMAND, 0x20);
        }
        33 => {
            let code = inb(0x60);
            let consumed = track_key(code);
            // Set-1 releases and extended prefixes have the high bit set.
            // Movement accepts the make byte shared by arrows and the keypad.
            if !consumed && code & 0x80 == 0 {
                enqueue_key(code);
            }
        }
        _ => {
            if cfg!(advanced_lab) && vector == 14 && cs & 3 == 0 {
                if let Some(resume) =
                    crate::advanced_lab::recover_permission_fault(error, instruction, address)
                {
                    unsafe { user::Context::set_kernel_resume(frame.cast_mut(), resume) };
                    return false;
                }
            }
            #[cfg(smp_lab)]
            if vector == 14 {
                if let Some(resume) = crate::smp::recover_probe(error, instruction, address) {
                    unsafe { user::Context::set_kernel_resume(frame.cast_mut(), resume) };
                    return false;
                }
            }
            let cr2 = (vector == 14).then_some(address);
            #[cfg(smp_scheduler_lab)]
            if cs & 3 == 3
                && unsafe { user::record_remote_fault(vector, error, instruction, cr2, frame) }
            {
                return true;
            }
            if let Some(address) = cr2 {
                writeln!(
                    Serial,
                    "exception: vector={vector} error={error:#x} rip={instruction:#x} cr2={address:#x}"
                )
                .ok();
            } else {
                writeln!(
                    Serial,
                    "exception: vector={vector} error={error:#x} rip={instruction:#x}"
                )
                .ok();
            }
            if cs & 3 == 3
                && matches!(vector, 6 | 14)
                && unsafe { user::record_fault(vector, error, instruction, cr2, frame) }
            {
                return true;
            }
            halt();
        }
    }
    outb(PIC_MASTER_COMMAND, 0x20);
    false
}
