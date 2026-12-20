import { parseUploadedSmpLog, simulateReclaimPolicy } from "./parser.js";
import { BuddySandbox, simulateLruPolicy, simulateQfsCrash, simulateTcpDrop } from "./sandbox.js";

const $ = (id) => document.getElementById(id);

let data;
let activeView = "smp";

// SMP state
let smpScenarioIndex = 0;
let smpStep = 1;
let smpTimer = null;

// VM state
let vmMode = "pressure";
let vmStep = 1;
let vmTimer = null;
let reclaimBudget = 4;

// QFS state
let qfsStageIndex = 0;
let qfsSelectedLba = 0;

// VirtIO state
let virtioStep = 0;

// VirtIO-Net state
let netStep = 0;

// End-to-End Pipeline state
let pipeStep = 0;

// TCP / HTTP state
let tcpConnIndex = 0;
let tcpStep = 0;

// QianOS /bin/httpd Server state
let httpdMode = "single";
let httpdConnIndex = 0;
let httpdStep = 0;

// View 9: Interactive Sandboxes state
let sandboxMode = "buddy";
const buddyBox = new BuddySandbox();
let faultQfsStage = "journal-committed";
let faultTcpDropSeg = 2;
let faultTcpOoo = true;
let customVmSeq = "ABCDEBFB";
let customVmBudget = 4;

// View 10: Evolution & Live QEMU SSE Bridge state
let evoLogKey = "buddy_log";
let liveMode = "replay";
let liveSource = null;
let liveLines = [];

function showError(msg = "") {
  const el = $("loadError");
  el.hidden = !msg;
  el.textContent = msg;
}

function switchView(view) {
  activeView = view;
  for (const btn of $("viewTabs").querySelectorAll("button[data-view]")) {
    const on = btn.dataset.view === view;
    btn.classList.toggle("active", on);
    btn.setAttribute("aria-selected", String(on));
  }
  for (const id of ["smp", "vm", "qfs", "virtio", "net", "pipeline", "tcp", "httpd", "sandbox", "evolution"]) {
    $(`view-${id}`).hidden = id !== view;
  }
  if (view !== "smp") stopSmpPlay();
  if (view !== "vm") stopVmPlay();
}

/* ==================== VIEW 1: SMP ==================== */

function currentSmp() {
  return data.smp[smpScenarioIndex];
}

function stopSmpPlay() {
  if (smpTimer) {
    clearInterval(smpTimer);
    smpTimer = null;
    $("smpPlayBtn").textContent = "播放";
  }
}

function lockPillMeta(lock) {
  switch (lock) {
    case "user": return ["RING-3 USER", "pill-user"];
    case "off-lock-storage": return ["OFF-LOCK QFS/VBLK", "pill-storage"];
    case "off-lock-cow": return ["OFF-LOCK COW", "pill-cow"];
    case "off-lock-anon": return ["OFF-LOCK ANON", "pill-cow"];
    case "shootdown": return ["TLB SHOOTDOWN", "pill-shootdown"];
    default: return ["RUNTIME LOCK", "pill-runtime"];
  }
}

function populateSmpSelect() {
  const sel = $("smpScenarioSelect");
  sel.replaceChildren();
  data.smp.forEach((sc, idx) => {
    const opt = document.createElement("option");
    opt.value = String(idx);
    opt.textContent = `${sc.title} (${sc.summary.events} 步)`;
    sel.append(opt);
  });
  sel.value = String(smpScenarioIndex);
}

function renderSmpScenario() {
  stopSmpPlay();
  const sc = currentSmp();
  smpStep = 1;
  $("smpTitle").textContent = sc.title;
  $("smpSubtitle").textContent = `${sc.subtitle} · 来源：${sc.source_log}`;
  $("smpSlider").max = String(sc.events.length);
  $("smpSlider").value = "1";

  const kpis = [
    ["内核事件总数", sc.summary.events, ""],
    ["Ring-3 派发次数", sc.summary.dispatches, ""],
    ["R15 锁外存储 I/O", sc.summary.off_lock_storage, sc.summary.off_lock_storage > 0 ? "ok" : ""],
    ["锁外 COW 复制", sc.summary.cow_copies, ""],
    ["跨核 TLB Shootdown", sc.summary.shootdowns, sc.summary.shootdowns > 0 ? "accent" : ""],
    [
      "物理页基线守恒",
      sc.pages_before != null ? `${sc.pages_before} → ${sc.pages_after}` : "N/A",
      sc.pages_before != null && sc.pages_before === sc.pages_after ? "ok" : "",
    ],
  ];
  $("smpKpis").replaceChildren(...kpis.map(([label, val, cls]) => {
    const box = document.createElement("div");
    box.className = "kpi";
    box.innerHTML = `<div class="kpi-label"></div><div class="kpi-val ${cls}"></div>`;
    box.children[0].textContent = label;
    box.children[1].textContent = String(val);
    return box;
  }));

  const lane = $("smpSwimlane");
  lane.replaceChildren();
  sc.events.forEach((ev) => {
    const row = document.createElement("div");
    row.className = "swimlane-row";
    row.dataset.step = String(ev.step);
    row.setAttribute("role", "listitem");

    const colStep = document.createElement("div");
    colStep.className = "mono muted";
    colStep.textContent = `#${ev.step}`;

    const col0 = document.createElement("div");
    const col1 = document.createElement("div");
    const colRoot = document.createElement("div");

    const chip = document.createElement("span");
    chip.className = `lane-chip chip-${ev.lock}`;
    chip.textContent = ev.label;

    if (ev.lane === "root") colRoot.append(chip);
    else if (ev.cpu === 1) col1.append(chip);
    else col0.append(chip);

    row.append(colStep, col0, col1, colRoot);
    row.addEventListener("click", () => {
      stopSmpPlay();
      smpStep = ev.step;
      updateSmpStep();
    });
    lane.append(row);
  });

  updateSmpStep();
}

