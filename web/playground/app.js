import { createRenderer } from "../renderer/index.js";

const EXAMPLE_SOURCE = `// scene.qian · Render API 示例
clear(0.025, 0.035, 0.07, 1);
cube(0, 0, 0, 2.4);
rotate(1, 0.2, 0.35, 0.05);
color(1, 0.22, 0.72, 1.0, 1.0);`;

const EXAMPLE_EVENTS = [
  { type: "render.clear", frame: 0, color: [0.025, 0.035, 0.07, 1] },
  { type: "render.cube", frame: 1, id: 1, position: [0, 0, 0], rotation: [0.2, 0.35, 0.05], color: [0.22, 0.72, 1, 1], size: 2.4, spin: [0, 0.65, 0] },
  { type: "vm.step", frame: 1, instructions: 4, stackDepth: 0, heapBytes: 0 },
];

const ui = {
  canvas: document.querySelector("#glCanvas"),
  source: document.querySelector("#sourceInput"),
  run: document.querySelector("#runButton"),
  pause: document.querySelector("#pauseButton"),
  reset: document.querySelector("#resetButton"),
  file: document.querySelector("#fileInput"),
  loadExample: document.querySelector("#loadExampleButton"),
  clearLog: document.querySelector("#clearLogButton"),
  log: document.querySelector("#eventLog"),
  status: document.querySelector("#runStatus"),
  dot: document.querySelector("#statusDot"),
  sceneLabel: document.querySelector("#sceneLabel"),
  progress: document.querySelector("#eventProgress"),
  error: document.querySelector("#errorBanner"),
  frame: document.querySelector("#frameValue"),
  events: document.querySelector("#eventValue"),
  draws: document.querySelector("#drawValue"),
  instructions: document.querySelector("#instructionValue"),
  stack: document.querySelector("#stackValue"),
  heap: document.querySelector("#heapValue"),
};

let renderer;
let events = EXAMPLE_EVENTS.slice();
let cursor = events.length;
let running = false;
let frame = 1;
let instructionCount = 4;
let stackDepth = 0;
let heapBytes = 0;
let sourceName = "内置 scene.qian";
let frameTimer = 0;
let lastEventTime = 0;

function setError(message = "") {
  ui.error.textContent = message;
  ui.error.hidden = !message;
}

function setRunning(next) {
  running = next;
  ui.status.textContent = running ? "运行中" : "已暂停";
  ui.dot.classList.toggle("running", running);
}

function updateMetrics() {
  ui.progress.textContent = `${cursor} / ${events.length}`;
  ui.frame.textContent = String(frame);
  ui.events.textContent = String(cursor);
  ui.draws.textContent = String(renderer?.drawCalls || 0);
  ui.instructions.textContent = String(instructionCount);
  ui.stack.textContent = String(stackDepth);
  ui.heap.textContent = `${heapBytes} B`;
}

function clearLog() {
  ui.log.innerHTML = "<li class=\"empty\">等待事件…</li>";
}

function appendLog(event) {
  if (ui.log.querySelector(".empty")) ui.log.innerHTML = "";
  const item = document.createElement("li");
  const type = document.createElement("span");
  const details = document.createElement("span");
  type.textContent = event.type;
  details.textContent = `frame ${event.frame ?? frame}`;
  item.append(type, details);
  ui.log.prepend(item);
  while (ui.log.children.length > 30) ui.log.lastElementChild.remove();
}

function applyNextEvent() {
  const event = events[cursor];
  if (!event) return false;
  renderer.applyEvent(event);
  cursor += 1;
  frame = Number(event.frame) || frame;
  if (event.type === "vm.step") {
    instructionCount += Number(event.instructions) || 0;
    stackDepth = Number(event.stackDepth) || 0;
    heapBytes = Number(event.heapBytes) || 0;
  }
  appendLog(event);
  updateMetrics();
  return true;
}

function resetScene() {
  setRunning(false);
  cursor = 0;
  frame = 0;
  instructionCount = 0;
  stackDepth = 0;
  heapBytes = 0;
  renderer.reset();
  clearLog();
  updateMetrics();
}

function previewScene() {
  resetScene();
  while (applyNextEvent()) { /* preview every event while paused */ }
  setRunning(false);
}

