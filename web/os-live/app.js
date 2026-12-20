// QianOS Live Interactive 800x600 Desktop + Real Rust WASM Compiler/VM Shell

const $ = (id) => document.getElementById(id);

const CONSOLE_RGB = [
  "#0b1020", "#1d4ed8", "#16a34a", "#0891b2", "#dc2626", "#9333ea", "#ca8a04", "#cbd5e1",
  "#475569", "#38bdf8", "#4ade80", "#22d3ee", "#f87171", "#c084fc", "#facc15", "#ffffff",
];

const state = {
  wasm: null,
  focused: 0, // 0 = Terminal, 1 = Cartridge
  cursorX: 400,
  cursorY: 300,
  drag: null,
  termWin: { x: 44, y: 56, w: 390, h: 270, title: "TERMINAL /BIN/SH" },
  gameWin: { x: 448, y: 120, w: 300, h: 230, title: "CARTRIDGE 32x20 (WASM VM)" },
  termLines: [
    "Hello OS",
    "qian-kernel-lab: booted (UEFI OVMF 1280x800 + ACPI 2.0)",
    "sh: QianOS 2.0 shell ready — 输入 help 查看命令",
  ],
  cartPixels: new Uint8Array(32 * 20),
  fs: new Map([
    ["/disk/src/app.qian", ""],
    ["/disk/www/index.html", "<h1>QianOS 2.0 Web IDE</h1>"],
    ["/lib/libqian.so", "<ELF64 ET_DYN shared library 2336 B>"],
  ]),
  lastQbcLen: 0,
  frameCount: 0,
  playing: false,
  loopTimer: null,
  heldButtons: 0,
  activeCartName: "CUSTOM",
  lastFrameUs: 0,
};

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function appendTerm(text) {
  for (const line of String(text).split("\n")) {
    state.termLines.push(line);
  }
  if (state.termLines.length > 80) {
    state.termLines.splice(0, state.termLines.length - 80);
  }
  const box = $("termOutput");
  box.textContent = state.termLines.join("\n");
  box.scrollTop = box.scrollHeight;
  drawDesktop();
}

function seedDefaultCartPixels(tick = 0) {
  state.cartPixels.fill(0);
  for (let y = 0; y < 20; y += 1) {
    for (let x = 0; x < 32; x += 1) {
      if (x === 0 || y === 0 || x === 31 || y === 19) state.cartPixels[y * 32 + x] = 9;
    }
  }
  const px = 2 + (tick % 28);
  const py = 4 + (Math.floor(tick / 2) % 12);
  state.cartPixels[py * 32 + px] = 14;
  if (px > 2) state.cartPixels[py * 32 + (px - 1)] = 10;
  state.cartPixels[10 * 32 + 16] = 15;
  state.cartPixels[10 * 32 + 17] = 15;
}

async function loadQianWasm() {
  const candidates = ["../player/qian_wasm.wasm", "./qian_wasm.wasm"];
  for (const url of candidates) {
    try {
      const resp = await fetch(url);
      if (!resp.ok) continue;
      const bytes = await resp.arrayBuffer();
      const { instance } = await WebAssembly.instantiate(bytes, {});
      state.wasm = instance.exports;
      $("desktopStatus").textContent = "WASM 编译器+VM 就绪 · 800×600";
      $("wasmBadge").textContent = "RUST WASM READY";
      return true;
    } catch {
      // try next path
    }
  }
  $("desktopStatus").textContent = "仅交互展示模式（未找到 qian_wasm.wasm）";
  $("wasmBadge").textContent = "DEMO MODE";
  return false;
}

function wasmReadResult() {
  const bytes = new Uint8Array(
    state.wasm.memory.buffer,
    state.wasm.qian_result_ptr(),
    state.wasm.qian_result_len(),
  );
  return JSON.parse(decoder.decode(bytes));
}

function wasmWriteInput(bytes) {
  const ptr = state.wasm.qian_input_reserve(bytes.length);
  if (!ptr && bytes.length > 0) return false;
  new Uint8Array(state.wasm.memory.buffer, ptr, bytes.length).set(bytes);
  return true;
}

function stopLiveLoop() {
  state.playing = false;
  if (state.loopTimer !== null) {
    clearInterval(state.loopTimer);
    state.loopTimer = null;
  }
}