function updateSmpStep() {
  const sc = currentSmp();
  smpStep = Math.max(1, Math.min(smpStep, sc.events.length));
  $("smpSlider").value = String(smpStep);
  $("smpStepCounter").textContent = `${smpStep} / ${sc.events.length}`;

  const cpuState = [
    { pid: "—", root: "—", lock: "IDLE", pill: "", event: "空闲" },
    { pid: "—", root: "—", lock: "IDLE", pill: "", event: "空闲" },
  ];
  const roots = new Map();

  for (let i = 0; i < smpStep; i += 1) {
    const ev = sc.events[i];
    if (ev.kind === "root-register") {
      roots.set(ev.root, { version: 0, active: true });
    } else if (ev.kind === "root-retire") {
      roots.set(ev.root, { version: roots.get(ev.root)?.version ?? 0, active: false });
    } else if (ev.root && ev.version !== undefined) {
      const cur = roots.get(ev.root) ?? { version: 0, active: true };
      cur.version = ev.version;
      roots.set(ev.root, cur);
    }
    if (ev.lane === "cpu" && (ev.cpu === 0 || ev.cpu === 1)) {
      const [lockText, pillCls] = lockPillMeta(ev.lock);
      cpuState[ev.cpu] = {
        pid: ev.pid ?? cpuState[ev.cpu].pid,
        root: ev.root ?? cpuState[ev.cpu].root,
        lock: lockText,
        pill: pillCls,
        event: ev.label,
      };
    }
  }

  const cur = sc.events[smpStep - 1];
  [0, 1].forEach((cpu) => {
    const st = cpuState[cpu];
    $(`cpuCard${cpu}`).classList.toggle("active-step", cur.lane === "cpu" && cur.cpu === cpu);
    const pill = $(`cpu${cpu}Lock`);
    pill.textContent = st.lock;
    pill.className = `lock-pill ${st.pill}`;
    $(`cpu${cpu}Task`).textContent = `PID ${st.pid} · CR3 ${st.root}`;
    $(`cpu${cpu}Event`).textContent = st.event;
  });

  const rootList = $("smpRootList");
  rootList.replaceChildren();
  for (const [addr, info] of roots.entries()) {
    const div = document.createElement("div");
    div.className = "root-item";
    div.innerHTML = `<span>${addr}</span><span>v${info.version} · ${info.active ? "活跃" : "已退役"}</span>`;
    rootList.append(div);
  }
  if (!roots.size) {
    rootList.textContent = "等待注册页表根…";
  }

  const rows = $("smpSwimlane").children;
  for (let i = 0; i < rows.length; i += 1) {
    const isCur = i + 1 === smpStep;
    rows[i].classList.toggle("current", isCur);
    if (isCur) rows[i].scrollIntoView({ block: "nearest" });
  }

  $("smpInspectorDetail").textContent = `第 ${cur.step} 步（串口第 ${cur.line} 行）：${cur.label} — ${cur.detail}`;
  $("smpInspectorRaw").textContent = cur.raw;
}

/* ==================== VIEW 2: VM / COW / RECLAIM ==================== */

function stopVmPlay() {
  if (vmTimer) {
    clearInterval(vmTimer);
    vmTimer = null;
    $("vmPlayBtn").textContent = "播放";
  }
}

function renderVmMode() {
  stopVmPlay();
  for (const btn of $("vmModeButtons").querySelectorAll("button[data-vm-mode]")) {
    btn.classList.toggle("active", btn.dataset.vmMode === vmMode);
  }
  const isReclaim = vmMode === "reclaim";
  $("vmTracePane").hidden = isReclaim;
  $("vmReclaimPane").hidden = !isReclaim;

  if (isReclaim) {
    renderReclaimCompare();
    return;
  }

  vmStep = 1;
  const events = vmMode === "pressure" ? data.vm.pressure.events : data.vm.fork_cow.events;
  $("vmSlider").max = String(events.length);
  $("vmSlider").value = "1";
  updateVmStep();
}

function updateVmStep() {
  const events = vmMode === "pressure" ? data.vm.pressure.events : data.vm.fork_cow.events;
  vmStep = Math.max(1, Math.min(vmStep, events.length));
  $("vmSlider").value = String(vmStep);
  $("vmStepCounter").textContent = `${vmStep} / ${events.length}`;
  const ev = events[vmStep - 1];
  const stage = $("vmStage");
  stage.replaceChildren();

  if (vmMode === "pressure") {
    const memCard = document.createElement("div");
    memCard.className = "subcard";
    memCard.innerHTML = `<div class="subcard-head"><strong>3 MiB 物理帧池</strong><span class="lock-pill ${ev.free_pages === 0 ? "pill-runtime" : "pill-storage"}">${ev.free_pages} 页空闲</span></div>`;
    const list = document.createElement("div");
    list.className = "pte-list";
    const entries = Object.entries(ev.mappings);
    if (!entries.length) {
      list.innerHTML = `<div class="muted">当前无活动压测映射（物理页已全部归还）。</div>`;
    } else {
      for (const [addr, info] of entries) {
        const cls = info.state.startsWith("swapped") ? "swapped" : info.state;
        const row = document.createElement("div");
        row.className = `pte-row ${cls}`;
        row.innerHTML = `<span class="mono">${addr} (${info.type})</span><span class="mono">${info.frame ?? "—"} · ${info.state}</span>`;
        list.append(row);
      }
    }
    memCard.append(list);

    const swapCard = document.createElement("div");
    swapCard.className = "subcard";
    swapCard.innerHTML = `<div class="subcard-head"><strong>ATA Swap 换页槽（每槽 8 扇区 = 4 KiB）</strong></div>`;
    const sList = document.createElement("div");
    sList.className = "pte-list";
    for (const [slotId, slot] of Object.entries(ev.swap_slots)) {
      const row = document.createElement("div");
      row.className = `pte-row ${slot ? "swapped" : ""}`;
      row.innerHTML = `<span class="mono">Swap Slot ${slotId}</span><span class="mono">${slot ? `已存 ${slot.address} (原帧 ${slot.frame})` : "空闲"}</span>`;
      sList.append(row);
    }
    swapCard.append(sList);
    stage.append(memCard, swapCard);
  } else {
    const makeProcCard = (title, map) => {
      const card = document.createElement("div");
      card.className = "subcard";
      card.innerHTML = `<div class="subcard-head"><strong>${title}</strong><span class="mono muted">空闲页 ${ev.free_pages}</span></div>`;
      const list = document.createElement("div");
      list.className = "pte-list";
      if (!map) {
        list.innerHTML = `<div class="muted">进程未创建或已退出回收。</div>`;
      } else {
        for (const [addr, st] of Object.entries(map)) {
          const row = document.createElement("div");
          row.className = `pte-row ${st.startsWith("COW") ? "cow" : st.startsWith("private") ? "dirty" : ""}`;
          row.innerHTML = `<span class="mono">${addr}</span><span class="mono">${st}</span>`;
          list.append(row);
        }
      }
      card.append(list);
      return card;
    };
    stage.append(makeProcCard("PID 1 (Parent)", ev.p1), makeProcCard("PID 2 (Child)", ev.p2));
  }

  $("vmInspectorLabel").textContent = `第 ${ev.step} 步（串口第 ${ev.line} 行）：${ev.label}`;
  $("vmInspectorRaw").textContent = ev.raw ?? ev.detail;
}

function renderReclaimCompare() {
  for (const btn of $("reclaimBudgetButtons").querySelectorAll("button[data-budget]")) {
    btn.classList.toggle("active", Number(btn.dataset.budget) === reclaimBudget);
  }
  const summary = data.vm.reclaim_policies;
  const seq = summary.access_order;
  const box = $("reclaimCompare");
  box.replaceChildren();

  for (const policy of ["fifo", "clock"]) {
    const qemu = summary.results.find((r) => r.policy === policy && r.budget === reclaimBudget);
    const sim = simulateReclaimPolicy(policy, reclaimBudget, seq);
    const card = document.createElement("div");
    card.className = "subcard";
    card.innerHTML = `
      <div class="subcard-head">
        <strong>${policy.toUpperCase()} 淘汰策略 · 预算 ${reclaimBudget} 页</strong>
        <span class="lock-pill ${policy === "clock" && qemu.faults < 7 ? "pill-storage" : "pill-shootdown"}">
          QEMU 实测缺页 ${qemu.faults} · 重装 ${qemu.reloads}
        </span>
      </div>
      <div class="mono muted">淘汰顺序：QEMU=${qemu.evictions} / 模型=${sim.evictions} · 退出后空闲页=${qemu.free_pages_after_exit}</div>
    `;
    const table = document.createElement("table");
    table.className = "reclaim-table mono";
    table.innerHTML = `<thead><tr><th>#</th><th>访问页</th><th>结果</th><th>淘汰</th><th>常驻帧 (A位)</th></tr></thead><tbody></tbody>`;
    const tbody = table.querySelector("tbody");
    for (const row of sim.rows) {
      const tr = document.createElement("tr");
      const framesText = row.resident.map((s) => `${s.page}(${s.accessed ? "A=1" : "A=0"})`).join(" ");
      tr.innerHTML = `
        <td>${row.step}</td>
        <td><strong>${row.page}</strong></td>
        <td class="${row.outcome === "hit" ? "badge-hit" : "badge-fault"}">${row.outcome.toUpperCase()}</td>
        <td>${row.evicted ?? "—"}</td>
        <td>${framesText}</td>
      `;
      tbody.append(tr);
    }
    card.append(table);
    box.append(card);
  }
}

