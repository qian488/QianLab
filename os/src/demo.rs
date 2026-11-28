use core::fmt::Write;

use qian_vm::{Bytecode, Vm};

use crate::Serial;

const DEMO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/demo.qbc"));

pub fn run() {
    let bytecode = Bytecode::decode_bytes(DEMO).expect("decode embedded Qian bytecode");
    let mut vm = Vm {
        max_instructions: 2048,
        max_call_depth: 32,
        ..Vm::default()
    };
    vm.run(&bytecode).expect("run embedded Qian bytecode");
    for line in &vm.output {
        writeln!(Serial, "qian-vm: result {line}").ok();
    }
}