function runScene() {
  try {
    events = parseEvents(ui.source.value, sourceName);
  } catch (error) {
    setRunning(false);
    setError(error.message);
    return;
  }
  setError("");
  resetScene();
  setRunning(true);
}

function parseNumberList(raw) {
  return raw.split(",").map((value) => Number(value.trim()));
}

function parseQian(source) {
  const parsed = [];
  let nextId = 1;
  source.split(/\r?\n/).forEach((line, index) => {
    const clean = line.replace(/\/\/.*$/, "").trim();
    if (!clean) return;
    const match = clean.match(/^(clear|cube|rotate|color)\s*\(([^)]*)\)\s*;?$/i);
    if (!match) return;
    const numbers = parseNumberList(match[2]);
    const command = match[1].toLowerCase();
    if (command === "clear") parsed.push({ type: "render.clear", frame: index, color: [...numbers, 1].slice(0, 4) });
    if (command === "cube") {
      const id = nextId;
      nextId += 1;
      parsed.push({ type: "render.cube", frame: index, id, position: numbers.slice(0, 3), size: numbers[3] || 2, color: [0.22, 0.72, 1, 1], spin: [0, 0.65, 0] });
    }
    if (command === "rotate") parsed.push({ type: "render.rotate", frame: index, id: numbers[0] || 1, rotation: numbers.slice(1, 4) });
    if (command === "color") parsed.push({ type: "render.color", frame: index, id: numbers[0] || 1, color: [...numbers.slice(1, 5), 1].slice(0, 4) });
  });
  if (!parsed.length) throw new Error("没有找到可识别的 scene.qian 调用。支持 clear、cube、rotate、color。");
  return parsed;
}

function parseEvents(text, filename = "scene.json") {
  const trimmed = text.trim();
  if (!trimmed) throw new Error("事件文件为空。");
  if (filename.toLowerCase().endsWith(".qian") || trimmed.includes("cube(") || trimmed.includes("clear(")) return parseQian(trimmed);
  let value;
  try {
    value = JSON.parse(trimmed);
  } catch {
    const lines = trimmed.split(/\r?\n/).filter(Boolean);
    value = lines.map((line) => JSON.parse(line));
  }
  const parsed = Array.isArray(value) ? value : value.events;
  if (!Array.isArray(parsed)) throw new Error("JSON 事件需要数组，或使用 { events: [...] } 包装。");
  const valid = parsed.filter((event) => event && typeof event.type === "string");
  if (!valid.length) throw new Error("没有可渲染事件。");
  return valid;
}

function loadEvents(nextEvents, label) {
  events = nextEvents;
  sourceName = label;
  ui.sceneLabel.textContent = label;
  ui.source.value = label.endsWith("scene.qian") ? EXAMPLE_SOURCE : JSON.stringify(events, null, 2);
  previewScene();
  setError("");
}

function animationLoop(time) {
  if (running && time - lastEventTime > 260) {
    lastEventTime = time;
    if (!applyNextEvent()) setRunning(false);
  }
  renderer.render(time, running);
  updateMetrics();
  window.requestAnimationFrame(animationLoop);
}

ui.run.addEventListener("click", runScene);
ui.pause.addEventListener("click", () => setRunning(false));
ui.reset.addEventListener("click", resetScene);
ui.clearLog.addEventListener("click", clearLog);
ui.loadExample.addEventListener("click", () => loadEvents(EXAMPLE_EVENTS.slice(), "内置 scene.qian"));
ui.file.addEventListener("change", async () => {
  const file = ui.file.files?.[0];
  if (!file) return;
  try {
    loadEvents(parseEvents(await file.text(), file.name), file.name);
  } catch (error) {
    setError(error.message);
  }
});

ui.source.value = EXAMPLE_SOURCE;
try {
  renderer = createRenderer(ui.canvas);
  clearLog();
  previewScene();
  window.requestAnimationFrame(animationLoop);
} catch (error) {
  setError(`${error.message} 可先使用 cargo run -p qian-cli -- run examples/hello.qian --json 检查事件输出。`);
  ui.run.disabled = true;
  ui.pause.disabled = true;
  ui.reset.disabled = true;
}

