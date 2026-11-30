use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_path(extension: &str) -> PathBuf {
    static NEXT_PATH: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT_PATH.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock must be after the Unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "qian-cli-{}-{stamp}-{index}.{extension}",
        std::process::id(),
    ))
}

fn write_source(source: &str) -> PathBuf {
    let path = temp_path("qian");
    fs::write(&path, source).expect("temporary source should be writable");
    path
}

fn run_cli(arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_qian"))
        .args(arguments)
        .output()
        .expect("qian binary should start")
}

fn remove(path: impl AsRef<Path>) {
    let _ = fs::remove_file(path);
}

#[test]
fn run_emits_program_output_and_json_events() {
    let source =
        write_source("let answer = 6 * 7;\nprint(\"answer\", answer);\nclear(0, 0, 0, 1);\n");
    let path = source.to_string_lossy().into_owned();
    let output = run_cli(&["run", &path, "--json"]);
    remove(source);

    assert!(output.status.success(), "stderr: {:?}", output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout
        .lines()
        .any(|line| line == r#"{"type":"vm.output","text":"answer 42"}"#));
    assert!(stdout
        .lines()
        .any(|line| line == r#"{"type":"render.clear","args":[0,0,0,1]}"#));
}

#[test]
fn compile_and_disassemble_round_trip() {
    let source = write_source("fn double(n) { return n * 2; }\nprint(double(21));\n");
    let bytecode = temp_path("qbc");
    let source_path = source.to_string_lossy().into_owned();
    let bytecode_path = bytecode.to_string_lossy().into_owned();

    let compiled = run_cli(&["compile", &source_path, "-o", &bytecode_path]);
    assert!(
        compiled.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    assert!(bytecode.exists());

    let disassembled = run_cli(&["disasm", &bytecode_path]);
    remove(source);
    remove(bytecode);

    assert!(
        disassembled.status.success(),
        "stderr: {:?}",
        disassembled.stderr
    );
    let stdout = String::from_utf8_lossy(&disassembled.stdout);
    assert!(stdout.contains("QBC0 format=1 isa=1 entry=0"));
    assert!(stdout.contains("function 0 main"));
    assert!(stdout.contains("function 1 double"));
}

#[test]
fn compile_errors_include_file_line_and_column() {
    let source = write_source("let x = 1;\nprint(missing);\n");
    let path = source.to_string_lossy().into_owned();
    let output = run_cli(&["run", &path]);
    remove(source);

    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(":2:7: undefined variable `missing`"),
        "{stderr}"
    );
}

#[test]
fn runtime_errors_use_exit_code_four() {
    let source = write_source("print(1 / 0);\n");
    let path = source.to_string_lossy().into_owned();
    let output = run_cli(&["run", &path]);
    remove(source);

    assert_eq!(output.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&output.stderr).contains("division by zero"));
}

#[test]
fn missing_input_file_uses_exit_code_two() {
    let path = temp_path("qian");
    let path_string = path.to_string_lossy().into_owned();
    let output = run_cli(&["run", &path_string]);

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains(&path_string));
}

#[test]
fn run_supports_typed_collection_scripts() {
    let source = write_source(
        "fn total(values: array): number { return values[0] + values[1]; }\n\
         let sample: object = {values: push([19], 23)};\n\
         print(total(sample.values));\n",
    );
    let path = source.to_string_lossy().into_owned();
    let output = run_cli(&["run", &path]);
    remove(source);

    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "42");
}

#[test]
fn type_errors_are_reported_before_execution() {
    let source = write_source("print(42);\nlet value: array = false;\n");
    let path = source.to_string_lossy().into_owned();
    let output = run_cli(&["run", &path]);
    remove(source);

    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(":2:20: expected array, got bool"),
        "{stderr}"
    );
}
