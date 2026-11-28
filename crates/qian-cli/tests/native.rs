use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const SUM: &str = include_str!("fixtures/native-sum.qian");

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(source: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("qian-native-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("sample.qian"), source).unwrap();
        Self { dir }
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_qian"), args)
    }

    fn command(&self, program: &str, args: &[&str]) -> Output {
        Command::new(program)
            .args(args)
            .current_dir(&self.dir)
            .output()
            .unwrap_or_else(|error| panic!("could not start {program}: {error}"))
    }

    fn generate(&self) -> Output {
        self.cli(&["native", "sample.qian", "-o", "sample.asm"])
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for file in ["sample.qian", "sample.asm", "sample.o", "sample"] {
            let _ = fs::remove_file(self.dir.join(file));
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

fn success(output: Output) -> Output {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn generates_annotated_linux_x86_64_assembly() {
    let fixture = Fixture::new(SUM);
    success(fixture.generate());
    let assembly = fs::read_to_string(fixture.dir.join("sample.asm")).unwrap();
    assert!(assembly.contains("global main:function"));
    assert!(assembly.contains("; source 3:7"));
    assert!(assembly.contains("add rax, [rbp -"));
    assert!(assembly.contains("jo .integer_overflow"));
    assert!(assembly.contains("jz .ip_"));
}

#[test]
fn generates_qian_os_assembly_for_either_option_order() {
    let fixture = Fixture::new(SUM);
    let path = fixture.dir.join("sample.asm");
    success(fixture.cli(&[
        "native",
        "sample.qian",
        "-o",
        "sample.asm",
        "--target",
        "qian-os",
    ]));
    let assembly = fs::read_to_string(&path).unwrap();
    success(fixture.cli(&[
        "native",
        "sample.qian",
        "--target",
        "qian-os",
        "-o",
        "sample.asm",
    ]));
    assert_eq!(assembly, fs::read_to_string(path).unwrap());
    assert!(assembly.contains("qian_os_entry:\n    mov rbp, rsp"));
    assert!(assembly.contains("; source 3:7"));
    assert!(assembly.contains("    mov rdi, r9\n    mov eax, 2"));
    assert!(assembly.contains(".exit:\n    mov eax, 1"));
    assert_eq!(assembly.matches("    int 0x80").count(), 2);
    assert!(!assembly.contains("extern "));
    assert!(!assembly.contains("    ret\n"));
}

#[test]
fn qian_os_requires_the_frame_to_fit_in_a_single_page() {
    let mut source = String::new();
    for slot in 0..511 {
        source.push_str(&format!("let slot_{slot} = 0;\n"));
    }
    let args = [
        "native",
        "sample.qian",
        "-o",
        "sample.asm",
        "--target",
        "qian-os",
    ];
    let fits = Fixture::new(&source);
    success(fits.cli(&args));
    let assembly = fs::read_to_string(fits.dir.join("sample.asm")).unwrap();
    assert!(assembly.contains("sub rsp, 4096"));
    assert!(assembly.contains("[rbp - 4096]"));

    source.push_str("let extra = 0;\n");
    let overfull = Fixture::new(&source);
    let result = overfull.cli(&args);
    assert_eq!(result.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("QianOS stack frame exceeds 4096 bytes")
    );
    assert!(!overfull.dir.join("sample.asm").exists());
    success(overfull.generate());
}

#[test]
fn unknown_native_target_is_a_cli_usage_error() {
    let fixture = Fixture::new(SUM);
    let result = fixture.cli(&[
        "native",
        "sample.qian",
        "-o",
        "sample.asm",
        "--target",
        "unknown",
    ]);
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("unknown native target `unknown`"));
    assert!(!fixture.dir.join("sample.asm").exists());
}

#[test]
fn unsupported_source_reports_position_without_creating_assembly() {
    for (source, expected) in [
        (
            "let list = [1];",
            "sample.qian:1:12: native compilation: Array(1) is outside the native subset",
        ),
        (
            "fn f() { return 1; }\nprint(f());",
            "sample.qian:2:7: native compilation: Call(",
        ),
        (
            "print(1 / 2);",
            "sample.qian:1:7: native compilation: Div is outside the native subset",
        ),
        (
            "print(1, 2);",
            "sample.qian:1:1: native compilation: print requires one integer argument",
        ),
        (
            "while true {\n  print(1);\n}",
            "sample.qian:2:3: native compilation: a path may print at most one integer",
        ),
        (
            "let n = 1;\nlet equal = n == 2;",
            "sample.qian:2:5: native compilation: expected an integer operand",
        ),
    ] {
        let fixture = Fixture::new(source);
        let result = fixture.generate();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(3), "{source}: {stderr}");
        assert!(stderr.contains(expected), "{source}: {stderr}");
        assert!(!fixture.dir.join("sample.asm").exists());
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn linux_elf_matches_vm_and_contains_native_arithmetic_and_branches() {
    if std::env::var_os("QIAN_TEST_NATIVE_ELF").is_none() {
        return;
    }

    for (source, expected_stdout, expected_exit) in [
        (SUM, "55\n", 0),
        (
            "let value = -4; if value < -3 { print(value * 2 - 1); } else { print(0); }",
            "-9\n",
            0,
        ),
        (
            "let i = 11; while i <= 10 { i = i + 1; } print(i);",
            "11\n",
            0,
        ),
        (
            "print(-9223372036854775807 - 1);",
            "-9223372036854775808\n",
            0,
        ),
        ("if 0 { print(0); } else { print(7); }", "7\n", 0),
        ("print(9223372036854775807 + 1);", "", 4),
        ("print((-9223372036854775807 - 1) - 1);", "", 4),
        ("print(4611686018427387904 * 2);", "", 4),
        ("print(-(-9223372036854775807 - 1));", "", 4),
        ("print(1); 9223372036854775807 + 1;", "", 4),
        ("while true {}", "", 5),
    ] {
        let fixture = Fixture::new(source);
        success(fixture.generate());
        success(fixture.command("nasm", &["-f", "elf64", "sample.asm", "-o", "sample.o"]));
        success(fixture.command("cc", &["sample.o", "-o", "sample"]));
        let elf = fs::read(fixture.dir.join("sample")).unwrap();
        assert_eq!(&elf[..5], b"\x7fELF\x02");
        let vm = fixture.cli(&["run", "sample.qian"]);
        let native = fixture.command("./sample", &[]);
        assert_eq!(vm.status.code(), Some(expected_exit), "{source}");
        assert_eq!(vm.stdout, expected_stdout.as_bytes(), "{source}");
        assert_eq!(native.status.code(), vm.status.code(), "{source}");
        assert_eq!(native.stderr, vm.stderr, "{source}");
        assert_eq!(native.stdout, vm.stdout, "{source}");

        if source == SUM {
            let disassembly = success(fixture.command("objdump", &["-d", "-Mintel", "sample"]));
            let disassembly = String::from_utf8_lossy(&disassembly.stdout);
            for mnemonic in ["setle", "jo", "je"] {
                assert!(
                    disassembly
                        .split_whitespace()
                        .any(|token| token == mnemonic),
                    "{mnemonic}"
                );
            }
            assert!(disassembly
                .lines()
                .any(|line| line.contains("add ") && line.contains("rax,")));
        }
    }
}