/* ==================== VIEW 3: QIANFS ==================== */

function renderQfs() {
  const pills = $("qfsStagePills");
  pills.replaceChildren();
  data.qfs.forEach((st, idx) => {
    const btn = document.createElement("button");
    btn.textContent = st.title;
    btn.classList.toggle("active", idx === qfsStageIndex);
    btn.addEventListener("click", () => {
      qfsStageIndex = idx;
      renderQfs();
    });
    pills.append(btn);
  });

  const stage = data.qfs[qfsStageIndex];
  $("qfsPrevBtn").disabled = qfsStageIndex === 0;
  $("qfsNextBtn").disabled = qfsStageIndex === data.qfs.length - 1;
  $("qfsStageDesc").textContent = stage.description;

  const jBadge = $("qfsJournalBadge");
  const jMap = {
    empty: ["日志空闲 (CLEAN)", "pill-storage"],
    committed: ["已提交待回放 (CRC32 OK)", "pill-shootdown"],
    "torn-uncommitted": ["残缺未提交 (CRC32 FAIL)", "pill-runtime"],
    "corrupt-data": ["数据区校验失败", "pill-runtime"],
  };
  const [jText, jCls] = jMap[stage.journal.status] ?? [stage.journal.status, ""];
  jBadge.textContent = jText;
  jBadge.className = `lock-pill ${jCls}`;

  $("qfsMetaList").innerHTML = `
    <dt>Superblock Magic</dt><dd>${stage.superblock.magic} (CRC32 ${stage.superblock.crc_ok ? "OK" : "ERR"})</dd>
    <dt>总扇区 / 日志序号</dt><dd>${stage.superblock.total_sectors} / seq=${stage.superblock.journal_seq}</dd>
    <dt>Journal Header</dt><dd>${stage.journal.magic || "(empty)"} seq=${stage.journal.seq}</dd>
    <dt>日志条目 / 目标 LBA</dt><dd>${stage.journal.entries} / [${stage.journal.targets.join(", ") || "—"}]</dd>
  `;

  $("qfsInodeCount").textContent = `${stage.inodes.length} 项`;
  const inodeList = $("qfsInodeList");
  inodeList.replaceChildren();
  for (const node of stage.inodes) {
    const div = document.createElement("div");
    div.className = "inode-item";
    let blocks = node.blocks.length ? `direct [${node.blocks.join(", ")}]` : "—";
    if (node.indirect) {
      const indCount = node.indirect_blocks?.length ?? 0;
      blocks += ` + indirect LBA ${node.indirect} → ${indCount} 块`;
    }
    div.innerHTML = `<div class="mono"><strong>${node.kind === "dir" ? "DIR" : "FILE"}</strong> #${node.ino} ${node.name} (parent=#${node.parent}, ${node.size} B, ${blocks})</div>`;
    if (node.preview) {
      const p = document.createElement("div");
      p.className = "inode-preview mono";
      p.textContent = node.preview;
      div.append(p);
    }
    inodeList.append(div);
  }

  $("qfsBootLog").textContent = stage.log.length
    ? stage.log.join("\n")
    : "（故障注入瞬间：模拟断电状态，尚未冷重启内核）";

  const map = $("qfsHeatmap");
  map.replaceChildren();
  stage.sector_types.forEach((stype, lba) => {
    const cell = document.createElement("button");
    cell.type = "button";
    cell.className = `sector-cell sec-${stype}` + (lba === qfsSelectedLba ? " selected" : "");
    cell.title = `LBA ${lba} (${stype})`;
    cell.textContent = String(lba);
    cell.addEventListener("click", () => {
      qfsSelectedLba = lba;
      renderQfsSectorDetail();
      for (const c of map.children) c.classList.toggle("selected", Number(c.textContent) === lba);
    });
    map.append(cell);
  });
  renderQfsSectorDetail();
}

function renderQfsSectorDetail() {
  const stage = data.qfs[qfsStageIndex];
  const info = stage.nonzero_sectors[String(qfsSelectedLba)];
  $("qfsSelectedLba").textContent = `当前选中 LBA ${qfsSelectedLba}`;
  if (!info) {
    $("qfsSectorOwner").textContent = stage.sector_types[qfsSelectedLba];
    $("qfsSectorHex").textContent = "(该扇区 512 字节全为 0x00)";
  } else {
    $("qfsSectorOwner").textContent = `归属：${info.owner}`;
    $("qfsSectorHex").textContent = `HEX:   ${info.hex}\nASCII: ${info.ascii}`;
  }
}

/* ==================== VIEW 4: VIRTIO-BLK ==================== */

