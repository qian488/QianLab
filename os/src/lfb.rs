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

#[inline]
fn rdtsc() -> u64 {
    let low: u32;
    let high: u32;
    unsafe {
        asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags));
    }
    (u64::from(high) << 32) | u64::from(low)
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

fn draw_text_scanline(
    line: &mut [u32; LFB_WIDTH],
    y: usize,
    x0: usize,
    y0: usize,
    text: &[u8],
    color: u32,
) {
    if y < y0 || y >= y0 + 8 {
        return;
    }
    let gy = y - y0;
    let mut cx = x0;
    for &ch in text {
        if ch == 0 || ch == b'\n' || cx + 8 > LFB_WIDTH {
            break;
        }
        let bits = glyph8x8(ch)[gy];
        if bits != 0 {
            for rx in 0..8usize {
                if (bits & (0x80 >> rx)) != 0 {
                    line[cx + rx] = color;
                }
            }
        }
        cx += 8;
    }
}

fn draw_window_scanline(line: &mut [u32; LFB_WIDTH], y: usize, frame: &WindowFrame<'_>) {
    let (x0, y0, w, h) = (frame.x0, frame.y0, frame.w, frame.h);
    let x1 = (x0 + w).min(LFB_WIDTH);
    let y1 = (y0 + h).min(LFB_HEIGHT);
    if x1 <= x0 + 8 || y1 <= y0 + 28 {
        return;
    }
    // 1. Soft 5px drop shadow blended in L1-cached RAM (zero MMIO reads!)
    let sy0 = (y0 + 5).min(LFB_HEIGHT);
    let sy1 = (y1 + 5).min(LFB_HEIGHT);
    if y >= sy0 && y < sy1 {
        let sx0 = (x0 + 5).min(LFB_WIDTH);
        let sx1 = (x1 + 5).min(LFB_WIDTH);
        for px in &mut line[sx0..sx1] {
            *px = blend_shadow(*px);
        }
    }
    if y < y0 || y >= y1 {
        return;
    }
    // 2. Window frame, title bar, and body
    let by = y < y0 + 2 || y + 2 >= y1;
    let is_title = y < y0 + 24;
    if by {
        line[x0..x1].fill(frame.border);
    } else {
        let fill = if is_title { frame.title_bg } else { frame.bg };
        line[x0..x1].fill(fill);
        line[x0] = frame.border;
        line[x0 + 1] = frame.border;
        line[x1 - 2] = frame.border;
        line[x1 - 1] = frame.border;
    }
    draw_text_scanline(line, y, x0 + 10, y0 + 8, frame.title, 0x00ff_ffff);
}

fn draw_term_scanline(
    line: &mut [u32; LFB_WIDTH],
    y: usize,
    scene: &DesktopScene,
    is_focused: bool,
) {
    let x = usize::from(scene.term_x);
    let wy = usize::from(scene.term_y);
    let w = usize::from(scene.term_w);
    let h = usize::from(scene.term_h);
    draw_window_scanline(
        line,
        y,
        &WindowFrame {
            x0: x,
            y0: wy,
            w,
            h,
            title: b"TERMINAL /BIN/SH",
            bg: 0x000f_172a,
            title_bg: if is_focused { 0x001e_3a5f } else { 0x001e_293b },
            border: if is_focused { 0x0038_bdf8 } else { 0x0047_5569 },
        },
    );
    if y < wy + 32 || y >= wy + h {
        return;
    }
    let mut line_y = wy + 32;
    let mut start = 0usize;
    for i in 0..scene.term_text.len() {
        let b = scene.term_text[i];
        if b == 0 || b == b'\n' {
            if i > start && line_y + 10 < wy + h && y >= line_y && y < line_y + 8 {
                draw_text_scanline(
                    line,
                    y,
                    x + 12,
                    line_y,
                    &scene.term_text[start..i],
                    0x004a_de80,
                );
                break;
            }
            line_y += 14;
            start = i + 1;
            if b == 0 || line_y > y {
                break;
            }
        }
    }
}

