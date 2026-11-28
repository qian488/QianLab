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

#[test]
fn frame_trace_is_opt_in_and_reports_partial_truncated_and_failed_execution() {
    let source = std::env::temp_dir().join(format!("qian-trace-{}.qian", std::process::id()));
    std::fs::write(
        &source,
        "let x = buttons();\npresent();\nwhile x < 2000 { x = x + 1; }\npresent();\nprint(8 / 0);\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_qian"))
        .args(["debug", source.to_str().unwrap(), "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"step\ntrace frame 8\ntrace frame\ntrace frame\nquit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    std::fs::remove_file(source).unwrap();
    assert!(output.status.success(), "stderr: {:?}", output.stderr);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let traces: Vec<_> = stdout
        .lines()
        .filter(|line| line.starts_with(r#"{"type":"vm.trace""#))
        .collect();
    assert_eq!(traces.len(), 3);
    assert!(traces[0].contains(
        r#""frame":1,"buttons":8,"complete":true,"fromFrameStart":false,"truncated":false"#
    ));
    assert!(traces[1].contains(
        r#""frame":2,"buttons":0,"complete":true,"fromFrameStart":true,"truncated":true"#
    ));
    assert!(traces[2].contains(
        r#""frame":2,"buttons":0,"complete":false,"fromFrameStart":true,"truncated":false"#
    ));
    assert!(traces[2].contains(r#""error":"division by zero""#));
    assert!(stdout
        .lines()
        .last()
        .unwrap()
        .starts_with(r#"{"type":"vm.state","status":"error""#));
}
