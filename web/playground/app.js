import { createRenderer } from "../renderer/index.js";
import { parseEvents } from "./events.js";

const ui = Object.fromEntries([
  "glCanvas", "sourceInput", "runButton", "pauseButton", "stepButton", "resetButton", "fileInput",
  "exampleSelect", "clearLogButton", "eventLog", "runStatus", "statusDot", "sceneLabel", "eventProgress",
  "errorBanner", "webglError", "frameValue", "drawValue", "instructionValue", "stackValue", "callValue",
  "heapValue", "locationValue", "operationValue", "stackContents", "localsContents", "outputLog",
].map((id) => [id, document.getElementById(id)]));

const frameDelay = 140;
const examples = new Map([
  ["scene.qian", "旋转立方体"],
  ["pixel-orbit.qian", "像素轨道"],
]);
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
}

function draw() {
  renderer?.render();
  ui.drawValue.textContent = String(renderer?.drawCalls ?? 0);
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

function appendLog(event) {
  ui.eventLog.querySelector(".empty")?.remove();
  const item = document.createElement("li");
  const type = document.createElement("span");
  const details = document.createElement("span");
  type.textContent = event.type;
  details.textContent = `帧 ${event.frame ?? frame}`;
  item.append(type, details);
  ui.eventLog.prepend(item);
  while (ui.eventLog.children.length > 30) ui.eventLog.lastElementChild.remove();
}

function applyEvents(events) {
  for (const event of events) {
    if (event.type === "vm.state") {
      state = event;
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
    renderer?.applyEvent(event);
    if (!recording) cursor += 1;
    appendLog(event);
  }
  updateMetrics();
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
      cursor += 1;
      applyEvents([recording[cursor - 1]]);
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
        const result = await requestEvents(`/api/session/${session}/${command}`);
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
      showStatus(!ui.errorBanner.hidden ? "执行出错" : finished ? "执行完成" : playing ? "运行中" : "已暂停");
      if (playing) timer = setTimeout(() => void advance("frame"), frameDelay);
    }
  }
}

function setSource(source, label, mode = "qian") {
  recording = mode === "events" ? parseEvents(source) : null;
  ui.sourceInput.value = source;
  ui.sourceInput.dataset.mode = mode;
  ui.sceneLabel.textContent = label;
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
      setSource(source, examples.get(filename));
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
  playing = true;
  void advance("frame");
});
ui.pauseButton.addEventListener("click", () => {
  playing = false;
  clearTimeout(timer);
  showStatus(busy ? "正在暂停" : "已暂停");
});
ui.stepButton.addEventListener("click", () => void advance());
ui.resetButton.addEventListener("click", resetScene);
ui.clearLogButton.addEventListener("click", clearLog);
ui.exampleSelect.addEventListener("change", () => {
  const { value } = ui.exampleSelect;
  if (examples.has(value)) void loadExample(value);
  ui.exampleSelect.value = "";
});
ui.sourceInput.addEventListener("input", () => {
  resetScene();
  if (ui.sourceInput.dataset.mode === "events") {
    try {
      recording = parseEvents(ui.sourceInput.value);
      updateMetrics();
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
  const activeGeneration = generation;
  ui.fileInput.value = "";
  try {
    const source = await file.text();
    if (activeGeneration === generation) {
      setSource(source, file.name, file.name.toLowerCase().endsWith(".qian") ? "qian" : "events");
    }
  } catch (error) {
    if (activeGeneration === generation) showError(error.message);
  }
});

try {
  renderer = createRenderer(ui.glCanvas);
  new ResizeObserver(draw).observe(ui.glCanvas);
} catch (error) {
  ui.webglError.textContent = error.message;
  ui.webglError.hidden = false;
}
window.addEventListener("pagehide", resetScene);
void loadExample("scene.qian");
