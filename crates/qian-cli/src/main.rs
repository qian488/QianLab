use qian_frontend::compile;
use qian_vm::{Bytecode, Vm, VmError};
use std::env;
use std::fs;
use std::io::{self, Write};

mod debug;
mod native;
mod replay;

fn usage() {
    eprintln!("qian run <file.qian> [--trace] [--json]\nqian debug <file.qian> [--json]\nqian compile <file.qian> -o <file.qbc>\n{}\nqian replay <file.qbc> <mask,mask,...>\nqian disasm <file.qbc>\nqian repl", native::USAGE);
}

fn main() {
    let mut args = env::args().skip(1);
    let Some(command) = args.next() else {
        usage();
        std::process::exit(2);
    };
    let result = match command.as_str() {
        "run" => {
            let Some(path) = args.next() else {
                usage();
                std::process::exit(2);
            };
            let flags: Vec<String> = args.collect();
            run_file(
                &path,
                flags.iter().any(|a| a == "--trace"),
                flags.iter().any(|a| a == "--json"),
            )
        }
        "compile" => {
            let Some(path) = args.next() else {
                usage();
                std::process::exit(2);
            };
            let mut out = None;
            while let Some(a) = args.next() {
                if a == "-o" {
                    out = args.next();
                }
            }
            let Some(out) = out else {
                eprintln!("compile requires -o <file.qbc>");
                std::process::exit(2);
            };
            compile_file(&path, &out)
        }
        "disasm" => {
            let Some(path) = args.next() else {
                usage();
                std::process::exit(2);
            };
            disasm_file(&path)
        }
        "native" => native::run(args),
        "debug" => match args.next() {
            Some(path) => match (args.next().as_deref(), args.next()) {
                (None, None) => debug::run(&path, false),
                (Some("--json"), None) => debug::run(&path, true),
                _ => Err((2, "usage: qian debug <file.qian> [--json]".into())),
            },
            None => Err((2, "usage: qian debug <file.qian> [--json]".into())),
        },
        "replay" => match (
            args.next(),
            args.next(),
            args.next().as_deref(),
            args.next(),
            args.next(),
        ) {
            (Some(path), Some(masks), None, None, None) => replay::run(&path, &masks, None),
            (Some(path), Some(masks), Some("--save"), Some(save), None) => {
                replay::run(&path, &masks, Some(&save))
            }
            _ => Err((
                2,
                "usage: qian replay <file.qbc> <mask,mask,...> [--save <v0,v1,...>]".into(),
            )),
        },
        "repl" => repl(),
        _ => {
            usage();
            std::process::exit(2);
        }
    };
    if let Err((code, msg)) = result {
        eprintln!("{}", msg);
        std::process::exit(code);
    }
}

fn read_source(path: &str) -> Result<String, (i32, String)> {
    fs::read_to_string(path).map_err(|e| (2, format!("{}: {}", path, e)))
}

fn source_error(path: &str, e: qian_frontend::FrontendError) -> (i32, String) {
    (
        3,
        format!("{}:{}:{}: {}", path, e.span.line, e.span.column, e.message),
    )
}

fn load_source(path: &str) -> Result<Bytecode, (i32, String)> {
    compile(&read_source(path)?).map_err(|e| source_error(path, e))
}

fn run_file(path: &str, trace: bool, json: bool) -> Result<(), (i32, String)> {
    let bc = load_source(path)?;
    if trace {
        eprint!("{}", bc.disassemble());
    }
    if json {
        return debug::run_events(&bc, io::BufWriter::new(io::stdout().lock()));
    }
    let mut vm = Vm::default();
    vm.run(&bc).map_err(runtime_error)?;
    for line in vm.output {
        println!("{}", line);
    }
    for event in vm.events {
        println!("event {}", event);
    }
    Ok(())
}

fn runtime_error(error: VmError) -> (i32, String) {
    (
        if error.is_resource_limit() { 5 } else { 4 },
        error.to_string(),
    )
}
fn compile_file(path: &str, out: &str) -> Result<(), (i32, String)> {
    let bc = load_source(path)?;
    let mut file = fs::File::create(out).map_err(|e| (2, e.to_string()))?;
    bc.encode(&mut file).map_err(|e| (2, e.to_string()))?;
    Ok(())
}
fn load_bytecode(path: &str) -> Result<Bytecode, (i32, String)> {
    let data = fs::read(path).map_err(|e| (2, e.to_string()))?;
    Bytecode::decode_bytes(&data).map_err(|e| (3, format!("invalid bytecode: {}", e)))
}

fn disasm_file(path: &str) -> Result<(), (i32, String)> {
    let bc = load_bytecode(path)?;
    print!("{}", bc.disassemble());
    Ok(())
}
fn repl() -> Result<(), (i32, String)> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    println!("Qian REPL. Enter expressions or declarations, Ctrl-D to exit.");
    loop {
        print!("> ");
        stdout.flush().map_err(|e| (2, e.to_string()))?;
        let mut line = String::new();
        if stdin.read_line(&mut line).map_err(|e| (2, e.to_string()))? == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        match compile(&line) {
            Ok(bc) => {
                let mut vm = Vm::default();
                match vm.run(&bc) {
                    Ok(v) => {
                        for x in vm.output {
                            println!("{}", x);
                        }
                        if v != qian_vm::Value::Null {
                            println!("{}", v);
                        }
                    }
                    Err(e) => eprintln!("runtime error: {}", e),
                }
            }
            Err(e) => eprintln!("{}", e),
        }
    }
    Ok(())
}
