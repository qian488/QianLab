use std::env;
use std::fs::{self, File};
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=QIAN_OS_MEMORY");
    println!("cargo:rustc-check-cfg=cfg(memory_lab)");
    if env::var_os("QIAN_OS_MEMORY").is_some() {
        println!("cargo:rustc-cfg=memory_lab");
    }
    println!("cargo:rerun-if-env-changed=QIAN_OS_SCHEDULER");
    println!("cargo:rustc-check-cfg=cfg(scheduler_lab)");
    if env::var_os("QIAN_OS_SCHEDULER").is_some() {
        println!("cargo:rustc-cfg=scheduler_lab");
    }
    println!("cargo:rerun-if-env-changed=QIAN_OS_ADVANCED");
    println!("cargo:rustc-check-cfg=cfg(advanced_lab)");
    if env::var_os("QIAN_OS_ADVANCED").is_some() {
        println!("cargo:rustc-cfg=advanced_lab");
    }
    println!("cargo:rerun-if-env-changed=QIAN_OS_KEYBOARD_CASE");
    let keyboard_case = env::var("QIAN_OS_KEYBOARD_CASE").unwrap_or_default();
    assert!(matches!(
        keyboard_case.as_str(),
        "" | "fast" | "block" | "fifo"
    ));
    println!("cargo:rustc-env=QIAN_OS_KEYBOARD_CASE={keyboard_case}");
    println!("cargo:rerun-if-env-changed=QIAN_OS_ELF_FAILURE_TEST");
    println!("cargo:rustc-check-cfg=cfg(elf_failure_test)");
    if env::var_os("QIAN_OS_ELF_FAILURE_TEST").is_some() {
        println!("cargo:rustc-cfg=elf_failure_test");
    }
    for path in ["demo.qian", "kernel.ld"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build output directory"));
    compile("demo.qian".into(), out.join("demo.qbc"));

    println!("cargo:rerun-if-env-changed=QIAN_OS_NATIVE_PROGRAMS");
    let programs = match env::var_os("QIAN_OS_NATIVE_PROGRAMS").map(PathBuf::from) {
        Some(path) => {
            println!("cargo:rerun-if-changed={}", path.display());
            fs::read(path).expect("read native programs")
        }
        None => Vec::new(),
    };
    fs::write(out.join("native-programs.bin"), programs).expect("embed native programs");
    println!("cargo:rerun-if-env-changed=QIAN_OS_ELF_PROGRAMS");
    let programs = match env::var_os("QIAN_OS_ELF_PROGRAMS").map(PathBuf::from) {
        Some(path) => {
            println!("cargo:rerun-if-changed={}", path.display());
            fs::read(path).expect("read ELF programs")
        }
        None => Vec::new(),
    };
    fs::write(out.join("elf-programs.bin"), programs).expect("embed ELF programs");
    println!("cargo:rerun-if-env-changed=QIAN_OS_INITRAMFS");
    let archive = match env::var_os("QIAN_OS_INITRAMFS").map(PathBuf::from) {
        Some(path) => {
            println!("cargo:rerun-if-changed={}", path.display());
            fs::read(path).expect("read initramfs archive")
        }
        None => Vec::new(),
    };
    fs::write(out.join("initramfs.cpio"), archive).expect("embed initramfs archive");

    println!("cargo:rerun-if-env-changed=QIAN_OS_CARTRIDGE");
    let embedded = out.join("cartridge.qbc");
    if let Some(path) = env::var_os("QIAN_OS_CARTRIDGE").map(PathBuf::from) {
        println!("cargo:rerun-if-changed={}", path.display());
        if path.extension().is_some_and(|extension| extension == "qbc") {
            let bytes = fs::read(&path).expect("read cartridge bytecode");
            qian_vm::Bytecode::decode_bytes(&bytes).expect("validate cartridge bytecode");
            fs::write(embedded, bytes).expect("embed cartridge bytecode");
        } else {
            compile(path, embedded);
        }
    } else {
        fs::write(embedded, []).expect("create empty cartridge placeholder");
    }

    println!("cargo:rerun-if-env-changed=QIAN_OS_REPLAY");
    let masks: Vec<u8> = match env::var("QIAN_OS_REPLAY") {
        Ok(masks) => masks
            .split(',')
            .map(|mask| mask.parse().expect("parse replay button mask"))
            .collect(),
        Err(_) => Vec::new(),
    };
    fs::write(out.join("replay.bin"), masks).expect("embed replay buttons");
    println!("cargo:rerun-if-env-changed=QIAN_OS_SAVE");
    let save_bytes: Vec<u8> = match env::var("QIAN_OS_SAVE") {
        Ok(text) if !text.trim().is_empty() => {
            let slots = qian_vm::parse_save_slots(&text).expect("parse QIAN_OS_SAVE slots");
            let mut bytes = Vec::with_capacity(qian_vm::SAVE_SLOTS * 8);
            for value in slots {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            bytes
        }
        _ => Vec::new(),
    };
    fs::write(out.join("save.bin"), save_bytes).expect("embed cartridge save state");
    println!("cargo:rerun-if-env-changed=QIAN_OS_SMP");
    println!("cargo:rustc-check-cfg=cfg(smp_lab)");
    println!("cargo:rerun-if-env-changed=QIAN_OS_SMP_SCHEDULER");
    println!("cargo:rerun-if-env-changed=QIAN_OS_SMP_CONCURRENT");
    println!("cargo:rerun-if-env-changed=QIAN_OS_SMP_BALANCED");
    println!("cargo:rerun-if-env-changed=QIAN_OS_SMP_PERFORMANCE");
    println!("cargo:rustc-check-cfg=cfg(smp_scheduler_lab)");
    println!("cargo:rustc-check-cfg=cfg(smp_concurrent_default)");
    println!("cargo:rustc-check-cfg=cfg(smp_balanced_default)");
    println!("cargo:rustc-check-cfg=cfg(smp_performance_lab)");
    let smp_scheduler = env::var_os("QIAN_OS_SMP_SCHEDULER").is_some();
    if smp_scheduler || env::var_os("QIAN_OS_SMP").is_some() {
        println!("cargo:rustc-cfg=smp_lab");
    }
    if smp_scheduler {
        println!("cargo:rustc-cfg=smp_scheduler_lab");
        if env::var_os("QIAN_OS_SMP_PERFORMANCE").is_some() {
            println!("cargo:rustc-cfg=smp_performance_lab");
        }
        if env::var_os("QIAN_OS_SMP_CONCURRENT").is_some() {
            println!("cargo:rustc-cfg=smp_concurrent_default");
        }
        if env::var_os("QIAN_OS_SMP_BALANCED").is_some() {
            println!("cargo:rustc-cfg=smp_balanced_default");
        }
    }
}

fn compile(path: PathBuf, output: PathBuf) {
    let source =
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let bytecode = qian_frontend::compile(&source)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let file = File::create(output).expect("create embedded bytecode");
    bytecode.encode(file).expect("write embedded bytecode");
}
