import { createRenderer } from "../renderer/index.js";
import { createConsoleControls, createConsoleDisplay } from "./console.js";
import { parseEvents } from "./events.js";
import { createFrameTrace } from "./trace.js";

const ui = Object.fromEntries([
  "glCanvas", "sourceInput", "runButton", "pauseButton", "stepButton", "resetButton", "fileInput",
  "exampleSelect", "clearLogButton", "eventLog", "runStatus", "statusDot", "sceneLabel", "eventProgress",
  "errorBanner", "webglError", "frameValue", "drawValue", "instructionValue", "stackValue", "callValue",
  "heapValue", "locationValue", "operationValue", "stackContents", "localsContents", "outputLog",
  "consoleCanvas", "consoleStage", "consoleControls", "frameButton", "downloadButton", "exportCartButton",
  "traceContent", "traceInput", "traceCoverage", "traceEmpty", "traceRows", "traceSource", "tracePixelStatus",
  "tracePixelView", "tracePixelMark", "traceFrameSelect", "traceReturnLive", "traceStageLabel", "traceView",
].map((id) => [id, document.getElementById(id)]));

const examples = new Map([
  ["lantern.qian", "灯径 · Lantern"],
  ["starfall.qian", "星匣 · Star Vault"],
  ["comet.qian", "彗阵 · Comet Dash"],
  ["crypt.qian", "幽牢 · Crypt Run"],
  ["arcade-starter.qian", "模板 · 街机起步"],
  ["puzzle-starter.qian", "模板 · 网格解谜"],
  ["scene.qian", "旋转立方体"],
  ["pixel-orbit.qian", "像素轨道"],
]);
const consoleDisplay = createConsoleDisplay(ui.consoleCanvas);
const controls = createConsoleControls(ui.consoleCanvas, ui.consoleControls);
let renderer;
let session;
let state;
let recording = null;
let frame = 0;
let cursor = 0;
let generation = 0;
let timer;
let playing = false;
let busy = false;
let finished = false;
let consoleMode = false;
let sourceName = "cartridge.qian";
let historicalScene;
let highlightedPixel;

const frameTrace = createFrameTrace(ui, {
  readSource: () => ui.sourceInput.value,
  canvasWidth: ui.consoleCanvas.width,
  preview(entry) {
    if (consoleMode) consoleDisplay.preview(entry?.pixels);
    historicalScene = entry?.scene;
    ui.traceStageLabel.hidden = !entry;
    ui.traceStageLabel.textContent = entry
      ? entry.pixels || entry.scene ? `回看 ${entry.label}` : `回看 ${entry.label} · 无画面快照`
      : "";
    draw();
  },
  markPixel(x, y) {
    highlightedPixel = x === undefined ? undefined : [x, y];
    positionPixelMark();
  },
});

function showError(message = "") {
  ui.errorBanner.textContent = message;
  ui.errorBanner.hidden = !message;
}

function showStatus(status) {
  ui.runStatus.textContent = status;
  ui.statusDot.classList.toggle("running", playing);
  const invalidRecording = ui.sourceInput.dataset.mode === "events" && !recording;
  ui.runButton.disabled = playing || busy || invalidRecording;
  ui.pauseButton.disabled = !playing;
  ui.stepButton.disabled = playing || busy || finished || invalidRecording;
  ui.frameButton.disabled = ui.stepButton.disabled;
  const canDownload = ui.sourceInput.dataset.mode === "qian" && Boolean(ui.sourceInput.value.trim());
  ui.downloadButton.disabled = !canDownload;
  if (ui.exportCartButton) ui.exportCartButton.disabled = !canDownload;
}

function draw() {
  if (consoleMode) {
    positionPixelMark();
    ui.drawValue.textContent = String(consoleDisplay.drawCalls);
    return;
  }
  if (historicalScene) renderer?.renderScene(historicalScene);
  else renderer?.render();
  ui.drawValue.textContent = String(renderer?.drawCalls ?? 0);
}