function stepLoadedCartridge(mask = 0) {
  if (!state.wasm) return false;
  const t0 = performance.now();
  state.wasm.qian_frame(mask & 31);
  const frameRes = wasmReadResult();
  state.lastFrameUs = Math.round((performance.now() - t0) * 1000);
  if (Array.isArray(frameRes.output) && frameRes.output.length > 0) {
    appendTerm(`stdout: ${frameRes.output.join(" | ")}`);
  }
  if (frameRes.status === "presented") {
    state.frameCount += 1;
    const fbPtr = state.wasm.qian_pixels_ptr();
    state.cartPixels.set(new Uint8Array(state.wasm.memory.buffer, fbPtr, 640));
    drawDesktop();
    return true;
  }
  if (frameRes.status === "error") {
    appendTerm(`vm: 运行错误 -> ${frameRes.message || frameRes.status}`);
  }
  stopLiveLoop();
  return false;
}

function startLiveLoop() {
  stopLiveLoop();
  state.playing = true;
  state.loopTimer = setInterval(() => {
    if (!state.playing) return;
    stepLoadedCartridge(state.heldButtons);
  }, 100);
}

async function loadBundledCartridge(id) {
  if (!state.wasm) {
    appendTerm(`play: WASM 尚未就绪，无法加载 ${id}.qbc`);
    return;
  }
  stopLiveLoop();
  try {
    const resp = await fetch(`../player/${id}.qbc`);
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const qbcBytes = new Uint8Array(await resp.arrayBuffer());
    if (!wasmWriteInput(qbcBytes)) throw new Error("reserve failed");
    state.wasm.qian_load_bytecode();
    const res = wasmReadResult();
    if (res.status !== "ready") throw new Error(res.message || res.status);
    state.activeCartName = `${id.toUpperCase()}.QBC`;
    state.gameWin.title = `CARTRIDGE: ${state.activeCartName} (32x20)`;
    state.focused = 1;
    stepLoadedCartridge(0);
    startLiveLoop();
    appendTerm(`vm: loaded /disk/games/${id}.qbc (${qbcBytes.length} B) -> live 10Hz loop in Desktop Window`);
  } catch (err) {
    appendTerm(`play: 加载 ${id}.qbc 失败 -> ${err.message}`);
  }
}

function compileAndRunInWasm(sourceText) {
  stopLiveLoop();
  state.fs.set("/disk/src/app.qian", sourceText);
  if (!state.wasm) {
    appendTerm("qianc: WASM 模块尚未就绪，使用演示帧更新窗口");
    state.frameCount += 1;
    seedDefaultCartPixels(state.frameCount * 3);
    drawDesktop();
    return;
  }

  const t0 = performance.now();
  const srcBytes = encoder.encode(sourceText);
  if (!wasmWriteInput(srcBytes)) {
    const res = wasmReadResult();
    appendTerm(`qianc: 输入异常 -> ${res.message || "reserve failed"}`);
    return;
  }

  state.wasm.qian_compile_source();
  const compileRes = wasmReadResult();
  const compileMs = (performance.now() - t0).toFixed(2);
  if (compileRes.status !== "compiled") {
    const loc = compileRes.line ? ` (line ${compileRes.line}:${compileRes.column})` : "";
    appendTerm(`qianc: 编译失败${loc} -> ${compileRes.message || compileRes.status}`);
    return;
  }

  const qbcLen = state.wasm.qian_bytecode_len();
  const qbcCopy = new Uint8Array(state.wasm.memory.buffer, state.wasm.qian_bytecode_ptr(), qbcLen).slice();
  state.lastQbcLen = qbcLen;
  state.fs.set("/disk/bin/app.qbc", `<QBC bytecode ${qbcLen} B>`);
  state.activeCartName = "APP.QBC";
  state.gameWin.title = "CARTRIDGE 32x20 (WASM VM)";
  appendTerm(`qianc: compiled /disk/src/app.qian (${srcBytes.length} B) -> /disk/bin/app.qbc (${qbcLen} B, ${compileMs} ms)`);

  // Load compiled bytecode into real Rust qian-vm WASM instance and execute frames!
  if (!wasmWriteInput(qbcCopy)) {
    appendTerm("vm: 加载字节码失败（内存预留失败）");
    return;
  }
  state.wasm.qian_load_bytecode();
  const loadRes = wasmReadResult();
  if (loadRes.status !== "ready") {
    appendTerm(`vm: 加载失败 -> ${loadRes.message || loadRes.status}`);
    return;
  }

  let frames = 0;
  const outputs = [];
  for (let step = 0; step < 32; step += 1) {
    const f0 = performance.now();
    state.wasm.qian_frame(0);
    const frameRes = wasmReadResult();
    state.lastFrameUs = Math.round((performance.now() - f0) * 1000);
    if (Array.isArray(frameRes.output) && frameRes.output.length > 0) {
      outputs.push(...frameRes.output);
    }
    if (frameRes.status === "presented") {
      frames += 1;
      const fbPtr = state.wasm.qian_pixels_ptr();
      state.cartPixels.set(new Uint8Array(state.wasm.memory.buffer, fbPtr, 640));
    } else if (frameRes.status === "finished") {
      break;
    } else {
      appendTerm(`vm: 运行错误 -> ${frameRes.message || frameRes.status}`);
      break;
    }
  }
  state.frameCount += frames;
  if (outputs.length > 0) {
    appendTerm(`stdout: ${outputs.join(" | ")}`);
  }
  appendTerm(`vm: executed /disk/bin/app.qbc frames=${frames} (32x20 framebuffer -> 800x600 Desktop)`);
  drawDesktop();
}

