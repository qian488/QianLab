use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn debug_runs_to_a_breakpoint_and_resumes_by_instruction_and_frame() {
    let source = std::env::temp_dir().join(format!("qian-debug-{}.qian", std::process::id()));
    std::fs::write(
        &source,
        "fn twice(x) { return x * 2; }\nprint(twice(21));\npresent();",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_qian"))
        .arg("debug")
        .arg(&source)
        .arg("--json")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"break twice:0\ncontinue\nstep\nframe\ncontinue\nquit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    std::fs::remove_file(source).unwrap();
    assert!(output.status.success(), "stderr: {:?}", output.stderr);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let states: Vec<_> = stdout
        .lines()
        .filter(|line| line.starts_with(r#"{"type":"vm.state""#))
        .collect();
    assert_eq!(states.len(), 6, "{stdout}");
    assert!(states[0].contains(r#""instructions":0"#));
    assert!(states[2].contains(r#""function":"twice","pc":0"#));
    assert!(states[2].contains(r#""locals":[21]"#));
    assert!(states[3].contains(r#""function":"twice","pc":1"#));
    assert!(states[3].contains(r#""stack":[21]"#));
    assert!(states[4].contains(r#""status":"paused""#));
    assert!(states[5].contains(r#""status":"finished""#));
    assert!(stdout.contains(r#"{"type":"vm.output","text":"42"}"#));
    assert!(stdout.contains(r#"{"type":"render.present","args":[]}"#));
}
