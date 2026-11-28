use crate::{Framebuffer, Rgba};
use qian_vm::{Execution, Instruction, Value, Vm};
use std::ops::Mul;

const DEFAULT_CLEAR: [f64; 4] = [0.025, 0.035, 0.07, 1.0];
const DEFAULT_COLOR: [f64; 4] = [0.25, 0.72, 1.0, 1.0];
const CORNERS: [[f64; 4]; 8] = [
    [-1.0, -1.0, 1.0, 1.0],
    [1.0, -1.0, 1.0, 1.0],
    [1.0, 1.0, 1.0, 1.0],
    [-1.0, 1.0, 1.0, 1.0],
    [1.0, -1.0, -1.0, 1.0],
    [-1.0, -1.0, -1.0, 1.0],
    [-1.0, 1.0, -1.0, 1.0],
    [1.0, 1.0, -1.0, 1.0],
];
const FACES: [([usize; 4], [f64; 3]); 6] = [
    ([0, 1, 2, 3], [1.0, 1.0, 1.0]),
    ([4, 5, 6, 7], [1.0, 0.85, 0.75]),
    ([3, 2, 7, 6], [0.75, 0.9, 1.0]),
    ([5, 4, 1, 0], [0.65, 0.75, 0.9]),
    ([1, 4, 7, 2], [0.9, 0.7, 1.0]),
    ([5, 0, 3, 6], [0.75, 1.0, 0.75]),
];

struct Cube {
    position: [f64; 3],
    rotation: [f64; 3],
    color: [f64; 4],
    size: f64,
}

struct Scene {
    cubes: Vec<Cube>,
    background: [f64; 4],
}

impl Scene {
    fn new() -> Self {
        Self {
            cubes: Vec::new(),
            background: DEFAULT_CLEAR,
        }
    }

    // These calls use the same argument order, one-based cube IDs and radians as WebGL.
    fn apply(&mut self, name: &str, arguments: &[Value]) -> Result<(), String> {
        let invalid = || format!("invalid arguments for render.{name}");
        match (name, arguments) {
            ("clear", components) => self.background = color(components).ok_or_else(invalid)?,
            ("cube", [Value::Number(x), Value::Number(y), Value::Number(z), size @ ..]) => {
                let size = match size {
                    [] => 2.0,
                    [Value::Number(size)] if *size > 0 => *size as f64,
                    [Value::Number(_)] => 2.0,
                    _ => return Err(invalid()),
                };
                self.cubes.push(Cube {
                    position: [*x as f64, *y as f64, *z as f64],
                    rotation: [0.0; 3],
                    color: DEFAULT_COLOR,
                    size,
                });
            }
            (
                "move" | "rotate",
                [Value::Number(id), Value::Number(x), Value::Number(y), Value::Number(z)],
            ) => {
                if let Some(cube) = cube_at(&mut self.cubes, *id) {
                    let coordinates = [*x as f64, *y as f64, *z as f64];
                    if name == "move" {
                        cube.position = coordinates;
                    } else {
                        cube.rotation = coordinates;
                    }
                }
            }
            ("color", [Value::Number(id), components @ ..]) => {
                let color = color(components).ok_or_else(invalid)?;
                if let Some(cube) = cube_at(&mut self.cubes, *id) {
                    cube.color = color;
                }
            }
            ("cube" | "move" | "rotate" | "color", _) => return Err(invalid()),
            _ => return Err(format!("software scenes do not support render.{name}")),
        }
        Ok(())
    }

    fn draw(&self) -> Framebuffer {
        let mut frame = Framebuffer::new(64, 64, rgba(self.background));
        let camera = Mat4::projection() * Mat4::view();
        for cube in &self.cubes {
            let [rx, ry, rz] = cube.rotation;
            let model = Mat4::translation(cube.position)
                * Mat4::rotation_x(rx)
                * Mat4::rotation_y(ry)
                * Mat4::rotation_z(rz)
                * Mat4::scale(cube.size / 2.0);
            let mvp = camera * model;
            let projected = CORNERS.map(|corner| mvp.transform(corner));
            for ([a, b, c, d], shade) in FACES {
                let color = rgba([
                    cube.color[0] * shade[0],
                    cube.color[1] * shade[1],
                    cube.color[2] * shade[2],
                    cube.color[3],
                ]);
                frame.draw_clip_triangle([projected[a], projected[b], projected[c]], color);
                frame.draw_clip_triangle([projected[a], projected[c], projected[d]], color);
            }
        }
        frame
    }
}

pub fn render_cube() -> Framebuffer {
    let mut scene = Scene::new();
    scene.cubes.push(Cube {
        position: [0.0; 3],
        rotation: [0.35, 0.8, 0.0],
        color: DEFAULT_COLOR,
        size: 3.0,
    });
    scene.draw()
}