function drawWindow(ctx, win, focused, bodyFn) {
  // Drop shadow
  ctx.fillStyle = "rgba(0,0,0,0.42)";
  ctx.fillRect(win.x + 6, win.y + 6, win.w, win.h);

  // Frame
  ctx.fillStyle = win === state.termWin ? "#0f172a" : "#131b31";
  ctx.fillRect(win.x, win.y, win.w, win.h);

  // Title bar
  ctx.fillStyle = focused
    ? (win === state.termWin ? "#1e3a5f" : "#3b2566")
    : "#1e293b";
  ctx.fillRect(win.x, win.y, win.w, 26);

  // Border
  ctx.strokeStyle = focused
    ? (win === state.termWin ? "#38bdf8" : "#a78bfa")
    : "#475569";
  ctx.lineWidth = 2;
  ctx.strokeRect(win.x + 1, win.y + 1, win.w - 2, win.h - 2);

  // Window dots + title
  const dots = ["#ef4444", "#facc15", "#4ade80"];
  dots.forEach((c, i) => {
    ctx.fillStyle = c;
    ctx.beginPath();
    ctx.arc(win.x + 14 + i * 14, win.y + 13, 4, 0, Math.PI * 2);
    ctx.fill();
  });
  ctx.fillStyle = "#ffffff";
  ctx.font = "bold 12px Consolas, monospace";
  ctx.fillText(win.title, win.x + 56, win.y + 17);

  bodyFn(ctx, win);
}

function drawDesktop() {
  const canvas = $("desktopCanvas");
  const ctx = canvas.getContext("2d");

  // Background gradient
  const grad = ctx.createLinearGradient(0, 28, 0, 600);
  grad.addColorStop(0, "#0b1020");
  grad.addColorStop(1, "#17254a");
  ctx.fillStyle = grad;
  ctx.fillRect(0, 0, 800, 600);

  // Taskbar
  ctx.fillStyle = "#131b31";
  ctx.fillRect(0, 0, 800, 28);
  ctx.fillStyle = "#38bdf8";
  ctx.font = "bold 12px Consolas, monospace";
  ctx.fillText("QIANOS 800x600 DESKTOP | UEFI + ACPI 2.0 | PS/2 MOUSE + KB", 12, 18);
  ctx.fillStyle = "#4ade80";
  ctx.fillText(`FOCUS:${state.focused === 0 ? "TERM" : "CART"} F:${state.frameCount} VM:${state.lastFrameUs}us`, 535, 18);

  const renderTermBody = (c, w) => {
    c.save();
    c.beginPath();
    c.rect(w.x + 6, w.y + 30, w.w - 12, w.h - 36);
    c.clip();
    c.fillStyle = "#4ade80";
    c.font = "11.5px Consolas, monospace";
    const visible = state.termLines.slice(-13);
    visible.forEach((line, idx) => {
      c.fillText(line.slice(0, 48), w.x + 12, w.y + 46 + idx * 16);
    });
    c.restore();
  };

  const renderGameBody = (c, w) => {
    const gx = w.x + 22;
    const gy = w.y + 40;
    const scale = 8; // 32*8=256, 20*8=160
    for (let y = 0; y < 20; y += 1) {
      for (let x = 0; x < 32; x += 1) {
        const idx = state.cartPixels[y * 32 + x] & 0x0f;
        c.fillStyle = CONSOLE_RGB[idx];
        c.fillRect(gx + x * scale, gy + y * scale, scale, scale);
      }
    }
    c.strokeStyle = "#38bdf8";
    c.lineWidth = 1;
    c.strokeRect(gx - 1, gy - 1, 258, 162);
  };

  if (state.focused === 0) {
    drawWindow(ctx, state.gameWin, false, renderGameBody);
    drawWindow(ctx, state.termWin, true, renderTermBody);
  } else {
    drawWindow(ctx, state.termWin, false, renderTermBody);
    drawWindow(ctx, state.gameWin, true, renderGameBody);
  }
}

