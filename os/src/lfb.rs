//! Bochs / QEMU Standard VGA (BGA) 800x600x32bpp Linear Framebuffer & Multi-Window Compositor.
//!
//! Scans PCI for `0x1234:0x1111`, programs VBE dispi registers (`0x01CE`/`0x01CF`)
//! into 800x600 true-color 32bpp LFB mode, maps BAR0 into the zero-frame MMIO window,
//! and composites overlapping shadow-framed desktop windows directly into VRAM.

use core::arch::asm;
use core::fmt::Write;
use core::ptr::write_volatile;

use crate::memory::{Memory, HW_LFB_VADDR};
use crate::Serial;

const PCI_ADDRESS: u16 = 0xcf8;
const PCI_VALUE: u16 = 0xcfc;
const BGA_VENDOR: u16 = 0x1234;
const BGA_DEVICE: u16 = 0x1111;

const VBE_DISPI_IOPORT_INDEX: u16 = 0x01ce;
const VBE_DISPI_IOPORT_DATA: u16 = 0x01cf;

const VBE_DISPI_INDEX_ID: u16 = 0x0;
const VBE_DISPI_INDEX_XRES: u16 = 0x1;
const VBE_DISPI_INDEX_YRES: u16 = 0x2;
const VBE_DISPI_INDEX_BPP: u16 = 0x3;
const VBE_DISPI_INDEX_ENABLE: u16 = 0x4;

const VBE_DISPI_DISABLED: u16 = 0x00;
const VBE_DISPI_ENABLED: u16 = 0x01;
const VBE_DISPI_LFB_ENABLED: u16 = 0x40;

pub(crate) const LFB_WIDTH: usize = 800;
pub(crate) const LFB_HEIGHT: usize = 600;

const ENODEV: i64 = -19;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct WindowSpec {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) w: u16,
    pub(crate) h: u16,
    pub(crate) bg_rgb: u32,
    pub(crate) title_rgb: u32,
    pub(crate) border_rgb: u32,
    pub(crate) accent_rgb: u32,
}

#[inline]
unsafe fn outw(port: u16, val: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
}

