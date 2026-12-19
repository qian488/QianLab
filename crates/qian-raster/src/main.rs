use qian_raster::{render_cube, render_qian_frame, render_triangles};
use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::process::ExitCode;

fn run() -> Result<(), String> {
    let mut vga16 = false;
    let mut arguments: Vec<OsString> = Vec::new();
    for arg in env::args_os().skip(1) {
        if arg == "--vga16" {
            vga16 = true;
        } else {
            arguments.push(arg);
        }
    }
    if let [command, output] = arguments.as_slice() {
        if command == "vga64-cube" {
            let cube = render_cube();
            let pixels = cube.quantize_vga16();
            fs::write(output, &pixels).map_err(|error| error.to_string())?;
            let hash = pixels.iter().fold(0x811c_9dc5_u32, |h, &b| {
                (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
            });
            println!("vga64-cube: bytes={} hash={hash:08x}", pixels.len());
            return Ok(());
        }
    }
    if let [command, source, count, output] = arguments.as_slice() {
        if command == "console-anim" {
            let count: usize = count
                .to_str()
                .and_then(|value| value.parse().ok())
                .filter(|&n| (1..=64).contains(&n))
                .ok_or("frame count must be an integer in 1..64")?;
            let source = fs::read_to_string(source).map_err(|error| error.to_string())?;
            let mut bytes = Vec::with_capacity(count * 640);
            for frame_index in 1..=count {
                let frame = render_qian_frame(&source, frame_index)?;
                let pixels = frame.to_console_pixels();
                let hash = frame.console_frame_hash();
                println!("console-anim: frame={frame_index} hash={hash:08x}");
                bytes.extend_from_slice(&pixels);
            }
            fs::write(output, &bytes).map_err(|error| error.to_string())?;
            return Ok(());
        }
    }
    let (frame, output) = match arguments.as_slice() {
        [command, output] if command == "triangles" => (render_triangles(), output),
        [command, output] if command == "cube" => (render_cube(), output),
        [command, source, frame, output] if command == "scene" => {
            let frame = frame
                .to_str()
                .and_then(|value| value.parse().ok())
                .ok_or("frame must be a positive integer")?;
            let source = fs::read_to_string(source).map_err(|error| error.to_string())?;
            (render_qian_frame(&source, frame)?, output)
        }
        _ => {
            return Err(
                "usage: qian-raster [--vga16] triangles <out.ppm> | cube <out.ppm> | scene <source.qian> <frame> <out.ppm> | vga64-cube <out.vga> | console-anim <source.qian> <frames> <out.vga>"
                    .into(),
            )
        }
    };
    let frame = if vga16 {
        frame.quantized_vga16_framebuffer()
    } else {
        frame
    };
    let file = File::create(output).map_err(|error| error.to_string())?;
    let mut writer = BufWriter::new(file);
    frame
        .write_ppm(&mut writer)
        .map_err(|error| error.to_string())?;
    writer.flush().map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
