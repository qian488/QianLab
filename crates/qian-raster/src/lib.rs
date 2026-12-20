mod scene;

pub use scene::{render_cube, render_qian_frame};

use std::io::{self, Write};

pub type Rgba = [u8; 4];

pub const CONSOLE_WIDTH: u16 = 32;
pub const CONSOLE_HEIGHT: u16 = 20;

/// 16-color QianLab / VGA palette from `spec/console.md`.
pub const CONSOLE_PALETTE: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00],
    [0x00, 0x00, 0xaa],
    [0x00, 0xaa, 0x00],
    [0x00, 0xaa, 0xaa],
    [0xaa, 0x00, 0x00],
    [0xaa, 0x00, 0xaa],
    [0xaa, 0x55, 0x00],
    [0xaa, 0xaa, 0xaa],
    [0x55, 0x55, 0x55],
    [0x55, 0x55, 0xff],
    [0x55, 0xff, 0x55],
    [0x55, 0xff, 0xff],
    [0xff, 0x55, 0x55],
    [0xff, 0x55, 0xff],
    [0xff, 0xff, 0x55],
    [0xff, 0xff, 0xff],
];

/// Maps an RGBA color to its nearest index in the 16-color VGA console palette.
pub fn quantize_vga16(color: Rgba) -> u8 {
    let mut best_index = 0u8;
    let mut best_distance = i32::MAX;
    for (index, &[pr, pg, pb]) in CONSOLE_PALETTE.iter().enumerate() {
        let dr = i32::from(color[0]) - i32::from(pr);
        let dg = i32::from(color[1]) - i32::from(pg);
        let db = i32::from(color[2]) - i32::from(pb);
        let distance = dr * dr + dg * dg + db * db;
        if distance < best_distance {
            best_distance = distance;
            best_index = index as u8;
        }
    }
    best_index
}

const SUBPIXEL: i64 = 256;
const CLIP_PLANES: [(usize, f64); 6] = [
    (0, -1.0),
    (0, 1.0),
    (1, -1.0),
    (1, 1.0),
    (2, -1.0),
    (2, 1.0),
];

pub struct Framebuffer {
    width: u16,
    height: u16,
    color: Vec<Rgba>,
    depth: Vec<f64>,
}

#[derive(Clone, Copy)]
struct ScreenVertex {
    x: i64,
    y: i64,
    depth: f64,
}

impl Framebuffer {
    pub fn new(width: u16, height: u16, background: Rgba) -> Self {
        assert!(
            width > 0 && height > 0,
            "framebuffer dimensions must be positive"
        );
        let samples = usize::from(width) * usize::from(height);
        Self {
            width,
            height,
            color: vec![background; samples],
            depth: vec![1.0; samples],
        }
    }