function runCommand(raw) {
  const line = raw.trim();
  if (!line) return;
  appendTerm(`qian> ${line}`);
  const [cmd, ...rest] = line.split(/\s+/);
  switch (cmd) {
    case "help":
      appendTerm("可用命令: help | uname | perf | uefi | play <crypt|comet|lantern|starfall> | ls | cat <path> | qianc | aslr | dns <host> | reset-win | clear");
      break;
    case "uname":
      appendTerm("QianOS x86_64 SMP R38 (BIOS+UEFI Dual-Firmware, ACPI 2.0, IOAPIC, Scanline LFB, QianFS v2, 5-Reg qiancc)");
      break;
    case "perf":
      appendTerm(
        "perf(R38):\n" +
        "  qian-vm      integer-loop 68.0M -> 131.4M IPS (1.93x) | call 53.6M -> 126.5M IPS (2.36x)\n" +
        "  qian-codegen 5-reg(rbx/r12-r15) + cmp+jcc fusion: .text 421 B -> 258 B (-38.7%)\n" +
        "  qian-raster  incremental integer edge-stepping + single-OR coverage\n" +
        "  os/lfb.rs    L1 scanline compositor + 64-bit burst flush (0 MMIO reads, 18.77M TSC)"
      );
      break;
    case "play": {
      const target = rest[0] || "crypt";
      void loadBundledCartridge(target);
      break;
    }
    case "uefi":
      appendTerm(
        "uefi: gop fb=0x80000000 res=1280x800 stride=1280\n" +
        "acpi: madt rev=2 lapic=0xfee00000 ioapic=0xfec00000 id=0 pit_gsi=2 cpus=2\n" +
        "ioapic: routed gsi=2 vec=0x50 hits=3 lapic_eoi=1\n" +
        "fs: complete status=0 output=350 pages=14363/14363"
      );
      break;
    case "ls":
      appendTerm([...state.fs.keys()].join("  "));
      break;
    case "cat": {
      const p = rest[0] || "/disk/src/app.qian";
      appendTerm(state.fs.get(p) ?? `cat: ${p}: No such file`);
      break;
    }
    case "qianc":
    case "run":
      compileAndRunInWasm($("sourceInput").value);
      break;
    case "aslr": {
      const b1 = 0x50000000 + Math.floor(Math.random() * 3840) * 0x10000;
      const b2 = 0x50000000 + Math.floor(Math.random() * 3840) * 0x10000;
      appendTerm(
        `aslr: dlopen pid=1 base=0x${b1.toString(16)} (shared RX frame)\n` +
        `aslr: dlopen pid=1 base=0x${b2.toString(16)} (distinct randomized base)\n` +
        `rlimit: as_pages=2 -> 4-page mmap ENOMEM (-12) | cpu_ticks=4 -> SIGXCPU (152)`
      );
      break;
    }
    case "dns": {
      const host = rest[0] || "qianos.lab";
      appendTerm(`net: dns query txid=0x514e name=${host} -> ip=10.0.2.99 (RFC 1035 A-record)`);
      break;
    }
    case "reset-win":
      state.termWin.x = 44; state.termWin.y = 56;
      state.gameWin.x = 448; state.gameWin.y = 120;
      state.focused = 0;
      drawDesktop();
      appendTerm("desktop: window layout reset");
      break;
    case "clear":
      state.termLines = [];
      $("termOutput").textContent = "";
      drawDesktop();
      break;
    default:
      appendTerm(`sh: unknown command '${cmd}' (输入 help 查看全部命令)`);
  }
}

