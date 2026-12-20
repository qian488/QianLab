//! Ring-3 Interactive 800x600 QianOS Graphical Desktop (`/bin/desktop`).
//!
//! Features:
//! - PS/2 Mouse (IRQ 12) cursor tracking, click-to-focus Z-order switching, and title-bar dragging.
//! - PS/2 Keyboard interactive graphical terminal window (`QIAN> ` prompt with live text echo).
//! - Embedded 32x20 animated Qian cartridge preview window.
//! - Press `ESC` (scancode 0x01) or type `quit` + Enter to exit cleanly.

#![no_std]
#![no_main]

use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::panic::PanicInfo;

use qian_os_userland::{
    exit, gfx_desktop, mouse_state, poll_key, serial_write, serial_write_hex32, serial_write_u64,
    set_output, sleep_ticks,
};

const STACK_SIZE: usize = 32 * 1024;

#[repr(align(16))]
#[allow(dead_code)]
struct UserStack([u8; STACK_SIZE]);

#[no_mangle]
static mut DESKTOP_STACK: UserStack = UserStack([0; STACK_SIZE]);

#[repr(C)]
struct DesktopScene {
    cursor_x: u16,
    cursor_y: u16,
    focused: u8,
    _pad: [u8; 3],
    term_x: u16,
    term_y: u16,
    term_w: u16,
    term_h: u16,
    game_x: u16,
    game_y: u16,
    game_w: u16,
    game_h: u16,
    term_text: [u8; 256],
    cart_pixels: [u8; 640],
}

struct SceneBox(UnsafeCell<DesktopScene>);
unsafe impl Sync for SceneBox {}

static SCENE: SceneBox = SceneBox(UnsafeCell::new(DesktopScene {
    cursor_x: 400,
    cursor_y: 300,
    focused: 0,
    _pad: [0; 3],
    term_x: 44,
    term_y: 56,
    term_w: 380,
    term_h: 260,
    game_x: 440,
    game_y: 120,
    game_w: 288,
    game_h: 210,
    term_text: [0; 256],
    cart_pixels: [0; 640],
}));

global_asm!(
    ".section .text.entry,\"ax\",@progbits",
    ".global _start",
    "_start:",
    "    lea rsp, [rip + DESKTOP_STACK + 32768]",
    "    and rsp, -16",
    "    call desktop_main",
    "    ud2",
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    serial_write("desktop: panic\n");
    exit(109)
}

fn scancode_to_ascii(code: u8) -> Option<u8> {
    match code {
        0x02 => Some(b'1'),
        0x03 => Some(b'2'),
        0x04 => Some(b'3'),
        0x05 => Some(b'4'),
        0x06 => Some(b'5'),
        0x07 => Some(b'6'),
        0x08 => Some(b'7'),
        0x09 => Some(b'8'),
        0x0a => Some(b'9'),
        0x0b => Some(b'0'),
        0x0c => Some(b'-'),
        0x10 => Some(b'q'),
        0x11 => Some(b'w'),
        0x12 => Some(b'e'),
        0x13 => Some(b'r'),
        0x14 => Some(b't'),
        0x15 => Some(b'y'),
        0x16 => Some(b'u'),
        0x17 => Some(b'i'),
        0x18 => Some(b'o'),
        0x19 => Some(b'p'),
        0x1e => Some(b'a'),
        0x1f => Some(b's'),
        0x20 => Some(b'd'),
        0x21 => Some(b'f'),
        0x22 => Some(b'g'),
        0x23 => Some(b'h'),
        0x24 => Some(b'j'),
        0x25 => Some(b'k'),
        0x26 => Some(b'l'),
        0x2c => Some(b'z'),
        0x2d => Some(b'x'),
        0x2e => Some(b'c'),
        0x2f => Some(b'v'),
        0x30 => Some(b'b'),
        0x31 => Some(b'n'),
        0x32 => Some(b'm'),
        0x35 => Some(b'/'),
        0x39 => Some(b' '),
        _ => None,
    }
}