function positionPixelMark() {
  ui.tracePixelMark.hidden = !highlightedPixel || !consoleMode;
  if (ui.tracePixelMark.hidden) return;
  const [x, y] = highlightedPixel;
  const { left, top, scale } = consoleGeometry();
  const stage = ui.consoleStage.closest(".stage-card").getBoundingClientRect();
  Object.assign(ui.tracePixelMark.style, {
    left: `${left - stage.left + x * scale}px`,
    top: `${top - stage.top + y * scale}px`,
    width: `${scale}px`, height: `${scale}px`,
  });
}

function consoleGeometry() {
  const canvas = ui.consoleCanvas;
  const rect = canvas.getBoundingClientRect();
  const scale = Math.min(rect.width / canvas.width, rect.height / canvas.height);
  return {
    left: rect.left + (rect.width - canvas.width * scale) / 2,
    top: rect.top + (rect.height - canvas.height * scale) / 2,
    scale,
  };
}

ui.consoleCanvas.addEventListener("click", (event) => {
  if (playing || busy) return;
  const { left, top, scale } = consoleGeometry();
  const canvas = ui.consoleCanvas;
  const x = Math.floor((event.clientX - left) / scale);
  const y = Math.floor((event.clientY - top) / scale);
  if (x >= 0 && x < canvas.width && y >= 0 && y < canvas.height && frameTrace.inspectPixel(x, y)) {
    ui.traceSource.scrollIntoView({ block: "nearest" });
  }
});

function showConsole(visible) {
  consoleMode = visible;
  ui.consoleStage.hidden = !visible;
  ui.frameButton.hidden = ui.sourceInput.dataset.mode === "events" && !visible;
  ui.glCanvas.hidden = visible;
  ui.webglError.hidden = visible || !ui.webglError.textContent;
}

function activateConsole() {
  if (consoleMode) return;
  showConsole(true);
  if (playing && [ui.runButton, document.body].includes(document.activeElement)) ui.consoleCanvas.focus();
}

function isConsoleEvent(event) {
  return event.type === "render.screen" || event.type === "render.pixel";
}

function updateMetrics() {
  ui.eventProgress.textContent = recording ? `${cursor} / ${recording.length}` : String(cursor);
  ui.frameValue.textContent = String(frame);
  ui.instructionValue.textContent = state?.instructions ?? "—";
  ui.stackValue.textContent = state?.stackDepth ?? "—";
  ui.callValue.textContent = state?.callDepth ?? "—";
  ui.heapValue.textContent = state?.heapBytes === undefined ? "—" : `${state.heapBytes} B`;
  ui.locationValue.textContent = state?.function ? `${state.function}:${state.pc}` : "—";
  ui.operationValue.textContent = state?.instruction ?? "—";
  ui.stackContents.textContent = `操作数栈 ${JSON.stringify(state?.stack ?? [])}`;
  ui.localsContents.textContent = `局部变量 ${JSON.stringify(state?.locals ?? [])}`;
}

function clearLog() {
  const item = document.createElement("li");
  item.className = "empty";
  item.textContent = "等待事件…";
  ui.eventLog.replaceChildren(item);
}

function logItem(event) {
  const item = document.createElement("li");
  const type = document.createElement("span");
  const details = document.createElement("span");
  type.textContent = event.type;
  details.textContent = `帧 ${event.frame ?? frame}`;
  item.append(type, details);
  return item;
}

