use core::fmt::Write;

use qian_vm::{
    Bytecode, DisplayCommand, Execution, Vm, VmError, CONSOLE_INSTRUCTIONS_PER_FRAME,
    CONSOLE_MAX_CALL_DEPTH, SCREEN_HEIGHT, SCREEN_WIDTH,
};

use crate::{halt, idle, interrupts, screen, Serial};

const CARTRIDGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cartridge.qbc"));
const REPLAY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/replay.bin"));
const TICKS_PER_FRAME: u64 = 10; // 100 Hz PIT, 10 Hz console.

pub fn boot() -> Result<(), VmError> {
    if CARTRIDGE.is_empty() {
        return Ok(());
    }

    let bytecode = Bytecode::decode_bytes(CARTRIDGE)?;
    let mut execution = Execution::start(&bytecode)?;
    let mut vm = Vm {
        max_instructions: usize::MAX,
        max_instructions_per_frame: Some(CONSOLE_INSTRUCTIONS_PER_FRAME),
        max_call_depth: CONSOLE_MAX_CALL_DEPTH,
        capture_render_events: false,
        ..Vm::default()
    };
    vm.set_display_capture(true);
    let mut pixels = [0; SCREEN_WIDTH as usize * SCREEN_HEIGHT as usize];
    let mut last_buttons = None;
    let mut last_tick = None;
    screen::console_palette();
    writeln!(Serial, "console: ready keyboard=arrows/WASD+Space").ok();
    loop {
        let buttons = if REPLAY.is_empty() {
            if let Some(start) = last_tick {
                while interrupts::ticks().wrapping_sub(start) < TICKS_PER_FRAME {
                    idle();
                }
            }
            last_tick = Some(interrupts::ticks());
            interrupts::buttons()
        } else if let Some(&buttons) = REPLAY.get(execution.frame() as usize) {
            buttons
        } else {
            writeln!(Serial, "console: replay complete").ok();
            halt();
        };
        execution.set_buttons(buttons);

        loop {
            let result = execution.step(&mut vm)?;
            let mut presented = false;
            for command in vm.drain_display() {
                match command {
                    DisplayCommand::Screen(color) => pixels.fill(color),
                    DisplayCommand::Pixel { x, y, color } => {
                        pixels[y as usize * SCREEN_WIDTH as usize + x as usize] = color;
                    }
                    DisplayCommand::Present => presented = true,
                }
            }
            for line in vm.output.drain(..) {
                writeln!(Serial, "qian: {line}").ok();
            }
            vm.events.clear();
            if presented {
                screen::show_console(&pixels);
                if !REPLAY.is_empty() || last_buttons != Some(buttons) {
                    let frame = execution.frame();
                    let hash = pixels.iter().fold(0x811c9dc5u32, |hash, &color| {
                        (hash ^ u32::from(color)).wrapping_mul(0x01000193)
                    });
                    writeln!(
                        Serial,
                        "console: frame={frame} buttons={buttons} hash={hash:08x}"
                    )
                    .ok();
                }
                last_buttons = Some(buttons);
                break;
            }
            if result.is_some() {
                if !REPLAY.is_empty() {
                    return Err(VmError(
                        "cartridge stopped before the replay finished".into(),
                    ));
                }
                writeln!(Serial, "console: cartridge stopped").ok();
                halt();
            }
        }
    }
}