fn draw_game_scanline(
    line: &mut [u32; LFB_WIDTH],
    y: usize,
    scene: &DesktopScene,
    is_focused: bool,
) {
    let x = usize::from(scene.game_x);
    let wy = usize::from(scene.game_y);
    let w = usize::from(scene.game_w);
    let h = usize::from(scene.game_h);
    draw_window_scanline(
        line,
        y,
        &WindowFrame {
            x0: x,
            y0: wy,
            w,
            h,
            title: b"CARTRIDGE 32X20",
            bg: 0x0013_1b31,
            title_bg: if is_focused { 0x003b_2566 } else { 0x001e_293b },
            border: if is_focused { 0x00a7_8bfa } else { 0x0047_5569 },
        },
    );
    let gx = x + 14;
    let gy = wy + 34;
    if y >= gy && y < gy + 160 && y < wy + h.saturating_sub(4) {
        let cy = (y - gy) >> 3;
        let row_base = cy * 32;
        let max_x = LFB_WIDTH.min(x + w.saturating_sub(4));
        for cx in 0..32usize {
            let px0 = gx + (cx << 3);
            if px0 >= max_x {
                break;
            }
            let px1 = (px0 + 8).min(max_x);
            let rgb = CONSOLE_RGB[usize::from(scene.cart_pixels[row_base + cx] & 0x0f)];
            line[px0..px1].fill(rgb);
        }
    }
}

fn draw_cursor_scanline(line: &mut [u32; LFB_WIDTH], y: usize, cx: usize, cy: usize) {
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
    if y < cy || y >= cy + ARROW.len() {
        return;
    }
    let mask = ARROW[y - cy];
    for dx in 0..12usize {
        let px = cx + dx;
        if px >= LFB_WIDTH {
            break;
        }
        if (mask & (0x800 >> dx)) != 0 {
            line[px] = 0x00ff_ffff;
        }
    }
}

/// Composite interactive 800x600 desktop via zero-MMIO-read L1 scanline buffer + 64-bit burst flush.
pub(crate) fn composite_desktop(memory: &mut Memory, scene: &DesktopScene) -> Result<u32, i64> {
    let bar0 = find_bga_bar0().ok_or(ENODEV)?;
    let first_frame = !BGA_ACTIVE.swap(true, Ordering::AcqRel);
    let mut vbe_id = 0u16;
    if first_frame {
        vbe_id = unsafe { bga_read(VBE_DISPI_INDEX_ID) };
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
    }

    memory.map_hw_mmio(Some(bar0));
    let fb64 = HW_LFB_VADDR as *mut u64;
    let start_tsc = rdtsc();
    let mut line = [0u32; LFB_WIDTH];
    let mut hash = 0x811c_9dc5u32;
    let cx = usize::from(scene.cursor_x);
    let cy = usize::from(scene.cursor_y);

    for y in 0..LFB_HEIGHT {
        // 1. Background gradient / taskbar in L1 RAM
        let base = if y < 28 {
            0x0013_1b31u32
        } else {
            let g = 16 + ((y * 22) / LFB_HEIGHT) as u32;
            let b = 32 + ((y * 40) / LFB_HEIGHT) as u32;
            (11u32 << 16) | (g << 8) | b
        };
        line.fill(base);
        if (10..18).contains(&y) {
            draw_text_scanline(
                &mut line,
                y,
                14,
                10,
                b"QIANOS 800X600 DESKTOP | SCANLINE 64B",
                0x0038_bdf8,
            );
        }

        // 2. Painter's order windows in L1 RAM (zero overdraw to MMIO VRAM!)
        if scene.focused == 0 {
            draw_game_scanline(&mut line, y, scene, false);
            draw_term_scanline(&mut line, y, scene, true);
        } else {
            draw_term_scanline(&mut line, y, scene, false);
            draw_game_scanline(&mut line, y, scene, true);
        }

        // 3. Mouse cursor
        draw_cursor_scanline(&mut line, y, cx, cy);

        // 4. Deterministic FNV-1a checksum in L1 RAM (zero MMIO reads!)
        if (y & 7) == 0 {
            for x in (0..LFB_WIDTH).step_by(8) {
                for b in line[x].to_le_bytes() {
                    hash ^= u32::from(b);
                    hash = hash.wrapping_mul(0x0100_0193);
                }
            }
        }

        // 5. Single 64-bit burst flush (2 pixels per MMIO write, zero overdraw)
        let row64 = y * (LFB_WIDTH / 2);
        let src64 = line.as_ptr().cast::<u64>();
        unsafe {
            for i in 0..(LFB_WIDTH / 2) {
                write_volatile(fb64.add(row64 + i), core::ptr::read_unaligned(src64.add(i)));
            }
        }
    }

    let elapsed_tsc = rdtsc().wrapping_sub(start_tsc);
    if first_frame {
        writeln!(
            Serial,
            "lfb: desktop bga id={vbe_id:#x} bar0={bar0:#x} mode=800x600x32 scanline_tsc={elapsed_tsc}"
        )
        .ok();
    }
    Ok(hash)
}