function renderVirtio() {
  const v = data.virtio;
  const st = v.steps[virtioStep];

  const kpis = [
    ["PCI 设备 ID", v.pci.vendor_device, "accent"],
    ["PCI Slot / BAR0 I/O", `slot ${v.pci.slot} / ${v.pci.io_base}`, ""],
    ["Virtqueue 大小", `${v.pci.queue_size} slots`, ""],
    ["磁盘容量", `${v.pci.sectors} sectors (${(v.pci.sectors * 512) / 1024} KiB)`, "ok"],
    ["avail.idx / used.idx", `${st.avail_idx} / ${st.used_idx}`, "accent"],
  ];
  $("virtioKpis").replaceChildren(...kpis.map(([label, val, cls]) => {
    const box = document.createElement("div");
    box.className = "kpi";
    box.innerHTML = `<div class="kpi-label"></div><div class="kpi-val ${cls}"></div>`;
    box.children[0].textContent = label;
    box.children[1].textContent = String(val);
    return box;
  }));

  const pills = $("virtioStepPills");
  pills.replaceChildren();
  v.steps.forEach((s, idx) => {
    const btn = document.createElement("button");
    btn.textContent = `${s.step}. ${s.phase.slice(0, 14)}`;
    btn.classList.toggle("active", idx === virtioStep);
    btn.addEventListener("click", () => {
      virtioStep = idx;
      renderVirtio();
    });
    pills.append(btn);
  });

  $("virtioPrevBtn").disabled = virtioStep === 0;
  $("virtioNextBtn").disabled = virtioStep === v.steps.length - 1;

  const isActive = (idx) => st.active_descs.includes(idx);
  const availSlots = [0, 1, 2, 3].map((i) => `<div class="ring-slot mono ${i < st.avail_idx ? "filled" : ""}">[${i}] ${i < st.avail_idx ? `head=${i === 0 ? 0 : 0}` : "—"}</div>`).join("");
  const usedSlots = [0, 1, 2, 3].map((i) => `<div class="ring-slot mono ${i < st.used_idx ? "filled" : ""}">[${i}] ${i < st.used_idx ? "OK" : "—"}</div>`).join("");

  $("virtioDiagram").innerHTML = `
    <div class="subcard">
      <div class="subcard-head"><strong>Descriptor Table（描述符链）</strong></div>
      <div class="desc-node mono ${isActive(0) ? "active" : ""}"><strong>Desc[0]</strong> Request Header (16 B)<br/>flags=NEXT → next=1</div>
      <div class="desc-node mono ${isActive(1) ? "active" : ""}"><strong>Desc[1]</strong> DMA Bounce (4096 B)<br/>flags=${st.ring_action === "readback" ? "NEXT|WRITE" : "NEXT"} → next=2</div>
      <div class="desc-node mono ${isActive(2) ? "active" : ""}"><strong>Desc[2]</strong> Status Byte (1 B)<br/>flags=WRITE → ${st.used_idx > 0 ? "0x00 (OK)" : "pending"}</div>
    </div>
    <div class="subcard">
      <div class="subcard-head"><strong>Available Ring（驱动提交）</strong><span class="mono">idx=${st.avail_idx}</span></div>
      <div class="muted">Driver 写入链头并敲响 I/O 端口 <code>0xc010 (QUEUE_NOTIFY)</code></div>
      <div class="ring-slots">${availSlots}</div>
    </div>
    <div class="subcard">
      <div class="subcard-head"><strong>Used Ring（设备 DMA 完成）</strong><span class="mono">idx=${st.used_idx}</span></div>
      <div class="muted">QEMU VirtIO 后端完成 DMA 后回写 <code>used.idx</code></div>
      <div class="ring-slots">${usedSlots}</div>
    </div>
  `;

  $("virtioPhaseTitle").textContent = `步骤 ${st.step} / ${v.steps.length} · ${st.phase}`;
  $("virtioPhaseDesc").textContent = st.desc;
  const logLines = st.ring_action === "readback" ? v.logs.cold_read : v.logs.write;
  $("virtioLogBox").textContent = logLines.join("\n");
}

/* ==================== VIEW 5: VIRTIO-NET ==================== */

function renderNet() {
  const n = data.net;
  if (!n || !n.packets.length) return;
  const pkt = n.packets[netStep];

  const kpis = [
    ["PCI 网卡 ID", n.pci.vendor_device, "accent"],
    ["Guest MAC / IP", `${n.pci.mac} · ${n.pci.local_ip}`, ""],
    ["Gateway ARP 解析", `${n.pci.gateway_ip} → ${n.pci.gateway_mac}`, "ok"],
    ["RX / TX Virtqueue", `RX used=${pkt.rx_used} · TX used=${pkt.tx_used}`, "accent"],
  ];
  $("netKpis").replaceChildren(...kpis.map(([label, val, cls]) => {
    const box = document.createElement("div");
    box.className = "kpi";
    box.innerHTML = `<div class="kpi-label"></div><div class="kpi-val ${cls}"></div>`;
    box.children[0].textContent = label;
    box.children[1].textContent = String(val);
    return box;
  }));

  const pills = $("netPacketPills");
  pills.replaceChildren();
  n.packets.forEach((p, idx) => {
    const btn = document.createElement("button");
    btn.textContent = `${p.step}. ${p.dir} ${p.proto}`;
    btn.classList.toggle("active", idx === netStep);
    btn.addEventListener("click", () => {
      netStep = idx;
      renderNet();
    });
    pills.append(btn);
  });

  $("netPrevBtn").disabled = netStep === 0;
  $("netNextBtn").disabled = netStep === n.packets.length - 1;
  $("netPacketTitle").textContent = pkt.summary;
  const badge = $("netDirBadge");
  badge.textContent = `${pkt.dir} · ${pkt.proto}`;
  badge.className = `lock-pill ${pkt.dir === "TX" ? "pill-shootdown" : "pill-storage"}`;

  const layers = $("netLayers");
  layers.replaceChildren();
  for (const layer of pkt.layers) {
    const div = document.createElement("div");
    div.className = "net-layer mono";
    const strong = document.createElement("strong");
    strong.textContent = layer.name;
    const text = document.createElement("span");
    text.textContent = layer.fields;
    div.append(strong, text);
    layers.append(div);
  }
  $("netPayload").textContent = `Payload: ${pkt.payload}`;
  $("netLogBox").textContent = n.log.map((l, i) => (i + 1 === pkt.line ? `>> ${l}` : `   ${l}`)).join("\n");
}

/* ==================== VIEW 6: END-TO-END PIPELINE ==================== */

function renderPipeline() {
  const p = data.pipeline;
  if (!p || !p.stages.length) return;
  const st = p.stages[pipeStep];

  const kpis = [
    ["网络拉取原生 ELF", `${p.metrics.native_bytes} B (间接块)`, "accent"],
    ["网络拉取现代 Qian 卡带", `${p.metrics.comet_bytes} B (comet.qbc)`, ""],
    ["离线 VM 终帧三端校验", `hash=${p.metrics.final_hash}`, "ok"],
    ["两轮冷启动物理页守恒", p.metrics.pages, "ok"],
  ];
  $("pipeKpis").replaceChildren(...kpis.map(([label, val, cls]) => {
    const box = document.createElement("div");
    box.className = "kpi";
    box.innerHTML = `<div class="kpi-label"></div><div class="kpi-val ${cls}"></div>`;
    box.children[0].textContent = label;
    box.children[1].textContent = String(val);
    return box;
  }));

  const pills = $("pipeStagePills");
  pills.replaceChildren();
  p.stages.forEach((s, idx) => {
    const btn = document.createElement("button");
    btn.textContent = `${s.step}. ${s.boot}`;
    btn.classList.toggle("active", idx === pipeStep);
    btn.addEventListener("click", () => {
      pipeStep = idx;
      renderPipeline();
    });
    pills.append(btn);
  });

  $("pipePrevBtn").disabled = pipeStep === 0;
  $("pipeNextBtn").disabled = pipeStep === p.stages.length - 1;

  const nodes = $("pipeNodes");
  nodes.replaceChildren();
  for (const node of p.nodes) {
    const div = document.createElement("div");
    div.className = "pipe-node" + (st.active_nodes.includes(node.id) ? " active" : "");
    div.innerHTML = `<strong class="mono"></strong><span></span>`;
    div.children[0].textContent = node.label;
    div.children[1].textContent = node.sub;
    nodes.append(div);
  }

  $("pipeStageTitle").textContent = `[${st.boot}] 阶段 ${st.step} / ${p.stages.length} · ${st.title}`;
  $("pipeStageSummary").textContent = st.summary;
  $("pipeLogBox").textContent = st.log.join("\n");
}

/* ==================== VIEW 7: TCP STATE MACHINE & HTTP/1.0 ==================== */

const TCP_STATES = [
  ["CLOSED", "初始 / 连接未建立"],
  ["SYN_SENT", "已发 SYN · 等 SYN|ACK"],
  ["ESTABLISHED", "全双工流传输与重组"],
  ["CLOSED_END", "FIN|ACK 挥手完成"],
];