function applyEvents(events) {
  const logEvents = [];
  let trace;
  for (const event of events) {
    if (event.type === "vm.trace") {
      if (!recording) trace = event;
      continue;
    }
    if (event.type === "vm.state") {
      state = event;
      if (event.console === true) activateConsole();
      finished = event.status === "finished" || event.status === "error";
      if (event.status === "error") showError(event.message);
      continue;
    }
    if (event.type === "vm.step") {
      state = { ...state, ...event, instructions: (state?.instructions ?? 0) + (event.instructions ?? 0) };
    }
    if (Number.isFinite(event.frame)) frame = event.frame;
    if (event.type === "render.present") frame += 1;
    if (event.type === "vm.output") {
      const output = `${ui.outputLog.textContent}${event.text}\n`;
      const retained = output.slice(-16000);
      ui.outputLog.textContent = retained.length < output.length ? `…\n${retained}` : retained;
    }
    if (isConsoleEvent(event)) activateConsole();
    if (consoleMode) consoleDisplay.applyEvent(event);
    renderer?.applyEvent(event);
    if (!recording) cursor += 1;
    logEvents.push(event.frame == null ? { ...event, frame } : event);
  }
  if (logEvents.length) {
    ui.eventLog.querySelector(".empty")?.remove();
    const recent = logEvents.slice(-30).reverse().map(logItem);
    ui.eventLog.prepend(...recent);
    while (ui.eventLog.children.length > 30) ui.eventLog.lastElementChild.remove();
  }
  updateMetrics();
  if (trace) {
    const snapshot = consoleMode
      ? { pixels: consoleDisplay.snapshot() }
      : { scene: renderer?.captureScene() };
    frameTrace.record(trace, snapshot, playing);
  }
  draw();
}

async function closeSession(id) {
  if (id) {
    await fetch(`/api/session/${id}`, { method: "DELETE", keepalive: true }).catch(() => {});
  }
}

function resetScene() {
  generation += 1;
  clearTimeout(timer);
  void closeSession(session);
  session = undefined;
  state = undefined;
  playing = false;
  busy = false;
  finished = false;
  cursor = 0;
  frame = 0;
  renderer?.reset();
  consoleDisplay.reset();
  frameTrace.reset(Boolean(recording));
  controls.reset();
  ui.outputLog.textContent = "";
  clearLog();
  showError();
  showStatus("就绪");
  updateMetrics();
  draw();
}

async function requestEvents(url, options) {
  const response = await fetch(url, { method: "POST", ...options });
  if (!response.ok) {
    const diagnostic = await response.json().catch(() => ({}));
    throw new Error(diagnostic.message ?? `Playground 请求失败（${response.status}）。`);
  }
  const id = response.headers.get("X-Qian-Session");
  try {
    return { id, events: parseEvents(await response.text()) };
  } catch (error) {
    void closeSession(id);
    throw error;
  }
}

async function advance(command = "step") {
  const activeGeneration = generation;
  busy = true;
  showStatus(playing ? "运行中" : "执行中");
  try {
    if (recording) {
      const start = cursor;
      do {
        cursor += 1;
      } while (consoleMode && command === "frame" && cursor < recording.length &&
        recording[cursor - 1].type !== "render.present");
      applyEvents(recording.slice(start, cursor));
      finished = cursor === recording.length;
    } else {
      if (!session) {
        const initial = await requestEvents("/api/session", {
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ source: ui.sourceInput.value }),
        });
        if (activeGeneration !== generation) {
          void closeSession(initial.id);
          return;
        }
        session = initial.id;
        applyEvents(initial.events);
      }
      if (session && !finished) {
        const params = new URLSearchParams();
        if (command === "frame") {
          params.set("trace", "1");
          if (consoleMode) params.set("buttons", controls.sample());
        }
        const input = params.size ? `?${params}` : "";
        const result = await requestEvents(`/api/session/${session}/${command}${input}`);
        if (activeGeneration !== generation) return;
        applyEvents(result.events);
        if (finished) session = undefined;
      }
    }
  } catch (error) {
    if (activeGeneration !== generation) return;
    void closeSession(session);
    session = undefined;
    playing = false;
    finished = true;
    showError(error.message);
  } finally {
    if (activeGeneration === generation) {
      busy = false;
      if (finished) playing = false;
      if (!playing) frameTrace.refresh();
      showStatus(!ui.errorBanner.hidden ? "执行出错" : finished ? "执行完成" : playing ? "运行中" : "已暂停");
      if (playing) timer = setTimeout(() => void advance("frame"), consoleMode ? 100 : 140);
    }
  }
}

