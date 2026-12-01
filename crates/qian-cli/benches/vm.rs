use std::hint::black_box;
use std::time::Instant;

use qian_frontend::compile;
use qian_vm::{Bytecode, Execution, Vm};

const WARMUPS: usize = 5;
const SAMPLES: usize = 30;

struct Workload {
    name: &'static str,
    source: &'static str,
    expected: &'static str,
}

const WORKLOADS: &[Workload] = &[
    Workload {
        name: "integer-loop",
        source: "
            let i = 0;
            let total = 0;
            while i < 50000 {
                total = total + i;
                i = i + 1;
            }
            print(total);
        ",
        expected: "1249975000",
    },
    Workload {
        name: "function-call",
        source: "
            fn add(total, value) { return total + value; }
            let i = 0;
            let total = 0;
            while i < 50000 {
                total = add(total, i);
                i = i + 1;
            }
            print(total);
        ",
        expected: "1249975000",
    },
    Workload {
        name: "collections",
        source: "
            let i = 0;
            let total = 0;
            while i < 50000 {
                let pair = [i, 2];
                let entry = {values: pair};
                total = total + entry.values[0] + entry.values[1];
                i = i + 1;
            }
            print(total);
        ",
        expected: "1250075000",
    },
];

fn run(bytecode: &Bytecode, expected: &str) -> (u128, usize) {
    let mut vm = Vm {
        max_instructions: 4_000_000,
        capture_render_events: false,
        ..Vm::default()
    };
    let mut execution = Execution::start(black_box(bytecode)).expect("start benchmark bytecode");
    let start = Instant::now();
    loop {
        if execution
            .step(&mut vm)
            .expect("execute benchmark")
            .is_some()
        {
            break;
        }
    }
    let elapsed = start.elapsed().as_nanos();
    assert_eq!(vm.output, [expected]);
    (elapsed, execution.snapshot().instructions)
}

fn main() {
    let filter = std::env::args().skip(1).find(|arg| arg != "--bench");
    let mut measured = false;
    println!("workload,instructions,samples,median_ns,p95_ns,instructions_per_second");
    for workload in WORKLOADS {
        if filter.as_deref().is_some_and(|name| name != workload.name) {
            continue;
        }
        measured = true;
        let bytecode = compile(workload.source).expect("compile benchmark workload");
        let (_, instructions) = run(&bytecode, workload.expected);
        for _ in 1..WARMUPS {
            assert_eq!(run(&bytecode, workload.expected).1, instructions);
        }
        let mut times = [0; SAMPLES];
        for elapsed in &mut times {
            let (duration, executed) = run(&bytecode, workload.expected);
            assert_eq!(executed, instructions);
            *elapsed = duration;
        }
        times.sort_unstable();
        let median = (times[SAMPLES / 2 - 1] + times[SAMPLES / 2]) / 2;
        let p95 = times[(95 * SAMPLES).div_ceil(100) - 1];
        let throughput = instructions as f64 * 1e9 / median as f64;
        println!(
            "{},{instructions},{SAMPLES},{median},{p95},{throughput:.0}",
            workload.name,
        );
    }
    assert!(
        measured,
        "expected integer-loop, function-call, or collections"
    );
}
