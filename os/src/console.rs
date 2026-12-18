use core::fmt::Write;

use qian_vm::{
    format_save_slots, Bytecode, DisplayCommand, Execution, Vm, VmError,
    CONSOLE_INSTRUCTIONS_PER_FRAME, CONSOLE_MAX_CALL_DEPTH, SAVE_SLOTS, SCREEN_HEIGHT,
    SCREEN_WIDTH,
};

use crate::{halt, idle, inb, interrupts, outb, screen, Serial};

const CARTRIDGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cartridge.qbc"));
const REPLAY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/replay.bin"));
const SAVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/save.bin"));
const TICKS_PER_FRAME: u64 = 10; // 100 Hz PIT, 10 Hz console.
const PIT_HZ: u32 = 1_193_182;

fn speaker_play(freq: u16) {
    if freq < 20 {
        speaker_stop();
        return;
    }
    let divisor = (PIT_HZ / u32::from(freq)).clamp(1, 0xffff) as u16;
    outb(0x43, 0xb6);
    outb(0x42, (divisor & 0xff) as u8);
    outb(0x42, (divisor >> 8) as u8);
    let gate = inb(0x61);
    if gate & 0x03 != 0x03 {
        outb(0x61, gate | 0x03);
    }
}

fn speaker_stop() {
    let gate = inb(0x61);
    outb(0x61, gate & !0x03);
}

pub fn boot() -> Result<(), VmError> {
    if CARTRIDGE.is_empty() {
        return Ok(());
    }

    let bytecode = Bytecode::decode_bytes(CARTRIDGE)?;
    let mut execution = Execution::start(&bytecode)?;
    if SAVE.len() == SAVE_SLOTS * 8 {
        let mut slots = [0i64; SAVE_SLOTS];
        for (slot, chunk) in slots.iter_mut().zip(SAVE.chunks_exact(8)) {
            *slot = i64::from_le_bytes(chunk.try_into().unwrap());
        }
        execution.set_save_slots(slots);
    }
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
    let mut speaker_until: Option<u64> = None;
    screen::console_palette();
    writeln!(Serial, "console: ready keyboard=arrows/WASD+Space").ok();
    loop {
        let buttons = if REPLAY.is_empty() {
            if let Some(start) = last_tick {
                while interrupts::ticks().wrapping_sub(start) < TICKS_PER_FRAME {
                    if speaker_until.is_some_and(|until| interrupts::ticks() >= until) {
                        speaker_stop();
                        speaker_until = None;
                    }
                    idle();
                }
            }
            last_tick = Some(interrupts::ticks());
            interrupts::buttons()
        } else if let Some(&buttons) = REPLAY.get(execution.frame() as usize) {
            buttons
        } else {
            let slots = execution.save_slots();
            if !SAVE.is_empty() || slots.iter().any(|&value| value != 0) {
                writeln!(Serial, "console: save={}", format_save_slots(slots)).ok();
            }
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
                    DisplayCommand::Tone { freq, duration_ms } => {
                        if REPLAY.is_empty() {
                            if freq > 0 {
                                speaker_play(freq);
                                let ticks = u64::from(duration_ms).div_ceil(10).max(1);
                                speaker_until = Some(interrupts::ticks().saturating_add(ticks));
                            } else {
                                speaker_stop();
                                speaker_until = None;
                            }
                        } else if freq > 0 {
                            writeln!(Serial, "console: tone freq={freq} ms={duration_ms}").ok();
                        }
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
                speaker_stop();
                writeln!(Serial, "console: cartridge stopped").ok();
                halt();
            }
        }
    }
}