function populateTcpSelect() {
  const th = data.tcp_http;
  if (!th || !th.connections.length) return;
  const sel = $("tcpConnSelect");
  sel.replaceChildren();
  th.connections.forEach((c, idx) => {
    const opt = document.createElement("option");
    opt.value = String(idx);
    opt.textContent = `连接 #${c.id}: GET ${c.path} (${c.body_bytes} B)`;
    sel.append(opt);
  });
  sel.value = String(tcpConnIndex);
}

function renderTcp() {
  const th = data.tcp_http;
  if (!th || !th.connections.length) return;
  const conn = th.connections[tcpConnIndex];
  if (tcpStep >= conn.segments.length) tcpStep = 0;
  const seg = conn.segments[tcpStep];

  const kpis = [
    ["TCP 四元组", `${conn.src} → ${conn.dst}`, "accent"],
    ["HTTP/1.0 响应", `status=${conn.status} · hdr=${conn.header_bytes} B · body=${conn.body_bytes} B`, "ok"],
    ["落盘校验 (FNV-1a)", `${conn.dest} · ${conn.hash}`, ""],
    ["Ring-3 VM & 物理页", `hash=${th.vm_hash} · ${th.pages}`, "ok"],
  ];
  $("tcpKpis").replaceChildren(...kpis.map(([label, val, cls]) => {
    const box = document.createElement("div");
    box.className = "kpi";
    box.innerHTML = `<div class="kpi-label"></div><div class="kpi-val ${cls}"></div>`;
    box.children[0].textContent = label;
    box.children[1].textContent = String(val);
    return box;
  }));

  const currentStageKey = seg.state === "CLOSED" ? "CLOSED_END" : seg.state;
  const stageOrder = ["CLOSED", "SYN_SENT", "ESTABLISHED", "CLOSED_END"];
  const activeIdx = stageOrder.indexOf(currentStageKey);
  const fsm = $("tcpFsm");
  fsm.replaceChildren();
  TCP_STATES.forEach(([key, desc], idx) => {
    const div = document.createElement("div");
    const cls = idx === activeIdx ? " active" : (idx < activeIdx ? " visited" : "");
    div.className = `tcp-state-node${cls}`;
    const title = key === "CLOSED_END" ? "CLOSED" : key;
    div.innerHTML = `<strong class="mono"></strong><span></span>`;
    div.children[0].textContent = title;
    div.children[1].textContent = desc;
    fsm.append(div);
  });

  $("tcpPrevBtn").disabled = tcpStep === 0;
  $("tcpNextBtn").disabled = tcpStep === conn.segments.length - 1;
  $("tcpSegTitle").textContent = `报文 ${seg.step} / ${conn.segments.length} · ${seg.label}`;
  const badge = $("tcpStateBadge");
  badge.textContent = `${seg.dir} · ${seg.flags} · ${seg.state}`;
  badge.className = `lock-pill ${seg.dir === "TX" ? "pill-shootdown" : "pill-storage"}`;

  const ladder = $("tcpLadder");
  ladder.replaceChildren();
  conn.segments.forEach((item, idx) => {
    const row = document.createElement("div");
    row.className = "tcp-row mono" + (idx === tcpStep ? " active" : "");
    row.setAttribute("role", "listitem");
    const dirCls = item.dir === "TX" ? "tcp-dir-tx" : "tcp-dir-rx";
    row.innerHTML = `<span>#${item.step}</span><span class="${dirCls}">${item.dir}</span><span></span><span></span>`;
    row.children[2].textContent = item.flags;
    row.children[3].textContent = item.label;
    row.addEventListener("click", () => {
      tcpStep = idx;
      renderTcp();
    });
    ladder.append(row);
  });

  $("tcpLogBox").textContent = th.log
    .map((l, i) => (i + 1 === seg.line ? `>> ${l}` : `   ${l}`))
    .join("\n");
}

/* ==================== VIEW 8: QIANOS /BIN/HTTPD SERVER ==================== */

const HTTPD_STATES = [
  ["LISTEN", "端口 8080 等待 SYN"],
  ["SYN_RCVD", "收到 SYN · 已发 SYN|ACK"],
  ["ESTABLISHED", "解析请求 · MSS 分片发送"],
  ["FIN_WAIT_1", "已发 FIN|ACK 主动关闭"],
  ["FIN_WAIT_2", "对端 ACK · 等对端 FIN"],
  ["CLOSED", "挥手完毕 · 归还连接"],
];

function currentHttpd() {
  if (!data.httpd) return null;
  return data.httpd[httpdMode] || data.httpd.single;
}

function populateHttpdSelect() {
  const hd = currentHttpd();
  if (!hd || !hd.connections.length) return;
  for (const btn of $("httpdModeButtons").querySelectorAll("button[data-httpd-mode]")) {
    btn.classList.toggle("active", btn.dataset.httpdMode === httpdMode);
  }
  const sel = $("httpdConnSelect");
  sel.replaceChildren();
  hd.connections.forEach((c, idx) => {
    const opt = document.createElement("option");
    opt.value = String(idx);
    opt.textContent = `请求 #${c.id}: ${c.method} ${c.path} → ${c.status} (${c.body_bytes} B)`;
    sel.append(opt);
  });
  sel.value = String(httpdConnIndex);
}

function renderHttpd() {
  const hd = currentHttpd();
  if (!hd || !hd.connections.length) return;
  const conn = hd.connections[httpdConnIndex];
  if (httpdStep >= conn.segments.length) httpdStep = 0;
  const seg = conn.segments[httpdStep];

  const kpis = [
    ["宿主机 → QianOS", `${conn.src} → ${conn.dst}`, "accent"],
    ["HTTP/1.0 响应", `status=${conn.status} · body=${conn.body_bytes} B`, conn.status === 200 ? "ok" : ""],
    ["TX MSS 分片 / 校验", `${conn.mss_segments} 片 (${conn.total_tx_bytes} B) · ${conn.hash}`, ""],
    ["物理页守恒", hd.pages, "ok"],
  ];
  $("httpdKpis").replaceChildren(...kpis.map(([label, val, cls]) => {
    const box = document.createElement("div");
    box.className = "kpi";
    box.innerHTML = `<div class="kpi-label"></div><div class="kpi-val ${cls}"></div>`;
    box.children[0].textContent = label;
    box.children[1].textContent = String(val);
    return box;
  }));

  const stateOrder = HTTPD_STATES.map((s) => s[0]);
  const activeIdx = stateOrder.indexOf(seg.state);
  const fsm = $("httpdFsm");
  fsm.replaceChildren();
  HTTPD_STATES.forEach(([key, desc], idx) => {
    const div = document.createElement("div");
    const cls = idx === activeIdx ? " active" : (idx < activeIdx ? " visited" : "");
    div.className = `tcp-state-node${cls}`;
    div.innerHTML = `<strong class="mono"></strong><span></span>`;
    div.children[0].textContent = key;
    div.children[1].textContent = desc;
    fsm.append(div);
  });

  const tot = seg.total || conn.total_tx_bytes || 1;
  const pct = Math.min(100, Math.round((seg.sent / tot) * 100));
  $("httpdTxLabel").textContent = `${seg.sent} / ${conn.total_tx_bytes} B (${pct}%)`;
  $("httpdTxFill").style.width = `${pct}%`;

  $("httpdPrevBtn").disabled = httpdStep === 0;
  $("httpdNextBtn").disabled = httpdStep === conn.segments.length - 1;
  $("httpdSegTitle").textContent = `报文 ${seg.step} / ${conn.segments.length} · ${seg.label}`;
  const badge = $("httpdStateBadge");
  badge.textContent = `${seg.dir} · ${seg.flags} · ${seg.state}`;
  badge.className = `lock-pill ${seg.dir === "TX" ? "pill-shootdown" : (seg.dir === "RX" ? "pill-storage" : "pill-root")}`;

  const ladder = $("httpdLadder");
  ladder.replaceChildren();
  conn.segments.forEach((item, idx) => {
    const row = document.createElement("div");
    row.className = "tcp-row mono" + (idx === httpdStep ? " active" : "");
    row.setAttribute("role", "listitem");
    const dirCls = item.dir === "TX" ? "tcp-dir-tx" : (item.dir === "RX" ? "tcp-dir-rx" : "tcp-dir-sys");
    row.innerHTML = `<span>#${item.step}</span><span class="${dirCls}">${item.dir}</span><span></span><span></span>`;
    row.children[2].textContent = item.flags;
    row.children[3].textContent = item.label;
    row.addEventListener("click", () => {
      httpdStep = idx;
      renderHttpd();
    });
    ladder.append(row);
  });

  $("httpdLogBox").textContent = hd.log
    .map((l, i) => (i + 1 === seg.line ? `>> ${l}` : `   ${l}`))
    .join("\n");
}

