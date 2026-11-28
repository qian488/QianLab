use qian_frontend::compile;
use qian_vm::{Bytecode, Vm};
use std::env;
use std::fs;
use std::io::{self, Write};

fn usage() {
    eprintln!("qian run <file.qian> [--trace] [--json]\nqian compile <file.qian> -o <file.qbc>\nqian disasm <file.qbc>\nqian repl");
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

fn run_file(path: &str, trace: bool, json: bool) -> Result<(), (i32, String)> {
    let source = fs::read_to_string(path).map_err(|e| (2, format!("{}: {}", path, e)))?;
    let bc = compile(&source).map_err(|e| {
        (
            3,
            format!("{}:{}:{}: {}", path, e.span.line, e.span.column, e.message),
        )
    })?;
    let mut vm = Vm::default();
    let value = vm.run(&bc).map_err(|e| {
        let code = if e.is_resource_limit() { 5 } else { 4 };
        (code, e.to_string())
    })?;
    for line in vm.output {
        println!("{}", line);
    }
    for event in vm.events {
        if json {
            println!("{}", event);
        } else {
            println!("event {}", event);
        }
    }
    if trace {
        eprintln!("{}", bc.disassemble());
    }
    let _ = value;
    Ok(())
}
fn compile_file(path: &str, out: &str) -> Result<(), (i32, String)> {
    let source = fs::read_to_string(path).map_err(|e| (2, format!("{}: {}", path, e)))?;
    let bc = compile(&source).map_err(|e| {
        (
            3,
            format!("{}:{}:{}: {}", path, e.span.line, e.span.column, e.message),
        )
    })?;
    let mut file = fs::File::create(out).map_err(|e| (2, e.to_string()))?;
    bc.encode(&mut file).map_err(|e| (2, e.to_string()))?;
    Ok(())
}
fn disasm_file(path: &str) -> Result<(), (i32, String)> {
    let data = fs::read(path).map_err(|e| (2, e.to_string()))?;
    let bc = Bytecode::decode(&data[..]).map_err(|e| (3, format!("invalid bytecode: {}", e)))?;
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
