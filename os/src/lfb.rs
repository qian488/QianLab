//! Bochs / QEMU Standard VGA (BGA) 800x600x32bpp Linear Framebuffer & Multi-Window Compositor.
//!
//! Scans PCI for `0x1234:0x1111`, programs VBE dispi registers (`0x01CE`/`0x01CF`)
//! into 800x600 true-color 32bpp LFB mode, maps BAR0 into the zero-frame MMIO window,
//! and composites overlapping shadow-framed desktop windows directly into VRAM.

use core::arch::asm;
use core::fmt::Write;
use core::ptr::write_volatile;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::memory::{Memory, HW_LFB_VADDR};
use crate::Serial;

static BGA_ACTIVE: AtomicBool = AtomicBool::new(false);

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
    BGA_ACTIVE.store(true, Ordering::Release);
    Ok(hash)
}

/// Interactive desktop scene descriptor passed by `SYS_GFX_DESKTOP` (89).
#[repr(C)]
pub(crate) struct DesktopScene {
    pub(crate) cursor_x: u16,
    pub(crate) cursor_y: u16,
    pub(crate) focused: u8, // 0 = Terminal, 1 = Cartridge
    pub(crate) _pad: [u8; 3],
    pub(crate) term_x: u16,
    pub(crate) term_y: u16,
    pub(crate) term_w: u16,
    pub(crate) term_h: u16,
    pub(crate) game_x: u16,
    pub(crate) game_y: u16,
    pub(crate) game_w: u16,
    pub(crate) game_h: u16,
    pub(crate) term_text: [u8; 256],
    pub(crate) cart_pixels: [u8; 640],
}

const CONSOLE_RGB: [u32; 16] = [
    0x000b_1020,
    0x001d_4ed8,
    0x0016_a34a,
    0x0008_91b2,
    0x00dc_2626,
    0x0093_33ea,
    0x00ca_8a04,
    0x00cb_d5e1,
    0x0047_5569,
    0x0038_bdf8,
    0x004a_de80,
    0x0022_d3ee,
    0x00f8_7171,
    0x00c0_84fc,
    0x00fa_cc15,
    0x00ff_ffff,
];

/// Compact 8x8 bitmap glyphs for uppercase/lowercase ASCII, digits, and shell punctuation.
fn glyph8x8(ch: u8) -> [u8; 8] {
    match ch.to_ascii_uppercase() {
        b'A' => [0x18, 0x3c, 0x66, 0x66, 0x7e, 0x66, 0x66, 0x00],
        b'B' => [0x7c, 0x66, 0x66, 0x7c, 0x66, 0x66, 0x7c, 0x00],
        b'C' => [0x3c, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3c, 0x00],
        b'D' => [0x78, 0x6c, 0x66, 0x66, 0x66, 0x6c, 0x78, 0x00],
        b'E' => [0x7e, 0x60, 0x60, 0x78, 0x60, 0x60, 0x7e, 0x00],
        b'F' => [0x7e, 0x60, 0x60, 0x78, 0x60, 0x60, 0x60, 0x00],
        b'G' => [0x3c, 0x66, 0x60, 0x6e, 0x66, 0x66, 0x3e, 0x00],
        b'H' => [0x66, 0x66, 0x66, 0x7e, 0x66, 0x66, 0x66, 0x00],
        b'I' => [0x3c, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3c, 0x00],
        b'J' => [0x1e, 0x0c, 0x0c, 0x0c, 0x6c, 0x6c, 0x38, 0x00],
        b'K' => [0x66, 0x6c, 0x78, 0x70, 0x78, 0x6c, 0x66, 0x00],
        b'L' => [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7e, 0x00],
        b'M' => [0x63, 0x77, 0x7f, 0x6b, 0x63, 0x63, 0x63, 0x00],
        b'N' => [0x66, 0x76, 0x7e, 0x7e, 0x6e, 0x66, 0x66, 0x00],
        b'O' => [0x3c, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3c, 0x00],
        b'P' => [0x7c, 0x66, 0x66, 0x7c, 0x60, 0x60, 0x60, 0x00],
        b'Q' => [0x3c, 0x66, 0x66, 0x66, 0x6a, 0x6c, 0x36, 0x00],
        b'R' => [0x7c, 0x66, 0x66, 0x7c, 0x6c, 0x66, 0x66, 0x00],
        b'S' => [0x3c, 0x66, 0x60, 0x3c, 0x06, 0x66, 0x3c, 0x00],
        b'T' => [0x7e, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        b'U' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3c, 0x00],
        b'V' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x3c, 0x18, 0x00],
        b'W' => [0x63, 0x63, 0x63, 0x6b, 0x7f, 0x77, 0x63, 0x00],
        b'X' => [0x66, 0x66, 0x3c, 0x18, 0x3c, 0x66, 0x66, 0x00],
        b'Y' => [0x66, 0x66, 0x66, 0x3c, 0x18, 0x18, 0x18, 0x00],
        b'Z' => [0x7e, 0x06, 0x0c, 0x18, 0x30, 0x60, 0x7e, 0x00],
        b'0' => [0x3c, 0x66, 0x6e, 0x76, 0x66, 0x66, 0x3c, 0x00],
        b'1' => [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7e, 0x00],
        b'2' => [0x3c, 0x66, 0x06, 0x1c, 0x30, 0x60, 0x7e, 0x00],
        b'3' => [0x3c, 0x66, 0x06, 0x1c, 0x06, 0x66, 0x3c, 0x00],
        b'4' => [0x0c, 0x1c, 0x3c, 0x6c, 0x7e, 0x0c, 0x0c, 0x00],
        b'5' => [0x7e, 0x60, 0x7c, 0x06, 0x06, 0x66, 0x3c, 0x00],
        b'6' => [0x3c, 0x60, 0x7c, 0x66, 0x66, 0x66, 0x3c, 0x00],
        b'7' => [0x7e, 0x06, 0x0c, 0x18, 0x30, 0x30, 0x30, 0x00],
        b'8' => [0x3c, 0x66, 0x66, 0x3c, 0x66, 0x66, 0x3c, 0x00],
        b'9' => [0x3c, 0x66, 0x66, 0x3e, 0x06, 0x0c, 0x38, 0x00],
        b'>' => [0x60, 0x30, 0x18, 0x0c, 0x18, 0x30, 0x60, 0x00],
        b':' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],
        b'/' => [0x02, 0x06, 0x0c, 0x18, 0x30, 0x60, 0x40, 0x00],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
        b'-' => [0x00, 0x00, 0x00, 0x7e, 0x00, 0x00, 0x00, 0x00],
        b'+' => [0x00, 0x18, 0x18, 0x7e, 0x18, 0x18, 0x00, 0x00],
        b'=' => [0x00, 0x00, 0x7e, 0x00, 0x7e, 0x00, 0x00, 0x00],
        b'|' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        b'!' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00],
        b'_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7e, 0x00],
        _ => [0; 8],
    }
}