#[inline]
unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    asm!("in ax, dx", out("ax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

#[inline]
unsafe fn outl(port: u16, val: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
}

#[inline]
unsafe fn inl(port: u16) -> u32 {
    let val: u32;
    asm!("in eax, dx", out("eax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

fn pci_read32(slot: u8, func: u8, offset: u8) -> u32 {
    let addr = 0x8000_0000u32
        | (u32::from(slot) << 11)
        | (u32::from(func) << 8)
        | u32::from(offset & 0xfc);
    unsafe {
        outl(PCI_ADDRESS, addr);
        inl(PCI_VALUE)
    }
}

fn find_bga_bar0() -> Option<u64> {
    for slot in 0..32u8 {
        let id = pci_read32(slot, 0, 0);
        if id == 0xffff_ffff {
            continue;
        }
        let vendor = (id & 0xffff) as u16;
        let device = (id >> 16) as u16;
        if vendor == BGA_VENDOR && device == BGA_DEVICE {
            let bar0 = pci_read32(slot, 0, 0x10) & !0xf;
            if bar0 != 0 {
                return Some(u64::from(bar0));
            }
        }
    }
    None
}

unsafe fn bga_write(index: u16, data: u16) {
    outw(VBE_DISPI_IOPORT_INDEX, index);
    outw(VBE_DISPI_IOPORT_DATA, data);
}

unsafe fn bga_read(index: u16) -> u16 {
    outw(VBE_DISPI_IOPORT_INDEX, index);
    inw(VBE_DISPI_IOPORT_DATA)
}

#[inline]
fn blend_shadow(px: u32) -> u32 {
    let r = ((px >> 16) & 0xff) >> 1;
    let g = ((px >> 8) & 0xff) >> 1;
    let b = (px & 0xff) >> 1;
    (r << 16) | (g << 8) | b
}

pub(crate) fn composite_windows(memory: &mut Memory, windows: &[WindowSpec]) -> Result<u32, i64> {
    let bar0 = find_bga_bar0().ok_or(ENODEV)?;
    let vbe_id = unsafe { bga_read(VBE_DISPI_INDEX_ID) };
    if vbe_id < 0xb0c0 {
        return Err(ENODEV);
    }

    unsafe {
        bga_write(VBE_DISPI_INDEX_ENABLE, VBE_DISPI_DISABLED);
        bga_write(VBE_DISPI_INDEX_XRES, LFB_WIDTH as u16);
        bga_write(VBE_DISPI_INDEX_YRES, LFB_HEIGHT as u16);
        bga_write(VBE_DISPI_INDEX_BPP, 32);
        bga_write(
            VBE_DISPI_INDEX_ENABLE,
            VBE_DISPI_ENABLED | VBE_DISPI_LFB_ENABLED,
        );
    }

    memory.map_hw_mmio(Some(bar0));
    let fb = HW_LFB_VADDR as *mut u32;

    // 1. Desktop background gradient (deep midnight navy -> slate indigo) + top status bar.
    for y in 0..LFB_HEIGHT {
        let base = if y < 28 {
            0x0013_1b31u32
        } else {
            let g = 16 + ((y * 24) / LFB_HEIGHT) as u32;
            let b = 32 + ((y * 42) / LFB_HEIGHT) as u32;
            (11u32 << 16) | (g << 8) | b
        };
        let row = y * LFB_WIDTH;
        for x in 0..LFB_WIDTH {
            unsafe { write_volatile(fb.add(row + x), base) };
        }
    }

    // 2. Composite windows in painter's order with drop shadow, border, title bar & content chrome.
    for win in windows {
        let x0 = usize::from(win.x).min(LFB_WIDTH);
        let y0 = usize::from(win.y).min(LFB_HEIGHT);
        let x1 = (x0 + usize::from(win.w)).min(LFB_WIDTH);
        let y1 = (y0 + usize::from(win.h)).min(LFB_HEIGHT);
        if x1 <= x0 + 4 || y1 <= y0 + 24 {
            continue;
        }

        // Soft 6px drop shadow
        let sx1 = (x1 + 6).min(LFB_WIDTH);
        let sy1 = (y1 + 6).min(LFB_HEIGHT);
        for y in (y0 + 6).min(LFB_HEIGHT)..sy1 {
            let row = y * LFB_WIDTH;
            for x in (x0 + 6).min(LFB_WIDTH)..sx1 {
                let cur = unsafe { core::ptr::read_volatile(fb.add(row + x)) };
                unsafe { write_volatile(fb.add(row + x), blend_shadow(cur)) };
            }
        }

        let title_h = 24usize;
        for y in y0..y1 {
            let row = y * LFB_WIDTH;
            let is_border_y = y < y0 + 2 || y + 2 >= y1;
            let is_title = y < y0 + title_h;
            for x in x0..x1 {
                let is_border_x = x < x0 + 2 || x + 2 >= x1;
                let color = if is_border_x || is_border_y {
                    win.border_rgb
                } else if is_title {
                    // Window control dots on left of title bar
                    if y >= y0 + 8 && y < y0 + 16 && x >= x0 + 10 && x < x0 + 46 {
                        if x < x0 + 18 {
                            0x00ef_4444
                        } else if x >= x0 + 24 && x < x0 + 32 {
                            0x00fa_cc15
                        } else if x >= x0 + 38 {
                            0x004a_de80
                        } else {
                            win.title_rgb
                        }
                    } else {
                        win.title_rgb
                    }
                } else if y >= y0 + title_h + 12
                    && y < y0 + title_h + 20
                    && x >= x0 + 16
                    && x < x1.saturating_sub(40)
                {
                    win.accent_rgb
                } else {
                    win.bg_rgb
                };
                unsafe { write_volatile(fb.add(row + x), color) };
            }
        }
    }

    // 3. Compute deterministic FNV-1a checksum across strided 800x600 framebuffer pixels.
    let mut hash = 0x811c_9dc5u32;
    for y in (0..LFB_HEIGHT).step_by(4) {
        let row = y * LFB_WIDTH;
        for x in (0..LFB_WIDTH).step_by(4) {
            let px = unsafe { core::ptr::read_volatile(fb.add(row + x)) };
            for b in px.to_le_bytes() {
                hash ^= u32::from(b);
                hash = hash.wrapping_mul(0x0100_0193);
            }
        }
    }

    writeln!(
        Serial,
        "lfb: bga id={vbe_id:#x} bar0={bar0:#x} mode={}x{}x32 windows={} hash={hash:08x}",
        LFB_WIDTH,
        LFB_HEIGHT,
        windows.len()
    )
    .ok();
    Ok(hash)
}