/* ==================== VIEW 9: INTERACTIVE SANDBOXES (R27) ==================== */

function renderBuddySandbox() {
  const kpis = [
    ["空闲物理页", `${buddyBox.freePages} / 256 (${buddyBox.freePages * 4} KiB)`, "ok"],
    ["分裂 / 合并次数", `splits=${buddyBox.splits} · coalesces=${buddyBox.coalesces}`, "accent"],
    ["256B Slab 活跃对象", `${buddyBox.slabActive} objs · ${buddyBox.slabPages.length} slab pages`, ""],
    ["顶层 Order-8 整块", buddyBox.freeLists[8].length === 1 ? "完整合并 (1 MiB)" : `已拆分 (${buddyBox.allocated.size} 块在用)`, ""],
  ];
  $("buddyKpis").replaceChildren(...kpis.map(([label, val, cls]) => {
    const box = document.createElement("div");
    box.className = "kpi";
    box.innerHTML = `<div class="kpi-label"></div><div class="kpi-val ${cls}"></div>`;
    box.children[0].textContent = label;
    box.children[1].textContent = String(val);
    return box;
  }));

  $("buddyPoolBadge").textContent = `Order 8 = ${buddyBox.freeLists[8].length} · Free = ${buddyBox.freePages}`;

  const pages = buddyBox.snapshotPages();
  const blockOwner = new Array(256).fill(-1);
  for (const [idx, rec] of buddyBox.allocated.entries()) {
    const len = 1 << rec.order;
    for (let i = 0; i < len; i += 1) blockOwner[idx + i] = idx;
  }

  const grid = $("buddyGrid");
  grid.replaceChildren();
  pages.forEach((cls, i) => {
    const cell = document.createElement("button");
    const owner = blockOwner[i];
    const rec = owner >= 0 ? buddyBox.allocated.get(owner) : null;
    cell.type = "button";
    cell.className = `buddy-cell ${cls}${rec && rec.kind !== "slab" ? " alloc" : ""}`;
    cell.title = rec
      ? (rec.kind === "slab"
        ? `Page ${i} · 256B Slab 页 (使用 -4×Slab 按钮释放)`
        : `Page ${i} · Order ${rec.order} 块起点 p${owner}（点击释放并尝试合并）`)
      : `Page ${i} · 空闲`;
    if (rec && rec.kind !== "slab") {
      cell.addEventListener("click", () => {
        buddyBox.free(owner);
        renderBuddySandbox();
      });
    }
    grid.append(cell);
  });

  $("buddyLogBox").textContent = buddyBox.log.slice(-26).join("\n");
}

function renderFaultSandbox() {
  for (const btn of $("faultQfsButtons").querySelectorAll("button[data-crash]")) {
    btn.classList.toggle("active", btn.dataset.crash === faultQfsStage);
  }
  const qfsRes = simulateQfsCrash(faultQfsStage);
  $("faultQfsBadge").textContent = qfsRes.journalState.split(" ")[0];
  const resBox = $("faultQfsResult");
  resBox.replaceChildren();
  for (const [k, v] of [
    ["断电场景", qfsRes.stage],
    ["日志区状态", qfsRes.journalState],
    ["CRC32 校验", qfsRes.crcStatus],
    ["冷重启恢复策略", qfsRes.recoveryAction],
    ["最终文件状态", qfsRes.finalFile],
  ]) {
    const row = document.createElement("div");
    row.innerHTML = `<strong class="muted"></strong> <span class="mono"></span>`;
    row.children[0].textContent = `${k}：`;
    row.children[1].textContent = v;
    resBox.append(row);
  }

  const tcpRes = simulateTcpDrop({ dropSeg: faultTcpDropSeg, outOfOrder: faultTcpOoo });
  $("faultTcpBadge").textContent = `RETX=${tcpRes.retransmits} · ${tcpRes.totalBytes} B`;
  const ladder = $("faultTcpLadder");
  ladder.replaceChildren();
  tcpRes.steps.forEach((step, idx) => {
    const row = document.createElement("div");
    row.className = "tcp-row mono";
    row.setAttribute("role", "listitem");
    const dirCls = step.dir === "DROP" ? "tcp-dir-drop" : (step.dir === "TX" ? "tcp-dir-tx" : "tcp-dir-rx");
    row.innerHTML = `<span>#${idx + 1}</span><span class="${dirCls}">${step.dir}</span><span></span><span></span>`;
    row.children[2].textContent = step.flags;
    row.children[3].textContent = step.note;
    ladder.append(row);
  });
}

function renderCustomVmSandbox() {
  const cleanSeq = (customVmSeq.toUpperCase().replace(/[^A-Z0-9]/g, "") || "ABCDEBFB").slice(0, 24);
  $("customVmBudgetVal").textContent = String(customVmBudget);
  const sims = [
    ["FIFO (先进先出)", simulateReclaimPolicy("fifo", customVmBudget, cleanSeq)],
    ["Clock (二次机会)", simulateReclaimPolicy("clock", customVmBudget, cleanSeq)],
    ["LRU (最近最少使用)", simulateLruPolicy(customVmBudget, cleanSeq)],
  ];
  const wrap = $("customVmCompare");
  wrap.replaceChildren();
  for (const [title, sim] of sims) {
    const card = document.createElement("div");
    card.className = "subcard";
    const head = document.createElement("div");
    head.className = "subcard-head";
    head.innerHTML = `<strong></strong><span class="lock-pill pill-user"></span>`;
    head.children[0].textContent = title;
    head.children[1].textContent = `缺页 ${sim.faults} · 淘汰 ${sim.evictions || "无"}`;
    const list = document.createElement("div");
    list.className = "tcp-ladder";
    const items = sim.steps
      ? sim.steps
      : sim.rows.map((r) => ({
          page: r.page,
          hit: r.outcome === "hit",
          evicted: r.evicted,
          frames: r.resident.map((s) => s.page),
        }));
    items.forEach((st, i) => {
      const row = document.createElement("div");
      row.className = "tcp-row mono";
      const statusCls = st.hit ? "tcp-dir-rx" : "tcp-dir-tx";
      row.innerHTML = `<span>#${i + 1}</span><span class="${statusCls}">${st.hit ? "HIT" : "MISS"}</span><span></span><span></span>`;
      row.children[2].textContent = `访问 ${st.page}`;
      row.children[3].textContent = `帧=[${st.frames.join(",")}]${st.evicted ? ` 淘汰=${st.evicted}` : ""}`;
      list.append(row);
    });
    card.append(head, list);
    wrap.append(card);
  }
}