unsafe fn draw_text(fb: *mut u32, x0: usize, y0: usize, text: &[u8], color: u32) {
    let mut cx = x0;
    for &ch in text {
        if ch == 0 || ch == b'\n' || cx + 8 >= LFB_WIDTH {
            break;
        }
        let rows = glyph8x8(ch);
        for (ry, bits) in rows.iter().enumerate() {
            let py = y0 + ry;
            if py >= LFB_HEIGHT {
                break;
            }
            let row_off = py * LFB_WIDTH;
            for rx in 0..8usize {
                if (bits & (0x80 >> rx)) != 0 {
                    write_volatile(fb.add(row_off + cx + rx), color);
                }
            }
        }
        cx += 8;
    }
}

struct WindowFrame<'a> {
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    title: &'a [u8],
    bg: u32,
    title_bg: u32,
    border: u32,
}

unsafe fn draw_window_frame(fb: *mut u32, frame: &WindowFrame<'_>) {
    let (x0, y0, w, h) = (frame.x0, frame.y0, frame.w, frame.h);
    let x1 = (x0 + w).min(LFB_WIDTH);
    let y1 = (y0 + h).min(LFB_HEIGHT);
    if x1 <= x0 + 8 || y1 <= y0 + 28 {
        return;
    }
    // Drop shadow
    let sx1 = (x1 + 5).min(LFB_WIDTH);
    let sy1 = (y1 + 5).min(LFB_HEIGHT);
    for y in (y0 + 5).min(LFB_HEIGHT)..sy1 {
        let row = y * LFB_WIDTH;
        for x in (x0 + 5).min(LFB_WIDTH)..sx1 {
            let cur = core::ptr::read_volatile(fb.add(row + x));
            write_volatile(fb.add(row + x), blend_shadow(cur));
        }
    }
    let title_h = 24usize;
    for y in y0..y1 {
        let row = y * LFB_WIDTH;
        let by = y < y0 + 2 || y + 2 >= y1;
        let is_title = y < y0 + title_h;
        for x in x0..x1 {
            let bx = x < x0 + 2 || x + 2 >= x1;
            let px = if bx || by {
                frame.border
            } else if is_title {
                frame.title_bg
            } else {
                frame.bg
            };
            write_volatile(fb.add(row + x), px);
        }
    }
    draw_text(fb, x0 + 10, y0 + 8, frame.title, 0x00ff_ffff);
}

unsafe fn draw_cursor(fb: *mut u32, cx: usize, cy: usize) {
    const ARROW: [u16; 12] = [
        0b1000_0000_0000,
        0b1100_0000_0000,
        0b1110_0000_0000,
        0b1111_0000_0000,
        0b1111_1000_0000,
        0b1111_1100_0000,
        0b1111_1110_0000,
        0b1111_1000_0000,
        0b1101_1000_0000,
        0b1000_1100_0000,
        0b0000_1100_0000,
        0b0000_0000_0000,
    ];
    for (dy, mask) in ARROW.iter().enumerate() {
        let py = cy + dy;
        if py >= LFB_HEIGHT {
            break;
        }
        let row = py * LFB_WIDTH;
        for dx in 0..12usize {
            let px = cx + dx;
            if px >= LFB_WIDTH {
                break;
            }
            if (mask & (0x800 >> dx)) != 0 {
                write_volatile(fb.add(row + px), 0x00ff_ffff);
            }
        }
    }
}