function setSource(source, label, mode = "qian", filename = label) {
  recording = mode === "events" ? parseEvents(source) : null;
  sourceName = filename;
  ui.sourceInput.value = source;
  ui.sourceInput.dataset.mode = mode;
  ui.sceneLabel.textContent = label;
  showConsole(Boolean(recording?.some(isConsoleEvent)));
  resetScene();
}

async function loadExample(filename) {
  resetScene();
  busy = true;
  showStatus("载入示例中");
  const activeGeneration = generation;
  try {
    const response = await fetch(`./${filename}`);
    if (!response.ok) throw new Error("无法载入示例。");
    const source = await response.text();
    if (activeGeneration === generation) {
      setSource(source, examples.get(filename), "qian", filename);
      await advance("frame");
    }
  } catch (error) {
    if (activeGeneration === generation) {
      busy = false;
      showError(error.message);
      showStatus("载入失败");
    }
  }
}

ui.runButton.addEventListener("click", () => {
  if (finished) resetScene();
  if (consoleMode) ui.consoleCanvas.focus();
  playing = true;
  void advance("frame");
});
ui.pauseButton.addEventListener("click", () => {
  playing = false;
  clearTimeout(timer);
  frameTrace.refresh();
  showStatus(busy ? "正在暂停" : "已暂停");
});
ui.stepButton.addEventListener("click", () => void advance());
ui.frameButton.addEventListener("click", () => {
  if (consoleMode) ui.consoleCanvas.focus();
  void advance("frame");
});
ui.resetButton.addEventListener("click", resetScene);
ui.clearLogButton.addEventListener("click", clearLog);
ui.downloadButton.addEventListener("click", () => {
  const file = new Blob([ui.sourceInput.value], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = sourceName;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
});
ui.exportCartButton?.addEventListener("click", () => {
  const stem = sourceName.replace(/\.qian$/i, "").trim() || "cartridge";
  const title = examples.get(sourceName) ?? stem;
  const manifest = JSON.stringify({
    format: "qian-cart",
    version: 1,
    title,
    source: ui.sourceInput.value,
  }, null, 2);
  const file = new Blob([manifest], { type: "application/json;charset=utf-8" });
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = `${stem}.qcart`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
});
ui.exampleSelect.addEventListener("change", () => {
  const { value } = ui.exampleSelect;
  if (examples.has(value)) void loadExample(value);
  ui.exampleSelect.value = "";
});
ui.sourceInput.addEventListener("input", () => {
  showConsole(false);
  resetScene();
  if (ui.sourceInput.dataset.mode === "events") {
    try {
      recording = parseEvents(ui.sourceInput.value);
      showConsole(recording.some(isConsoleEvent));
      updateMetrics();
      showStatus("就绪");
    } catch (error) {
      recording = null;
      finished = true;
      showError(error.message);
      showStatus("事件格式错误");
    }
  }
});
ui.fileInput.addEventListener("change", async () => {
  const file = ui.fileInput.files?.[0];
  if (!file) return;
  ui.fileInput.value = "";
  resetScene();
  busy = true;
  showStatus("载入文件中");
  const activeGeneration = generation;
  try {
    const source = await file.text();
    if (activeGeneration === generation) {
      setSource(source, file.name, file.name.toLowerCase().endsWith(".qian") ? "qian" : "events");
    }
  } catch (error) {
    if (activeGeneration === generation) {
      busy = false;
      showError(error.message);
      showStatus("载入失败");
    }
  }
});

try {
  renderer = createRenderer(ui.glCanvas);
  new ResizeObserver(draw).observe(ui.glCanvas);
} catch (error) {
  ui.webglError.textContent = error.message;
  ui.webglError.hidden = false;
}
new ResizeObserver(positionPixelMark).observe(ui.consoleCanvas);
window.addEventListener("pagehide", resetScene);
const example = new URLSearchParams(location.search).get("example");
const initialExample = example && examples.has(`${example}.qian`) ? `${example}.qian` : "scene.qian";
void loadExample(initialExample);