function renderSandbox() {
  for (const btn of $("sandboxModeButtons").querySelectorAll("button[data-sb-mode]")) {
    btn.classList.toggle("active", btn.dataset.sbMode === sandboxMode);
  }
  $("sbBuddyPane").hidden = sandboxMode !== "buddy";
  $("sbFaultPane").hidden = sandboxMode !== "fault";
  $("sbVmCustomPane").hidden = sandboxMode !== "vmcustom";
  renderBuddySandbox();
  renderFaultSandbox();
  renderCustomVmSandbox();
}

/* ==================== VIEW 10: EVOLUTION, FLAMEGRAPH & LIVE SSE (R27) ==================== */

function renderEvolution() {
  const ms = data.milestones;
  if (!ms) return;
  $("evoBenchBadge").textContent = `native --opt ${ms.native_bench.speedup}× 提速 · R11→R13 -97.0%`;

  const flame = $("evoFlame");
  flame.replaceChildren();
  for (const row of ms.flame_rows) {
    const maxVal = Math.max(row.before_val, row.after_val, 1);
    const beforePct = Math.max(4, Math.round((row.before_val / maxVal) * 100));
    const afterPct = Math.max(4, Math.round((row.after_val / maxVal) * 100));
    const el = document.createElement("div");
    el.className = "flame-row";
    el.innerHTML = `
      <div class="flame-head"><strong></strong><span class="flame-delta mono"></span></div>
      <div class="flame-bar-wrap mono"><span></span><div class="flame-track"><div class="flame-fill before"></div></div><span></span></div>
      <div class="flame-bar-wrap mono"><span></span><div class="flame-track"><div class="flame-fill after"></div></div><span></span></div>
    `;
    el.children[0].children[0].textContent = row.group;
    el.children[0].children[1].textContent = row.delta;
    el.children[1].children[0].textContent = row.before_label;
    el.children[1].children[1].children[0].style.width = `${beforePct}%`;
    el.children[1].children[2].textContent = `${row.before_val.toLocaleString()} ${row.unit}`;
    el.children[2].children[0].textContent = row.after_label;
    el.children[2].children[1].children[0].style.width = `${afterPct}%`;
    el.children[2].children[2].textContent = `${row.after_val.toLocaleString()} ${row.unit}`;
    flame.append(el);
  }

  const cards = $("evoCards");
  cards.replaceChildren();
  for (const c of ms.cards) {
    const card = document.createElement("article");
    card.className = "evo-card";
    card.innerHTML = `<div class="evo-tag"></div><h3></h3><div class="evo-metrics mono"></div><p class="evo-detail"></p><div class="mono muted"></div>`;
    card.children[0].textContent = c.tag;
    card.children[1].textContent = c.title;
    card.children[2].textContent = c.metrics;
    card.children[3].textContent = c.detail;
    card.children[4].textContent = `物理页守恒：${c.pages}`;
    cards.append(card);
  }

  for (const btn of $("evoLogTabs").querySelectorAll("button[data-evo-log]")) {
    btn.classList.toggle("active", btn.dataset.evoLog === evoLogKey);
  }
  $("evoMilestoneLog").textContent = (ms[evoLogKey] || []).join("\n");
}

function disconnectLiveStream(label = "已断开") {
  if (liveSource) {
    liveSource.close();
    liveSource = null;
  }
  $("liveStatusBadge").textContent = label;
  $("liveConnectBtn").disabled = false;
  $("liveDisconnectBtn").disabled = true;
}

function connectLiveStream() {
  disconnectLiveStream("重连中");
  liveLines = [];
  $("liveLogBox").textContent = "";
  $("liveLineCount").textContent = "0 行";
  $("liveStatusBadge").textContent = "连接中...";
  $("liveConnectBtn").disabled = true;
  $("liveDisconnectBtn").disabled = false;

  const es = new EventSource(`/api/qemu/stream?mode=${encodeURIComponent(liveMode)}`);
  liveSource = es;

  es.addEventListener("status", (ev) => {
    const msg = JSON.parse(ev.data);
    $("liveStatusBadge").textContent = msg.mode === "live" ? "QEMU LIVE" : "SSE STREAM";
    liveLines.push(`[bridge] ${msg.message}`);
    $("liveLogBox").textContent = liveLines.join("\n");
  });
  es.addEventListener("serial", (ev) => {
    const msg = JSON.parse(ev.data);
    liveLines.push(msg.line);
    $("liveLineCount").textContent = `${liveLines.length} 行`;
    $("liveLogBox").textContent = liveLines.slice(-40).join("\n");
  });
  es.addEventListener("done", () => {
    disconnectLiveStream("已完成");
  });
  es.onerror = () => {
    if (liveSource === es) disconnectLiveStream("流已结束");
  };
}

/* ==================== WIRING & INIT ==================== */

$("viewTabs").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-view]");
  if (btn) switchView(btn.dataset.view);
});

$("smpScenarioSelect").addEventListener("change", (event) => {
  smpScenarioIndex = Number(event.target.value);
  renderSmpScenario();
});
$("smpSlider").addEventListener("input", (event) => {
  stopSmpPlay();
  smpStep = Number(event.target.value);
  updateSmpStep();
});
$("smpPrevBtn").addEventListener("click", () => { stopSmpPlay(); smpStep -= 1; updateSmpStep(); });
$("smpNextBtn").addEventListener("click", () => { stopSmpPlay(); smpStep += 1; updateSmpStep(); });
$("smpResetBtn").addEventListener("click", () => { stopSmpPlay(); smpStep = 1; updateSmpStep(); });
$("smpPlayBtn").addEventListener("click", () => {
  if (smpTimer) {
    stopSmpPlay();
    return;
  }
  const sc = currentSmp();
  if (smpStep >= sc.events.length) smpStep = 1;
  $("smpPlayBtn").textContent = "暂停";
  smpTimer = setInterval(() => {
    if (smpStep >= sc.events.length) {
      stopSmpPlay();
      return;
    }
    smpStep += 1;
    updateSmpStep();
  }, 320);
});

