const WIDTH: i32 = 320;
const HEIGHT: i32 = 200;
const SIZE: i32 = 16;
const STEP: i32 = 8;
const BACKGROUND: u8 = 1;
const COLORS: [u8; 2] = [12, 14];
const VGA: usize = 0xa0000;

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