fn render_cart_preview(pixels: &mut [u8; 640], frame: u32, mode: u8) {
    for y in 0..20usize {
        for x in 0..32usize {
            let border = x == 0 || y == 0 || x == 31 || y == 19;
            pixels[y * 32 + x] = if border {
                if mode == 1 {
                    11
                } else if mode == 2 {
                    13
                } else {
                    9
                }
            } else {
                0
            };
        }
    }
    match mode {
        1 => {
            // Dual wave interference pattern
            for x in 1..31usize {
                let y1 = 4 + ((x + frame as usize) % 12);
                let y2 = 15 - ((x + frame as usize * 2) % 12);
                pixels[y1 * 32 + x] = 10;
                pixels[y2 * 32 + x] = 14;
            }
        }
        2 => {
            // Crypt dungeon radar preview
            for x in 4..28usize {
                pixels[5 * 32 + x] = 8;
                pixels[14 * 32 + x] = 8;
            }
            let px = 5 + ((frame as usize * 2) % 21);
            pixels[10 * 32 + px] = 15;
            pixels[10 * 32 + 26] = 14;
            pixels[7 * 32 + 12] = 12;
        }
        _ => {
            let px = (2 + (frame as usize % 28)).min(29);
            let py = (2 + ((frame as usize / 2) % 16)).min(17);
            // Glowing comet orb + trail
            pixels[py * 32 + px] = 14;
            if px > 2 {
                pixels[py * 32 + (px - 1)] = 10;
            }
            pixels[10 * 32 + 16] = 15;
            pixels[10 * 32 + 17] = 15;
            pixels[11 * 32 + 16] = 11;
            pixels[11 * 32 + 17] = 11;
        }
    }
}

fn hit_rect(px: u16, py: u16, x: u16, y: u16, w: u16, h: u16) -> bool {
    px >= x && px < x.saturating_add(w) && py >= y && py < y.saturating_add(h)
}

