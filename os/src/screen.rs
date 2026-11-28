use qian_vm::{SCREEN_HEIGHT, SCREEN_WIDTH};

use crate::outb;

const WIDTH: i32 = 320;
const HEIGHT: i32 = 200;
const SIZE: i32 = 16;
const STEP: i32 = 8;
const BACKGROUND: u8 = 1;
const COLORS: [u8; 2] = [12, 14];
const VGA: usize = 0xa0000;
const SCALE: usize = 10;

pub fn console_palette() {
    // Convert the console's RGB levels 00/55/aa/ff to 6-bit VGA DAC levels.
    let levels = [0, 21, 42, 63];
    let palette = [
        [0, 0, 0],
        [0, 0, 2],
        [0, 2, 0],
        [0, 2, 2],
        [2, 0, 0],
        [2, 0, 2],
        [2, 1, 0],
        [2, 2, 2],
        [1, 1, 1],
        [1, 1, 3],
        [1, 3, 1],
        [1, 3, 3],
        [3, 1, 1],
        [3, 1, 3],
        [3, 3, 1],
        [3, 3, 3],
    ];
    outb(0x3c8, 0);
    for color in palette {
        for component in color {
            outb(0x3c9, levels[component]);
        }
    }
}

pub fn show_console(pixels: &[u8; SCREEN_WIDTH as usize * SCREEN_HEIGHT as usize]) {
    for (y, row) in pixels
        .as_chunks::<{ SCREEN_WIDTH as usize }>()
        .0
        .iter()
        .enumerate()
    {
        let mut scaled = [0; WIDTH as usize];
        for (&color, segment) in row.iter().zip(scaled.as_chunks_mut::<SCALE>().0) {
            segment.fill(color);
        }
        for line in 0..SCALE {
            let address = VGA + (y * SCALE + line) * WIDTH as usize;
            for (x, &color) in scaled.iter().enumerate() {
                unsafe { ((address + x) as *mut u8).write_volatile(color) };
            }
        }
    }
}

pub struct Cursor {
    pub x: i32,
    pub y: i32,
    pub color: u8,
}

impl Cursor {
    pub fn draw() -> Self {
        paint(0, 0, WIDTH, HEIGHT, BACKGROUND);
        let cursor = Self {
            x: (WIDTH - SIZE) / 2,
            y: (HEIGHT - SIZE) / 2,
            color: COLORS[0],
        };
        paint(cursor.x, cursor.y, SIZE, SIZE, cursor.color);
        cursor
    }

    pub fn handle_key(&mut self, code: u8) -> bool {
        let old = (self.x, self.y);
        match code {
            0x48 | 0x11 => self.y = (self.y - STEP).max(0),
            0x50 | 0x1f => self.y = (self.y + STEP).min(HEIGHT - SIZE),
            0x4b | 0x1e => self.x = (self.x - STEP).max(0),
            0x4d | 0x20 => self.x = (self.x + STEP).min(WIDTH - SIZE),
            0x39 => {
                self.color = if self.color == COLORS[0] {
                    COLORS[1]
                } else {
                    COLORS[0]
                }
            }
            _ => return false,
        }
        paint(old.0, old.1, SIZE, SIZE, BACKGROUND);
        paint(self.x, self.y, SIZE, SIZE, self.color);
        true
    }
}

fn paint(x: i32, y: i32, width: i32, height: i32, color: u8) {
    for row in y..y + height {
        for column in x..x + width {
            let address = VGA + (row * WIDTH + column) as usize;
            unsafe { (address as *mut u8).write_volatile(color) };
        }
    }
}
