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
                "usage: qian-raster [--vga16] triangles <out.ppm> | cube <out.ppm> | scene <source.qian> <frame> <out.ppm>"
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