$("vmModeButtons").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-vm-mode]");
  if (!btn) return;
  vmMode = btn.dataset.vmMode;
  renderVmMode();
});
$("vmSlider").addEventListener("input", (event) => {
  stopVmPlay();
  vmStep = Number(event.target.value);
  updateVmStep();
});
$("vmPrevBtn").addEventListener("click", () => { stopVmPlay(); vmStep -= 1; updateVmStep(); });
$("vmNextBtn").addEventListener("click", () => { stopVmPlay(); vmStep += 1; updateVmStep(); });
$("vmResetBtn").addEventListener("click", () => { stopVmPlay(); vmStep = 1; updateVmStep(); });
$("vmPlayBtn").addEventListener("click", () => {
  if (vmTimer) {
    stopVmPlay();
    return;
  }
  const events = vmMode === "pressure" ? data.vm.pressure.events : data.vm.fork_cow.events;
  if (vmStep >= events.length) vmStep = 1;
  $("vmPlayBtn").textContent = "暂停";
  vmTimer = setInterval(() => {
    if (vmStep >= events.length) {
      stopVmPlay();
      return;
    }
    vmStep += 1;
    updateVmStep();
  }, 450);
});

$("reclaimBudgetButtons").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-budget]");
  if (!btn) return;
  reclaimBudget = Number(btn.dataset.budget);
  renderReclaimCompare();
});

$("qfsPrevBtn").addEventListener("click", () => { if (qfsStageIndex > 0) { qfsStageIndex -= 1; renderQfs(); } });
$("qfsNextBtn").addEventListener("click", () => { if (qfsStageIndex < data.qfs.length - 1) { qfsStageIndex += 1; renderQfs(); } });

$("virtioPrevBtn").addEventListener("click", () => { if (virtioStep > 0) { virtioStep -= 1; renderVirtio(); } });
$("virtioNextBtn").addEventListener("click", () => { if (virtioStep < data.virtio.steps.length - 1) { virtioStep += 1; renderVirtio(); } });
$("virtioResetBtn").addEventListener("click", () => { virtioStep = 0; renderVirtio(); });

$("netPrevBtn").addEventListener("click", () => { if (netStep > 0) { netStep -= 1; renderNet(); } });
$("netNextBtn").addEventListener("click", () => { if (netStep < data.net.packets.length - 1) { netStep += 1; renderNet(); } });
$("netResetBtn").addEventListener("click", () => { netStep = 0; renderNet(); });

$("pipePrevBtn").addEventListener("click", () => { if (pipeStep > 0) { pipeStep -= 1; renderPipeline(); } });
$("pipeNextBtn").addEventListener("click", () => { if (pipeStep < data.pipeline.stages.length - 1) { pipeStep += 1; renderPipeline(); } });
$("pipeResetBtn").addEventListener("click", () => { pipeStep = 0; renderPipeline(); });

$("tcpConnSelect").addEventListener("change", (event) => {
  tcpConnIndex = Number(event.target.value);
  tcpStep = 0;
  renderTcp();
});
$("tcpPrevBtn").addEventListener("click", () => { if (tcpStep > 0) { tcpStep -= 1; renderTcp(); } });
$("tcpNextBtn").addEventListener("click", () => {
  const conn = data.tcp_http.connections[tcpConnIndex];
  if (tcpStep < conn.segments.length - 1) { tcpStep += 1; renderTcp(); }
});
$("tcpResetBtn").addEventListener("click", () => { tcpStep = 0; renderTcp(); });

$("httpdModeButtons").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-httpd-mode]");
  if (!btn) return;
  httpdMode = btn.dataset.httpdMode;
  httpdConnIndex = 0;
  httpdStep = 0;
  populateHttpdSelect();
  renderHttpd();
});
$("httpdConnSelect").addEventListener("change", (event) => {
  httpdConnIndex = Number(event.target.value);
  httpdStep = 0;
  renderHttpd();
});
$("httpdPrevBtn").addEventListener("click", () => { if (httpdStep > 0) { httpdStep -= 1; renderHttpd(); } });
$("httpdNextBtn").addEventListener("click", () => {
  const conn = currentHttpd().connections[httpdConnIndex];
  if (httpdStep < conn.segments.length - 1) { httpdStep += 1; renderHttpd(); }
});
$("httpdResetBtn").addEventListener("click", () => { httpdStep = 0; renderHttpd(); });

// View 9: Interactive Sandboxes
$("sandboxModeButtons").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-sb-mode]");
  if (!btn) return;
  sandboxMode = btn.dataset.sbMode;
  renderSandbox();
});
$("buddyActionButtons").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-buddy-order]");
  if (!btn) return;
  buddyBox.alloc(Number(btn.dataset.buddyOrder));
  renderBuddySandbox();
});
$("buddySlabAllocBtn").addEventListener("click", () => { buddyBox.slabAlloc(4); renderBuddySandbox(); });
$("buddySlabFreeBtn").addEventListener("click", () => { buddyBox.slabFree(4); renderBuddySandbox(); });
$("buddyResetBtn").addEventListener("click", () => { buddyBox.reset(); renderBuddySandbox(); });

$("faultQfsButtons").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-crash]");
  if (!btn) return;
  faultQfsStage = btn.dataset.crash;
  renderFaultSandbox();
});
$("faultTcpDropSelect").addEventListener("change", (event) => {
  faultTcpDropSeg = Number(event.target.value);
  renderFaultSandbox();
});
$("faultTcpOooCheck").addEventListener("change", (event) => {
  faultTcpOoo = event.target.checked;
  renderFaultSandbox();
});

$("customVmSeqInput").addEventListener("input", (event) => {
  customVmSeq = event.target.value;
  renderCustomVmSandbox();
});
$("customVmBudgetSlider").addEventListener("input", (event) => {
  customVmBudget = Number(event.target.value);
  renderCustomVmSandbox();
});

// View 10: Evolution & Live SSE Bridge
$("evoLogTabs").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-evo-log]");
  if (!btn) return;
  evoLogKey = btn.dataset.evoLog;
  renderEvolution();
});
$("liveModeButtons").addEventListener("click", (event) => {
  const btn = event.target.closest("button[data-live-mode]");
  if (!btn) return;
  liveMode = btn.dataset.liveMode;
  for (const b of $("liveModeButtons").querySelectorAll("button[data-live-mode]")) {
    b.classList.toggle("active", b.dataset.liveMode === liveMode);
  }
});
$("liveConnectBtn").addEventListener("click", () => connectLiveStream());
$("liveDisconnectBtn").addEventListener("click", () => disconnectLiveStream("已手动断开"));

$("logFileInput").addEventListener("change", async (event) => {
  const file = event.target.files?.[0];
  event.target.value = "";
  if (!file) return;
  showError();
  try {
    const parsed = parseUploadedSmpLog(await file.text(), file.name);
    data.smp.unshift(parsed);
    smpScenarioIndex = 0;
    populateSmpSelect();
    switchView("smp");
    renderSmpScenario();
  } catch (error) {
    showError(error.message);
  }
});

async function init() {
  try {
    const resp = await fetch("./data/traces.json");
    if (!resp.ok) throw new Error(`无法加载内核轨迹数据（HTTP ${resp.status}）。`);
    data = await resp.json();
    populateSmpSelect();
    renderSmpScenario();
    renderVmMode();
    renderQfs();
    renderVirtio();
    renderNet();
    renderPipeline();
    populateTcpSelect();
    renderTcp();
    populateHttpdSelect();
    renderHttpd();
    renderSandbox();
    renderEvolution();
  } catch (error) {
    showError(error.message);
  }
}

void init();