function canvasCoords(event) {
  const canvas = $("desktopCanvas");
  const rect = canvas.getBoundingClientRect();
  return {
    x: ((event.clientX - rect.left) / rect.width) * 800,
    y: ((event.clientY - rect.top) / rect.height) * 600,
  };
}

function hit(pt, w) {
  return pt.x >= w.x && pt.x <= w.x + w.w && pt.y >= w.y && pt.y <= w.y + w.h;
}

const canvas = $("desktopCanvas");
canvas.addEventListener("pointerdown", (ev) => {
  const pt = canvasCoords(ev);
  const order = state.focused === 0 ? [0, 1] : [1, 0];
  for (const id of order) {
    const win = id === 0 ? state.termWin : state.gameWin;
    if (hit(pt, win)) {
      state.focused = id;
      if (pt.y <= win.y + 26) {
        state.drag = { id, ox: pt.x - win.x, oy: pt.y - win.y };
        canvas.setPointerCapture(ev.pointerId);
      }
      drawDesktop();
      break;
    }
  }
});

canvas.addEventListener("pointermove", (ev) => {
  const pt = canvasCoords(ev);
  state.cursorX = pt.x;
  state.cursorY = pt.y;
  if (!state.drag) return;
  const win = state.drag.id === 0 ? state.termWin : state.gameWin;
  win.x = Math.max(4, Math.min(800 - win.w - 4, Math.round(pt.x - state.drag.ox)));
  win.y = Math.max(30, Math.min(600 - win.h - 4, Math.round(pt.y - state.drag.oy)));
  drawDesktop();
});

canvas.addEventListener("pointerup", () => {
  state.drag = null;
});

$("termForm").addEventListener("submit", (ev) => {
  ev.preventDefault();
  const inp = $("termInput");
  const val = inp.value;
  inp.value = "";
  runCommand(val);
});

$("compileRunBtn").addEventListener("click", () => compileAndRunInWasm($("sourceInput").value));
$("loadCometBtn").addEventListener("click", () => {
  $("sourceInput").value = [
    "let t = 0;",
    "while t < 6 {",
    "  screen(0);",
    "  pixel(2 + t * 4, 4 + t * 2, 14);",
    "  pixel(28 - t * 4, 15 - t * 2, 11);",
    "  pixel(15, 10, 15);",
    "  present();",
    "  t = t + 1;",
    "}",
  ].join("\n");
  compileAndRunInWasm($("sourceInput").value);
});

for (const btn of document.querySelectorAll(".quick-bar button[data-cmd]")) {
  btn.addEventListener("click", () => runCommand(btn.dataset.cmd));
}

for (const btn of document.querySelectorAll(".quick-bar button[data-cart]")) {
  btn.addEventListener("click", () => void loadBundledCartridge(btn.dataset.cart));
}

$("playToggleBtn")?.addEventListener("click", () => {
  if (state.playing) {
    stopLiveLoop();
    appendTerm("desktop: cartridge paused");
  } else {
    startLiveLoop();
    appendTerm("desktop: cartridge resumed");
  }
});

for (const btn of document.querySelectorAll(".quick-bar button[data-pad]")) {
  const bit = Number(btn.dataset.pad);
  const press = () => {
    state.heldButtons |= bit;
    if (!state.playing && state.wasm) stepLoadedCartridge(bit);
  };
  const release = () => {
    state.heldButtons &= ~bit;
  };
  btn.addEventListener("pointerdown", press);
  btn.addEventListener("pointerup", release);
  btn.addEventListener("pointerleave", release);
}

async function init() {
  seedDefaultCartPixels(0);
  state.fs.set("/disk/src/app.qian", $("sourceInput").value);
  $("termOutput").textContent = state.termLines.join("\n");
  drawDesktop();
  await loadQianWasm();
}

void init();