/// Runs the Qian VM to the requested one-based present() and renders the scene.
pub fn render_qian_frame(source: &str, present: usize) -> Result<Framebuffer, String> {
    if present == 0 {
        return Err("frame numbers start at 1".into());
    }
    let bytecode = qian_frontend::compile(source).map_err(|error| error.to_string())?;
    let mut execution = Execution::start(&bytecode).map_err(|error| error.to_string())?;
    let mut scene = Scene::new();
    let mut vm = Vm {
        capture_render_events: false,
        ..Vm::default()
    };
    let mut frame = 0;
    loop {
        let state = execution.snapshot();
        let mut presented = false;
        if let Some(Instruction::Render(name, count)) = state.instruction {
            if name == "present" {
                presented = true;
            } else {
                let start = state
                    .stack
                    .len()
                    .checked_sub(*count)
                    .ok_or("render stack underflow")?;
                scene.apply(name, &state.stack[start..])?;
            }
        }
        let outcome = execution.step(&mut vm).map_err(|error| error.to_string())?;
        vm.events.clear();
        vm.output.clear();
        if presented {
            frame += 1;
            if frame == present {
                return Ok(scene.draw());
            }
        }
        if outcome.is_some() {
            return Err(format!(
                "program presented {frame} frame(s), requested frame {present}"
            ));
        }
    }
}

fn color(values: &[Value]) -> Option<[f64; 4]> {
    match values {
        [Value::Number(r), Value::Number(g), Value::Number(b)] => {
            Some([*r as f64, *g as f64, *b as f64, 1.0])
        }
        [Value::Number(r), Value::Number(g), Value::Number(b), Value::Number(a)] => {
            Some([*r as f64, *g as f64, *b as f64, *a as f64])
        }
        _ => None,
    }
    .map(|components| components.map(|value| value.clamp(0.0, 1.0)))
}

fn rgba(components: [f64; 4]) -> Rgba {
    components.map(|value| (value * 255.0).round() as u8)
}

fn cube_at(cubes: &mut [Cube], id: i64) -> Option<&mut Cube> {
    let index = usize::try_from(id).ok()?.checked_sub(1)?;
    cubes.get_mut(index)
}

#[derive(Clone, Copy)]
struct Mat4([[f64; 4]; 4]);

impl Mat4 {
    fn transform(self, column: [f64; 4]) -> [f64; 4] {
        self.0.map(|row| dot(row, column))
    }

    fn translation([x, y, z]: [f64; 3]) -> Self {
        Self([
            [1.0, 0.0, 0.0, x],
            [0.0, 1.0, 0.0, y],
            [0.0, 0.0, 1.0, z],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    fn scale(scale: f64) -> Self {
        Self([
            [scale, 0.0, 0.0, 0.0],
            [0.0, scale, 0.0, 0.0],
            [0.0, 0.0, scale, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    fn rotation_x(angle: f64) -> Self {
        let (sine, cosine) = angle.sin_cos();
        Self([
            [1.0, 0.0, 0.0, 0.0],
            [0.0, cosine, -sine, 0.0],
            [0.0, sine, cosine, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    fn rotation_y(angle: f64) -> Self {
        let (sine, cosine) = angle.sin_cos();
        Self([
            [cosine, 0.0, sine, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [-sine, 0.0, cosine, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    fn rotation_z(angle: f64) -> Self {
        let (sine, cosine) = angle.sin_cos();
        Self([
            [cosine, -sine, 0.0, 0.0],
            [sine, cosine, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    fn view() -> Self {
        // Camera at (0, 1.2, 7), oriented toward the origin with +Y as up.
        let distance = 1.2_f64.hypot(7.0);
        let sine = 1.2 / distance;
        let cosine = 7.0 / distance;
        Self([
            [1.0, 0.0, 0.0, 0.0],
            [0.0, cosine, -sine, 0.0],
            [0.0, sine, cosine, -distance],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    fn projection() -> Self {
        // 60-degree vertical FOV, square viewport, OpenGL depth convention.
        let near = 0.1;
        let far = 100.0;
        let focal = (std::f64::consts::FRAC_PI_6).tan().recip();
        Self([
            [focal, 0.0, 0.0, 0.0],
            [0.0, focal, 0.0, 0.0],
            [
                0.0,
                0.0,
                (far + near) / (near - far),
                2.0 * far * near / (near - far),
            ],
            [0.0, 0.0, -1.0, 0.0],
        ])
    }
}

impl Mul for Mat4 {
    type Output = Self;

    fn mul(self, right: Self) -> Self {
        let columns: [[f64; 4]; 4] = std::array::from_fn(|column| right.0.map(|row| row[column]));
        Self(self.0.map(|row| columns.map(|column| dot(row, column))))
    }
}

fn dot(row: [f64; 4], column: [f64; 4]) -> f64 {
    row.into_iter().zip(column).map(|(a, b)| a * b).sum()
}