/// Composite interactive 800x600 desktop (Taskbar + Terminal Window + Cartridge Window + Arrow Cursor).
pub(crate) fn composite_desktop(memory: &mut Memory, scene: &DesktopScene) -> Result<u32, i64> {
    let bar0 = find_bga_bar0().ok_or(ENODEV)?;
    if !BGA_ACTIVE.swap(true, Ordering::AcqRel) {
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
        writeln!(
            Serial,
            "lfb: desktop bga id={vbe_id:#x} bar0={bar0:#x} mode=800x600x32"
        )
        .ok();
    }

    memory.map_hw_mmio(Some(bar0));
    let fb = HW_LFB_VADDR as *mut u32;

    unsafe {
        // 1. Background gradient + top taskbar
        for y in 0..LFB_HEIGHT {
            let base = if y < 28 {
                0x0013_1b31u32
            } else {
                let g = 16 + ((y * 22) / LFB_HEIGHT) as u32;
                let b = 32 + ((y * 40) / LFB_HEIGHT) as u32;
                (11u32 << 16) | (g << 8) | b
            };
            let row = y * LFB_WIDTH;
            for x in 0..LFB_WIDTH {
                write_volatile(fb.add(row + x), base);
            }
        }
        draw_text(
            fb,
            14,
            10,
            b"QIANOS 800X600 DESKTOP | MOUSE + KB",
            0x0038_bdf8,
        );

        let draw_term = |is_focused: bool| {
            let x = usize::from(scene.term_x);
            let y = usize::from(scene.term_y);
            let w = usize::from(scene.term_w);
            let h = usize::from(scene.term_h);
            draw_window_frame(
                fb,
                &WindowFrame {
                    x0: x,
                    y0: y,
                    w,
                    h,
                    title: b"TERMINAL /BIN/SH",
                    bg: 0x000f_172a,
                    title_bg: if is_focused { 0x001e_3a5f } else { 0x001e_293b },
                    border: if is_focused { 0x0038_bdf8 } else { 0x0047_5569 },
                },
            );
            let mut line_y = y + 32;
            let mut start = 0usize;
            for i in 0..scene.term_text.len() {
                let b = scene.term_text[i];
                if b == 0 || b == b'\n' {
                    if i > start && line_y + 10 < y + h {
                        draw_text(fb, x + 12, line_y, &scene.term_text[start..i], 0x004a_de80);
                        line_y += 14;
                    }
                    start = i + 1;
                    if b == 0 {
                        break;
                    }
                }
            }
        };

        let draw_game = |is_focused: bool| {
            let x = usize::from(scene.game_x);
            let y = usize::from(scene.game_y);
            let w = usize::from(scene.game_w);
            let h = usize::from(scene.game_h);
            draw_window_frame(
                fb,
                &WindowFrame {
                    x0: x,
                    y0: y,
                    w,
                    h,
                    title: b"CARTRIDGE 32X20",
                    bg: 0x0013_1b31,
                    title_bg: if is_focused { 0x003b_2566 } else { 0x001e_293b },
                    border: if is_focused { 0x00a7_8bfa } else { 0x0047_5569 },
                },
            );
            // Blit 32x20 cartridge pixels scaled 8x (256x160) inside window
            let gx = x + 14;
            let gy = y + 34;
            for cy in 0..20usize {
                for cx in 0..32usize {
                    let cidx = usize::from(scene.cart_pixels[cy * 32 + cx] & 0x0f);
                    let rgb = CONSOLE_RGB[cidx];
                    for sy in 0..8usize {
                        let py = gy + cy * 8 + sy;
                        if py >= LFB_HEIGHT || py >= y + h - 4 {
                            continue;
                        }
                        let row = py * LFB_WIDTH;
                        for sx in 0..8usize {
                            let px = gx + cx * 8 + sx;
                            if px < LFB_WIDTH && px < x + w - 4 {
                                write_volatile(fb.add(row + px), rgb);
                            }
                        }
                    }
                }
            }
        };

        // Painter's order: unfocused first, focused on top
        if scene.focused == 0 {
            draw_game(false);
            draw_term(true);
        } else {
            draw_term(false);
            draw_game(true);
        }

        draw_cursor(fb, usize::from(scene.cursor_x), usize::from(scene.cursor_y));
    }

    // Deterministic FNV-1a checksum across strided 800x600 pixels
    let mut hash = 0x811c_9dc5u32;
    for y in (0..LFB_HEIGHT).step_by(8) {
        let row = y * LFB_WIDTH;
        for x in (0..LFB_WIDTH).step_by(8) {
            let px = unsafe { core::ptr::read_volatile(fb.add(row + x)) };
            for b in px.to_le_bytes() {
                hash ^= u32::from(b);
                hash = hash.wrapping_mul(0x0100_0193);
            }
        }
    }
    Ok(hash)
}
