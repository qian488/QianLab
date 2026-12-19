/**
 * Client-side QianOS serial log parser & deterministic page-reclaim policy tracer.
 */

function parseKv(text) {
  const out = {};
  const re = /([a-zA-Z0-9_-]+)=([^\s]+)/g;
  let m;
  while ((m = re.exec(text)) !== null) {
    out[m[1]] = m[2];
  }
  return out;
}

export function parseUploadedSmpLog(text, filename) {
  const lines = text.split(/\r?\n/);
  const events = [];
  let pagesBefore = null;
  let pagesAfter = null;
  let offLockStorage = 0;
  let cowOps = 0;
  let shootdowns = 0;
  let dispatches = 0;

  for (let i = 0; i < lines.length; i += 1) {
    const raw = lines[i].trim();
    if (!raw) continue;
    const kv = parseKv(raw);
    let ev = null;

    if (raw.startsWith("smp-root: register ")) {
      ev = {
        kind: "root-register", lane: "root", cpu: 0, pid: null, root: kv.root, seq: null, lock: "runtime",
        label: `注册页表根 ${kv.root}`, detail: `incarnation=${kv.incarnation} version=0`,
      };
    } else if (raw.startsWith("smp-root: retire ")) {
      ev = {
        kind: "root-retire", lane: "root", cpu: 0, pid: null, root: kv.root, seq: null, lock: "runtime",
        label: `退役页表根 ${kv.root}`, detail: `incarnation=${kv.incarnation} version=${kv.version}`,
      };
    } else if (raw.startsWith("smp-concurrent: process dispatch ")) {
      dispatches += 1;
      ev = {
        kind: "dispatch", lane: "cpu", cpu: Number(kv.cpu), pid: Number(kv.pid), root: kv.root,
        seq: Number(kv.seq), lock: "user",
        label: `派发 PID ${kv.pid} (seq=${kv.seq})`,
        detail: `CPU ${kv.cpu} 切换 CR3=${kv.root} 进入 Ring-3`,
      };
    } else if (raw.startsWith("smp-concurrent: process stop ")) {
      const vecNames = { "0x80": "INT 0x80", "0x81": "SYSCALL", "0xe": "#PF 缺页", "0xef": "LAPIC 抢占" };
      ev = {
        kind: "stop", lane: "cpu", cpu: Number(kv.cpu), pid: Number(kv.pid), root: null,
        seq: Number(kv.seq), lock: "runtime",
        label: `陷入 ${vecNames[kv.vector] ?? kv.vector}`,
        detail: `PID ${kv.pid} seq=${kv.seq} ticks=${kv.ticks}`,
      };
    } else if (raw.startsWith("smp-concurrent: off-lock storage ")) {
      offLockStorage += 1;
      ev = {
        kind: "off-lock-storage", lane: "cpu", cpu: Number(kv.cpu), pid: Number(kv.pid), root: null,
        seq: Number(kv.seq), lock: "off-lock-storage",
        label: `锁外存储 I/O (reply=${kv.reply})`,
        detail: `CPU ${kv.cpu} 释放 RUNTIME 锁执行存储调用 seq=${kv.seq}`,
      };
    } else if (raw.startsWith("smp-cow: ")) {
      const action = raw.split(/\s+/)[1];
      if (action === "copied") cowOps += 1;
      const pid = kv.pid !== undefined ? Number(kv.pid) : null;
      const cpu = kv.cpu !== undefined ? Number(kv.cpu) : (pid === 1 ? 0 : 1);
      ev = {
        kind: `cow-${action}`, lane: "cpu", cpu, pid, root: kv.root ?? null,
        seq: kv.seq !== undefined ? Number(kv.seq) : null,
        lock: action === "copied" ? "off-lock-cow" : "runtime",
        label: `COW ${action}`, detail: raw,
      };
    } else if (raw.startsWith("smp-anon: ")) {
      const action = raw.split(/\s+/)[1];
      ev = {
        kind: `anon-${action}`, lane: "cpu", cpu: Number(kv.cpu ?? 0), pid: Number(kv.pid ?? 0),
        root: kv.root ?? null, seq: kv.seq !== undefined ? Number(kv.seq) : null,
        lock: action === "zeroed" ? "off-lock-anon" : "runtime",
        label: `匿名缺页 ${action}`, detail: raw,
      };
    } else if (raw.startsWith("smp-concurrent: vmem shootdown ")) {
      shootdowns += 1;
      ev = {
        kind: "shootdown-send", lane: "cpu", cpu: Number(kv.cpu), target: Number(kv.target),
        pid: Number(kv.pid), root: kv.root, seq: null, lock: "shootdown",
        label: `TLB Shootdown IPI → CPU ${kv.target}`, detail: raw,
      };
    } else if (raw.startsWith("smp-concurrent: vmem ack ")) {
      ev = {
        kind: "shootdown-ack", lane: "cpu", cpu: Number(kv.target), pid: Number(kv.pid),
        root: kv.root, seq: null, lock: "shootdown",
        label: `CPU ${kv.target} 回复 ${kv.ack} ACK`, detail: raw,
      };
    } else if (raw.startsWith("smp-concurrent: vmem complete ")) {
      ev = {
        kind: "shootdown-complete", lane: "cpu", cpu: Number(kv.cpu), pid: Number(kv.pid),
        root: kv.root, seq: null, lock: "runtime",
        label: `回收 ${kv.retired} 帧`, detail: raw,
      };
    } else if (raw.startsWith("smp-transaction: local-update ")) {
      ev = {
        kind: "tx-local", lane: "root", cpu: 0, pid: null, root: kv.root,
        version: Number(kv.version), seq: null, lock: "runtime",
        label: `根 ${kv.root} → v${kv.version} (${kv.op})`, detail: raw,
      };
    } else if (raw.startsWith("smp-concurrent: complete ")) {
      pagesBefore = Number(kv["pages-before"]);
      pagesAfter = Number(kv["pages-after"]);
    }

    if (ev) {
      ev.step = events.length + 1;
      ev.line = i + 1;
      ev.raw = raw;
      events.push(ev);
    }
  }

  if (events.length === 0) {
    throw new Error(`未在 ${filename} 中识别到 QianOS SMP 串口事件（需包含 smp-concurrent: 等记录）。`);
  }

  return {
    id: `uploaded-${Date.now()}`,
    title: `导入日志 · ${filename}`,
    subtitle: `共解析 ${events.length} 条真实 QEMU 内核事件`,
    cpus: 2,
    source_log: filename,
    pages_before: pagesBefore,
    pages_after: pagesAfter,
    summary: {
      events: events.length,
      dispatches,
      off_lock_storage: offLockStorage,
      cow_copies: cowOps,
      shootdowns,
    },
    events,
  };
}