    pub fn dimensions(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// Pixels in top-to-bottom, left-to-right order.
    pub fn pixels(&self) -> &[Rgba] {
        &self.color
    }

    pub fn clear(&mut self, background: Rgba) {
        self.color.fill(background);
        self.depth.fill(1.0);
    }

    /// Screen-space input uses a top-left origin and depth in 0..=1.
    pub fn draw_screen_triangle(&mut self, vertices: [[f64; 3]; 3], color: Rgba) {
        let width = f64::from(self.width);
        let height = f64::from(self.height);
        let clip = vertices.map(|[x, y, depth]| {
            [
                x / width * 2.0 - 1.0,
                1.0 - y / height * 2.0,
                depth * 2.0 - 1.0,
                1.0,
            ]
        });
        self.draw_clip_triangle(clip, color);
    }

    /// OpenGL clip-space input. Visible coordinates satisfy -w <= x, y, z <= w.
    pub fn draw_clip_triangle(&mut self, vertices: [[f64; 4]; 3], color: Rgba) {
        if !vertices
            .iter()
            .flatten()
            .all(|component| component.is_finite())
        {
            return;
        }
        let mut polygon = vertices.to_vec();
        let mut scratch = Vec::with_capacity(9);
        for plane in CLIP_PLANES {
            clip_plane(&polygon, &mut scratch, plane);
            std::mem::swap(&mut polygon, &mut scratch);
            if polygon.len() < 3 {
                return;
            }
        }

        let projected = polygon
            .into_iter()
            .filter(|vertex| vertex[3] > 0.0)
            .map(|[x, y, z, w]| ScreenVertex {
                x: to_subpixel(((x / w).clamp(-1.0, 1.0) + 1.0) * 0.5 * f64::from(self.width)),
                y: to_subpixel((1.0 - (y / w).clamp(-1.0, 1.0)) * 0.5 * f64::from(self.height)),
                depth: (z / w + 1.0) * 0.5,
            })
            .collect::<Vec<_>>();
        for edge in projected.get(1..).unwrap_or_default().windows(2) {
            self.rasterize([projected[0], edge[0], edge[1]], color);
        }
    }

    pub fn write_ppm(&self, mut output: impl Write) -> io::Result<()> {
        write!(output, "P6\n{} {}\n255\n", self.width, self.height)?;
        for pixel in &self.color {
            output.write_all(&pixel[..3])?;
        }
        Ok(())
    }

    /// Quantizes every pixel to a 0..=15 QianLab / VGA palette index.
    pub fn quantize_vga16(&self) -> Vec<u8> {
        self.color.iter().copied().map(quantize_vga16).collect()
    }

    /// Returns a copy of this framebuffer whose pixels are quantized to `CONSOLE_PALETTE`.
    pub fn quantized_vga16_framebuffer(&self) -> Self {
        let color = self
            .color
            .iter()
            .copied()
            .map(|pixel| {
                let [r, g, b] = CONSOLE_PALETTE[usize::from(quantize_vga16(pixel))];
                [r, g, b, 255]
            })
            .collect();
        Self {
            width: self.width,
            height: self.height,
            color,
            depth: self.depth.clone(),
        }
    }

    /// Downsamples at pixel centers to the 32×20 console grid and quantizes to 16 VGA colors.
    pub fn to_console_pixels(&self) -> [u8; CONSOLE_WIDTH as usize * CONSOLE_HEIGHT as usize] {
        let mut pixels = [0u8; CONSOLE_WIDTH as usize * CONSOLE_HEIGHT as usize];
        let src_w = usize::from(self.width);
        let src_h = usize::from(self.height);
        for y in 0..usize::from(CONSOLE_HEIGHT) {
            let sy = ((y * 2 + 1) * src_h) / (usize::from(CONSOLE_HEIGHT) * 2);
            let sy = sy.min(src_h - 1);
            for x in 0..usize::from(CONSOLE_WIDTH) {
                let sx = ((x * 2 + 1) * src_w) / (usize::from(CONSOLE_WIDTH) * 2);
                let sx = sx.min(src_w - 1);
                pixels[y * usize::from(CONSOLE_WIDTH) + x] =
                    quantize_vga16(self.color[sy * src_w + sx]);
            }
        }
        pixels
    }

    /// Computes the 32-bit FNV-1a hash of the 32×20 console-quantized pixels.
    pub fn console_frame_hash(&self) -> u32 {
        self.to_console_pixels()
            .into_iter()
            .fold(0x811c_9dc5_u32, |hash, byte| {
                (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
            })
    }

    fn rasterize(&mut self, mut vertices: [ScreenVertex; 3], color: Rgba) {
        let area = edge(vertices[0], vertices[1], vertices[2].x, vertices[2].y);
        if area == 0 {
            return;
        }
        if area < 0 {
            vertices.swap(1, 2);
        }
        let [a, b, c] = vertices;
        let inv_area = 1.0 / (area.abs() as f64);
        let edges = [(b, c), (c, a), (a, b)];
        // With +y down, top edges go right and left edges go up.
        // Fold top-left fill rule into a -1 bias so coverage is a single `>= 0` test.
        let bias = edges.map(|(start, end)| {
            if end.y < start.y || (end.y == start.y && end.x > start.x) {
                0i64
            } else {
                -1i64
            }
        });
        let columns = pixel_bounds([a.x, b.x, c.x], self.width);
        let rows = pixel_bounds([a.y, b.y, c.y], self.height);
        if columns.is_empty() || rows.is_empty() {
            return;
        }

        // Incremental edge steps per pixel (+SUBPIXEL in x or y):
        // edge(s, e, x, y) = (e.x - s.x)*(y - s.y) - (e.y - s.y)*(x - s.x)
        let step_x = edges.map(|(s, e)| -(e.y - s.y) * SUBPIXEL);
        let step_y = edges.map(|(s, e)| (e.x - s.x) * SUBPIXEL);

        let x0 = columns.start * SUBPIXEL + SUBPIXEL / 2;
        let y0 = rows.start * SUBPIXEL + SUBPIXEL / 2;
        let mut row_w = edges.map(|(s, e)| edge(s, e, x0, y0));
        let width = usize::from(self.width);
        let col_start = columns.start as usize;
        let col_end = columns.end as usize;

        for row in rows {
            let mut w0 = row_w[0];
            let mut w1 = row_w[1];
            let mut w2 = row_w[2];
            let row_offset = row as usize * width;
            for column in col_start..col_end {
                if ((w0 + bias[0]) | (w1 + bias[1]) | (w2 + bias[2])) >= 0 {
                    // z/w is affine in screen space.
                    let depth = ((w0 as f64 * a.depth + w1 as f64 * b.depth + w2 as f64 * c.depth)
                        * inv_area)
                        .clamp(0.0, 1.0);
                    let index = row_offset + column;
                    if depth <= self.depth[index] {
                        self.depth[index] = depth;
                        self.color[index] = color;
                    }
                }
                w0 += step_x[0];
                w1 += step_x[1];
                w2 += step_x[2];
            }
            row_w[0] += step_y[0];
            row_w[1] += step_y[1];
            row_w[2] += step_y[2];
        }
    }
}

fn clip_plane(polygon: &[[f64; 4]], result: &mut Vec<[f64; 4]>, (axis, side): (usize, f64)) {
    result.clear();
    let Some(&last) = polygon.last() else {
        return;
    };
    let distance = |vertex: [f64; 4]| vertex[3] - side * vertex[axis];
    let mut previous = last;
    let mut previous_distance = distance(previous);
    for &current in polygon {
        let current_distance = distance(current);
        let previous_inside = previous_distance >= 0.0;
        let current_inside = current_distance >= 0.0;
        if previous_inside != current_inside {
            // Use a consistent endpoint order to make shared-edge intersections identical.
            let (inside, outside, d_inside, d_outside) = if previous_inside {
                (previous, current, previous_distance, current_distance)
            } else {
                (current, previous, current_distance, previous_distance)
            };
            let t = d_inside / (d_inside - d_outside);
            let mut hit = std::array::from_fn(|column| {
                inside[column] + t * (outside[column] - inside[column])
            });
            hit[axis] = side * hit[3];
            result.push(hit);
        }
        if current_inside {
            result.push(current);
        }
        previous = current;
        previous_distance = current_distance;
    }
}

fn to_subpixel(value: f64) -> i64 {
    (value * SUBPIXEL as f64).round() as i64
}

fn edge(start: ScreenVertex, end: ScreenVertex, x: i64, y: i64) -> i64 {
    (end.x - start.x) * (y - start.y) - (end.y - start.y) * (x - start.x)
}

fn pixel_bounds(coords: [i64; 3], extent: u16) -> std::ops::Range<i64> {
    let [a, b, c] = coords;
    let extent = i64::from(extent);
    let first = a.min(b).min(c).div_euclid(SUBPIXEL).clamp(0, extent);
    let end = (a.max(b).max(c) + SUBPIXEL - 1)
        .div_euclid(SUBPIXEL)
        .clamp(0, extent);
    first..end
}

pub fn render_triangles() -> Framebuffer {
    let mut frame = Framebuffer::new(64, 64, [12, 18, 32, 255]);
    frame.draw_screen_triangle(
        [[23.0, 16.0, 0.2], [57.0, 28.0, 0.2], [39.0, 56.0, 0.2]],
        [242, 159, 70, 255],
    );
    frame.draw_screen_triangle(
        [[8.0, 8.0, 0.6], [48.0, 8.0, 0.6], [48.0, 44.0, 0.6]],
        [50, 190, 165, 255],
    );
    frame.draw_screen_triangle(
        [[8.0, 8.0, 0.6], [48.0, 44.0, 0.6], [8.0, 44.0, 0.6]],
        [37, 128, 138, 255],
    );
    frame
}
