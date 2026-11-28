mod scene;

pub use scene::{render_cube, render_qian_frame};

use std::io::{self, Write};

pub type Rgba = [u8; 4];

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

    fn rasterize(&mut self, mut vertices: [ScreenVertex; 3], color: Rgba) {
        let area = edge(vertices[0], vertices[1], vertices[2].x, vertices[2].y);
        if area == 0 {
            return;
        }
        if area < 0 {
            vertices.swap(1, 2);
        }
        let [a, b, c] = vertices;
        let area = area.abs() as f64;
        let edges = [(b, c), (c, a), (a, b)];
        // With +y down, top edges go right and left edges go up.
        let inclusive =
            edges.map(|(start, end)| end.y < start.y || (end.y == start.y && end.x > start.x));
        let columns = pixel_bounds([a.x, b.x, c.x], self.width);
        let rows = pixel_bounds([a.y, b.y, c.y], self.height);

        for row in rows {
            let y = row * SUBPIXEL + SUBPIXEL / 2;
            for column in columns.clone() {
                let x = column * SUBPIXEL + SUBPIXEL / 2;
                let weights = edges.map(|(start, end)| edge(start, end, x, y));
                let covered = weights
                    .into_iter()
                    .zip(inclusive)
                    .all(|(weight, inclusive)| weight > 0 || (weight == 0 && inclusive));
                if !covered {
                    continue;
                }
                let [u, v, w] = weights.map(|weight| weight as f64);
                // z/w is affine in screen space.
                let depth = ((u * a.depth + v * b.depth + w * c.depth) / area).clamp(0.0, 1.0);
                let index = row as usize * usize::from(self.width) + column as usize;
                if depth <= self.depth[index] {
                    self.depth[index] = depth;
                    self.color[index] = color;
                }
            }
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
