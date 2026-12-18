use qian_vm::{
    format_save_slots, parse_save_slots, DisplayCommand, Execution, Vm,
    CONSOLE_INSTRUCTIONS_PER_FRAME, CONSOLE_MAX_CALL_DEPTH, SCREEN_HEIGHT, SCREEN_WIDTH,
};
use std::io::{self, Write};

pub(crate) fn parse_mask(value: &str) -> Option<u8> {
    value.trim().parse::<u8>().ok().filter(|mask| *mask <= 31)
}

pub(crate) fn configure_console(vm: &mut Vm) {
    vm.max_instructions = usize::MAX;
    vm.max_instructions_per_frame = Some(CONSOLE_INSTRUCTIONS_PER_FRAME);
    vm.max_call_depth = CONSOLE_MAX_CALL_DEPTH;
}

pub(crate) fn run(path: &str, masks: &str, save: Option<&str>) -> Result<(), (i32, String)> {
    let masks = masks
        .split(',')
        .take(4097)
        .map(parse_mask)
        .collect::<Option<Vec<_>>>()
        .filter(|masks| masks.len() <= 4096)
        .ok_or((2, "provide up to 4096 button masks, each in 0..31".into()))?;
    let initial_save = match save {
        Some(text) => Some(parse_save_slots(text).map_err(|error| (2, error.to_string()))?),
        None => None,
    };
    let bytecode = super::load_bytecode(path)?;
    let mut execution = Execution::start(&bytecode).map_err(super::runtime_error)?;
    if let Some(slots) = initial_save {
        execution.set_save_slots(slots);
    }
    let mut vm = Vm {
        capture_render_events: false,
        ..Vm::default()
    };
    configure_console(&mut vm);
    vm.set_display_capture(true);
    let mut pixels = [0u8; SCREEN_WIDTH as usize * SCREEN_HEIGHT as usize];
    let mut output = io::BufWriter::new(io::stdout().lock());

    for mask in masks {
        let next_frame = execution.frame() + 1;
        execution.set_buttons(mask);
        loop {
            let stopped = execution.step(&mut vm).map_err(super::runtime_error)?;
            for command in vm.drain_display() {
                match command {
                    DisplayCommand::Screen(color) => pixels.fill(color),
                    DisplayCommand::Pixel { x, y, color } => {
                        pixels[usize::from(y) * usize::from(SCREEN_WIDTH) + usize::from(x)] = color;
                    }
                    DisplayCommand::Tone { .. } | DisplayCommand::Present => {}
                }
            }
            vm.output.clear();
            vm.events.clear();
            if execution.frame() == next_frame {
                let hash = pixels.iter().fold(0x811c9dc5u32, |hash, &color| {
                    (hash ^ u32::from(color)).wrapping_mul(0x01000193)
                });
                writeln!(
                    output,
                    "console: frame={next_frame} buttons={mask} hash={hash:08x}"
                )
                .map_err(|error| (2, error.to_string()))?;
                break;
            }
            if stopped.is_some() {
                return Err((4, "cartridge stopped before the replay finished".into()));
            }
        }
    }
    let slots = execution.save_slots();
    if initial_save.is_some() || slots.iter().any(|&value| value != 0) {
        writeln!(output, "console: save={}", format_save_slots(slots))
            .map_err(|error| (2, error.to_string()))?;
    }
    output.flush().map_err(|error| (2, error.to_string()))
}
