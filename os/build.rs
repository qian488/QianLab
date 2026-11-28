use std::env;
use std::fs::{self, File};
use std::path::PathBuf;

fn main() {
    for path in ["demo.qian", "kernel.ld"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let source = fs::read_to_string("demo.qian").expect("read the bare-metal demo");
    let bytecode = qian_frontend::compile(&source).expect("compile the bare-metal demo");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build output directory"));
    let file = File::create(out.join("demo.qbc")).expect("create embedded bytecode");
    bytecode.encode(file).expect("write embedded bytecode");
}