#[no_mangle]
extern "C" fn desktop_main() -> ! {
    let scene = unsafe { &mut *SCENE.0.get() };
    let banner = b"QIANOS 800X600 DESKTOP\nDRAG TITLE BARS / TYPE\nQIAN> ";
    scene.term_text[..banner.len()].copy_from_slice(banner);
    let mut text_len = banner.len();
    let mut line_start = text_len;

    let (mx0, my0, _, _) = mouse_state();
    scene.cursor_x = mx0;
    scene.cursor_y = my0;
    let mut cart_mode = 0u8;
    render_cart_preview(&mut scene.cart_pixels, 0, cart_mode);

    let first_hash = gfx_desktop((scene as *const DesktopScene).cast::<u8>());
    if first_hash < 0 {
        serial_write("desktop: lfb unavailable\n");
        exit(2);
    }
    serial_write("desktop: ready hash=");
    serial_write_hex32(first_hash as u32);
    serial_write("\n");

    let mut prev_left = false;
    let mut dragging: Option<(u8, i32, i32)> = None;
    let mut frame = 1u32;
    let mut drag_events = 0u64;
    let mut key_events = 0u64;

    loop {
        let (mx, my, buttons, pkts) = mouse_state();
        let left = (buttons & 1) != 0;
        let mut dirty = mx != scene.cursor_x || my != scene.cursor_y;
        scene.cursor_x = mx;
        scene.cursor_y = my;

        if left && !prev_left {
            // Click-to-focus & start title-bar drag (check top window first!)
            let order = if scene.focused == 0 {
                [0u8, 1u8]
            } else {
                [1u8, 0u8]
            };
            for &win in &order {
                let (wx, wy, ww, wh) = if win == 0 {
                    (scene.term_x, scene.term_y, scene.term_w, scene.term_h)
                } else {
                    (scene.game_x, scene.game_y, scene.game_w, scene.game_h)
                };
                if hit_rect(mx, my, wx, wy, ww, wh) {
                    scene.focused = win;
                    dirty = true;
                    if my < wy.saturating_add(24) {
                        dragging = Some((
                            win,
                            i32::from(mx) - i32::from(wx),
                            i32::from(my) - i32::from(wy),
                        ));
                    }
                    break;
                }
            }
        } else if left {
            if let Some((win, ox, oy)) = dragging {
                let nx = (i32::from(mx) - ox).clamp(4, 720) as u16;
                let ny = (i32::from(my) - oy).clamp(30, 520) as u16;
                if win == 0 && (nx != scene.term_x || ny != scene.term_y) {
                    scene.term_x = nx;
                    scene.term_y = ny;
                    drag_events += 1;
                    dirty = true;
                } else if win == 1 && (nx != scene.game_x || ny != scene.game_y) {
                    scene.game_x = nx;
                    scene.game_y = ny;
                    drag_events += 1;
                    dirty = true;
                }
            }
        } else {
            dragging = None;
        }
        prev_left = left;

        while let Some(code) = poll_key() {
            if code == 0x01 {
                // ESC exits cleanly
                serial_write("desktop: exit pkts=");
                serial_write_u64(u64::from(pkts));
                serial_write(" drags=");
                serial_write_u64(drag_events);
                serial_write(" keys=");
                serial_write_u64(key_events);
                serial_write(" focused=");
                serial_write_u64(u64::from(scene.focused));
                serial_write(" term_x=");
                serial_write_u64(u64::from(scene.term_x));
                serial_write(" game_x=");
                serial_write_u64(u64::from(scene.game_x));
                serial_write("\n");
                let _ = set_output(360);
                exit(0);
            }
            if code == 0x0e {
                // Backspace
                if text_len > line_start {
                    text_len -= 1;
                    scene.term_text[text_len] = 0;
                    dirty = true;
                }
            } else if code == 0x1c {
                // Enter: execute built-in graphical shell commands
                let typed = &scene.term_text[line_start..text_len];
                if typed == b"quit" {
                    serial_write("desktop: quit-cmd\n");
                    let _ = set_output(360);
                    exit(0);
                }
                if typed == b"clear" {
                    scene.term_text.fill(0);
                    let prompt = b"QIAN> ";
                    scene.term_text[..prompt.len()].copy_from_slice(prompt);
                    text_len = prompt.len();
                    line_start = text_len;
                    dirty = true;
                } else {
                    let reply: &[u8] = if typed == b"help" {
                        b"\nCMD: HELP UNAME NEXT CLEAR QUIT\nQIAN> "
                    } else if typed == b"uname" {
                        b"\nQIANOS X86-64 SMP UEFI+SCANLINE\nQIAN> "
                    } else if typed == b"next" {
                        cart_mode = (cart_mode + 1) % 3;
                        b"\nCART SCENE SWITCHED\nQIAN> "
                    } else {
                        b"\nOK!\nQIAN> "
                    };
                    if text_len + reply.len() >= scene.term_text.len() - 1 {
                        scene.term_text.fill(0);
                        text_len = 0;
                    }
                    scene.term_text[text_len..text_len + reply.len()].copy_from_slice(reply);
                    text_len += reply.len();
                    line_start = text_len;
                    dirty = true;
                }
                key_events += 1;
            } else if let Some(ch) = scancode_to_ascii(code) {
                if text_len + 1 < scene.term_text.len() - 1 {
                    scene.term_text[text_len] = ch;
                    text_len += 1;
                    key_events += 1;
                    dirty = true;
                }
            }
        }

        if dirty {
            render_cart_preview(&mut scene.cart_pixels, frame, cart_mode);
            frame = frame.wrapping_add(1);
            let h = gfx_desktop((scene as *const DesktopScene).cast::<u8>());
            if h >= 0 {
                serial_write("desktop: frame=");
                serial_write_u64(u64::from(frame));
                serial_write(" hash=");
                serial_write_hex32(h as u32);
                serial_write(" cursor=");
                serial_write_u64(u64::from(scene.cursor_x));
                serial_write(",");
                serial_write_u64(u64::from(scene.cursor_y));
                serial_write(" focus=");
                serial_write_u64(u64::from(scene.focused));
                serial_write("\n");
            }
        }

        sleep_ticks(1);
    }
}