/**
 * Step-by-step FIFO vs Clock simulation over an access sequence (e.g. "ABCDEBFB")
 * matching QianOS's page-reclaim-policy-test semantics.
 */
export function simulateReclaimPolicy(policy, budget, sequence) {
  const slots = []; // { page, accessed }
  let hand = 0;
  let faults = 0;
  let evictions = [];
  const rows = [];

  for (let step = 0; step < sequence.length; step += 1) {
    const page = sequence[step];
    const existing = slots.find((s) => s.page === page);
    let outcome = "hit";
    let evicted = null;

    if (existing) {
      existing.accessed = true;
    } else {
      faults += 1;
      outcome = "fault";
      if (slots.length < budget) {
        slots.push({ page, accessed: true });
      } else if (policy === "fifo") {
        evicted = slots.shift().page;
        evictions.push(evicted);
        slots.push({ page, accessed: true });
      } else {
        // Clock algorithm (second chance using hardware PTE Accessed bit)
        while (true) {
          const cand = slots[hand];
          if (!cand.accessed) {
            evicted = cand.page;
            evictions.push(evicted);
            slots[hand] = { page, accessed: true };
            hand = (hand + 1) % budget;
            break;
          }
          cand.accessed = false;
          hand = (hand + 1) % budget;
        }
      }
    }

    rows.push({
      step: step + 1,
      page,
      outcome,
      evicted,
      resident: slots.map((s) => ({ page: s.page, accessed: s.accessed })),
      hand,
    });
  }

  return { faults, evictions: evictions.join(""), rows };
}
