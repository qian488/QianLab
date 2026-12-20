//! Hardware I/O APIC (0xFEC0_0000) & Local APIC (0xFEE0_0000) interrupt routing.
//!
//! Maps IOAPIC and LAPIC via the zero-frame static MMIO window in `memory.rs`,
//! reads IOAPIC ID/version/max-redirection entries, routes PIT GSI 2 to IDT vector
//! `0x50` while masking legacy 8259 PIC, verifies real hardware interrupt delivery
//! and LAPIC EOI acknowledgement, then cleanly restores the legacy PIC mask.

use core::arch::asm;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::memory::{Memory, HW_IOAPIC_VADDR, HW_LAPIC_VADDR};
use crate::{inb, outb, Serial};

pub(crate) const IOAPIC_TIMER_VECTOR: u8 = 0x50;

const IOAPIC_REG_ID: u32 = 0x00;
const IOAPIC_REG_VER: u32 = 0x01;
const IOAPIC_REDTBL_BASE: u32 = 0x10;

const LAPIC_SVR: usize = 0xf0;
const LAPIC_EOI: usize = 0xb0;
const LAPIC_TPR: usize = 0x80;

const PIC_MASTER_DATA: u16 = 0x21;
const PIC_SLAVE_DATA: u16 = 0xa1;

static IOAPIC_MAPPED: AtomicBool = AtomicBool::new(false);
static IOAPIC_IRQ_HITS: AtomicU64 = AtomicU64::new(0);

#[inline]
unsafe fn ioapic_read(reg: u32) -> u32 {
    let sel = HW_IOAPIC_VADDR as *mut u32;
    let win = (HW_IOAPIC_VADDR + 0x10) as *const u32;
    write_volatile(sel, reg);
    read_volatile(win)
}

#[inline]
unsafe fn ioapic_write(reg: u32, val: u32) {
    let sel = HW_IOAPIC_VADDR as *mut u32;
    let win = (HW_IOAPIC_VADDR + 0x10) as *mut u32;
    write_volatile(sel, reg);
    write_volatile(win, val);
}

#[inline]
unsafe fn lapic_read(off: usize) -> u32 {
    read_volatile((HW_LAPIC_VADDR as usize + off) as *const u32)
}

#[inline]
unsafe fn lapic_write(off: usize, val: u32) {
    write_volatile((HW_LAPIC_VADDR as usize + off) as *mut u32, val);
}

pub(crate) fn on_irq() {
    IOAPIC_IRQ_HITS.fetch_add(1, Ordering::Relaxed);
    if IOAPIC_MAPPED.load(Ordering::Acquire) {
        unsafe { lapic_write(LAPIC_EOI, 0) };
    }
}

/// Program real QEMU IOAPIC + LAPIC using addresses and PIT GSI discovered from ACPI MADT,
/// verify hardware interrupt delivery via GSI -> vector 0x50, and return
/// `(max_redir << 16) | (version << 8) | hits.min(255)`.
pub(crate) fn run_lab(memory: &mut Memory) -> i64 {
    let (ioapic_phys, lapic_phys, pit_gsi) = match crate::acpi::discover_madt(memory) {
        Some(madt) => (madt.ioapic_addr, madt.lapic_addr, madt.pit_gsi),
        None => (0xfec0_0000, 0xfee0_0000, 2),
    };
    memory.map_hw_mmio_addrs(ioapic_phys, lapic_phys, None);
    IOAPIC_MAPPED.store(true, Ordering::Release);

    let (id, version, max_redir) = unsafe {
        let id = (ioapic_read(IOAPIC_REG_ID) >> 24) & 0x0f;
        let ver_reg = ioapic_read(IOAPIC_REG_VER);
        let ver = ver_reg & 0xff;
        let max = (ver_reg >> 16) & 0xff;
        (id, ver, max)
    };
    writeln!(
        Serial,
        "ioapic: init id={id} ver={version:#x} max_redir={max_redir}"
    )
    .ok();

    let saved_master = inb(PIC_MASTER_DATA);
    let saved_slave = inb(PIC_SLAVE_DATA);
    IOAPIC_IRQ_HITS.store(0, Ordering::Release);

    // Mask legacy 8259 PIC so interrupts arrive strictly via IOAPIC -> LAPIC.
    outb(PIC_MASTER_DATA, 0xff);
    outb(PIC_SLAVE_DATA, 0xff);

    unsafe {
        // Enable LAPIC software enable bit + spurious vector 0xff, accept all priorities.
        let svr = lapic_read(LAPIC_SVR);
        lapic_write(LAPIC_SVR, svr | 0x1ff);
        lapic_write(LAPIC_TPR, 0);

        // Route ACPI-discovered PIT GSI (GSI 2 on QEMU PIIX3) to vector 0x50 on APIC ID 0.
        ioapic_write(IOAPIC_REDTBL_BASE + pit_gsi * 2 + 1, 0);
        ioapic_write(
            IOAPIC_REDTBL_BASE + pit_gsi * 2,
            u32::from(IOAPIC_TIMER_VECTOR),
        );
    }

    // Re-enable interrupts briefly in kernel context to receive real IOAPIC-routed PIT IRQs.
    unsafe { asm!("sti", options(nostack)) };
    let mut spins = 0u64;
    while IOAPIC_IRQ_HITS.load(Ordering::Acquire) < 3 && spins < 50_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    unsafe { asm!("cli", options(nostack)) };

    // Mask PIT GSI again and restore legacy 8259 PIC masks so the rest of QianOS runs undisturbed.
    unsafe {
        ioapic_write(
            IOAPIC_REDTBL_BASE + pit_gsi * 2,
            (1 << 16) | u32::from(IOAPIC_TIMER_VECTOR),
        );
    }
    outb(PIC_MASTER_DATA, saved_master);
    outb(PIC_SLAVE_DATA, saved_slave);

    let hits = IOAPIC_IRQ_HITS.load(Ordering::Acquire);
    writeln!(
        Serial,
        "ioapic: routed gsi={pit_gsi} vec={:#x} hits={hits} lapic_eoi=1",
        IOAPIC_TIMER_VECTOR
    )
    .ok();

    if hits < 3 {
        return -5;
    }
    i64::from((max_redir << 16) | (version << 8) | (hits.min(255) as u32))
}
