import { createConsoleControls, createConsoleDisplay, playConsoleTone } from "./console.js";
import { encodeCartridge, readCartridge } from "./cartridge.js";

const ui = Object.fromEntries([
  "gameCanvas", "gameControls", "gameTitle", "gameDescription", "gameStatus", "gameFrame", "gameError",
  "gameOutput", "runButton", "pauseButton", "frameButton", "resetButton", "fileInput", "downloadButton",
  "lanternButton", "starfallButton", "offlineStatus", "catalogFilters", "catalogGrid",
].map((name) => [name, document.getElementById(name)]));

const encoder = new TextEncoder();
const saveStorageKey = (title) => `qian-player:save:${title}`;

function readStoredSave(title) {
  try {
    return localStorage.getItem(saveStorageKey(title)) ?? "";
  } catch {
    return "";
  }
}

function writeStoredSave(title, value) {
  if (!title || !value || /^0(,0)*$/.test(value)) return;
  try {
    localStorage.setItem(saveStorageKey(title), value);
  } catch {
    // Ignore storage quota or disabled storage errors.
  }
}

const display = createConsoleDisplay(ui.gameCanvas);
const controls = createConsoleControls(ui.gameCanvas, ui.gameControls);
const frameDelay = 100;
const frameStates = new Set(["ready", "presented"]);
const pending = new Map();
let worker;
let requestId = 0;
let generation = 0;
let status;
let cartridge;
let timer;
let busy = false;
let playing = false;
let exportable = false;
let catalogItems = [];
let activeFilter = "all";
let activeCatalogId = "lantern";

function requestRuntime(operation, argument) {
  if (!worker) {
    worker = new Worker(new URL("./runtime-worker.js", import.meta.url), { type: "module" });
    worker.addEventListener("message", ({ data: { id, result, error } }) => {
      const request = pending.get(id);
      if (!request) return;
      pending.delete(id);
      if (error) request.reject(new Error(error));
      else request.resolve(result);
    });
    worker.addEventListener("error", (event) => {
      const trouble = new Error(event.message || "游戏运行环境无法启动。");
      for (const request of pending.values()) request.reject(trouble);
      pending.clear();
      worker.terminate();
      worker = undefined;
    });
  }
  const id = ++requestId;
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    worker.postMessage({ id, operation, argument });
  });
}

function showStatus(label) {
  if (ui.gameStatus.textContent !== label) ui.gameStatus.textContent = label;
  const canAdvance = frameStates.has(status) && !busy && !playing;
  ui.runButton.disabled = !canAdvance;
  ui.pauseButton.disabled = !playing;
  ui.frameButton.disabled = !canAdvance;
  ui.resetButton.disabled = !cartridge;
  ui.downloadButton.disabled = !exportable;
}

function showError(message = "") {
  ui.gameError.hidden = !message;
  ui.gameError.textContent = message;
}

function stop() {
  playing = false;
  clearTimeout(timer);
}

function applyResult(result) {
  status = result.status;
  if (Number.isInteger(result.frame)) ui.gameFrame.textContent = String(result.frame);
  if (result.pixels) display.update(result.pixels);
  if (Array.isArray(result.tones)) {
    for (const [freq, durationMs] of result.tones) playConsoleTone(freq, durationMs);
  }
  if (result.save && cartridge) writeStoredSave(cartridge.title, result.save);
  if (result.output?.length) {
    const text = ui.gameOutput.textContent + result.output.join("\n") + "\n";
    ui.gameOutput.textContent = text.slice(-16000);
    ui.gameOutput.hidden = false;
  }
  if (status === "error") {
    const location = result.line ? `第 ${result.line} 行，第 ${result.column ?? 1} 列。\n` : "";
    showError(location + (result.message ?? "游戏运行失败。"));
  }
}

function updateStatus() {
  if (status === "error") showStatus("执行出错");
  else if (status === "finished") showStatus("执行完成");
  else showStatus(playing ? "运行中" : "已暂停");
}

async function advance(mask = controls.sample()) {
  const activeGeneration = generation;
  busy = true;
  showStatus(playing ? "运行中" : "执行中");
  try {
    const result = await requestRuntime("frame", mask);
    if (activeGeneration === generation) applyResult(result);
  } catch (error) {
    if (activeGeneration === generation) applyResult({ status: "error", message: error.message });
  } finally {
    if (activeGeneration === generation) {
      busy = false;
      if (!frameStates.has(status)) stop();
      updateStatus();
      if (playing) timer = setTimeout(() => void advance(), frameDelay);
    }
  }
}

async function loadCartridge(read) {
  const activeGeneration = ++generation;
  stop();
  controls.reset();
  busy = true;
  exportable = false;
  showError();
  showStatus("正在载入游戏");
  try {
    const nextCartridge = await read();
    if (activeGeneration !== generation) return;
    const result = await requestRuntime(nextCartridge.type, nextCartridge.bytes);
    if (activeGeneration !== generation) return;
    cartridge = nextCartridge;
    activeCatalogId = cartridge.id ?? "";
    renderCatalog();
    ui.gameTitle.textContent = cartridge.title;
    ui.gameDescription.textContent = cartridge.description ?? "";
    ui.gameDescription.hidden = !cartridge.description;
    ui.gameFrame.textContent = "0";
    ui.gameOutput.textContent = "";
    ui.gameOutput.hidden = true;
    display.reset();
    applyResult(result);
    if (status === "ready") {
      const saved = readStoredSave(cartridge.title);
      if (saved) {
        const restored = await requestRuntime("load_save", encoder.encode(saved));
        if (activeGeneration !== generation) return;
        applyResult(restored);
      }
    }
    exportable = status === "ready";
    if (status === "ready") await advance(0);
  } catch (error) {
    if (activeGeneration === generation) applyResult({ status: "error", message: error.message });
  } finally {
    if (activeGeneration === generation) {
      busy = false;
      updateStatus();
    }
  }
}

async function loadBundled(entry) {
  const response = await fetch(entry.qbc);
  if (!response.ok) throw new Error(`无法载入《${entry.title}》（HTTP ${response.status}）。`);
  return {
    id: entry.id,
    title: entry.title,
    description: entry.description,
    type: "bytecode",
    bytes: new Uint8Array(await response.arrayBuffer()),
  };
}

async function loadLantern() {
  return loadBundled({
    id: "lantern",
    title: "灯径 · Lantern",
    description: "收集三盏灯，再穿过出口。",
    qbc: "./lantern.qbc",
  });
}

async function loadStarfall() {
  return loadBundled({
    id: "starfall",
    title: "星匣 · Star Vault",
    description: "操控飞船收集三枚星晶；空格随时存档，进度自动恢复。",
    qbc: "./starfall.qbc",
  });
}

function renderCatalog() {
  if (!ui.catalogGrid) return;
  ui.catalogGrid.replaceChildren();
  const visible = activeFilter === "all"
    ? catalogItems
    : catalogItems.filter((item) => item.category === activeFilter);
  for (const item of visible) {
    const card = document.createElement("button");
    card.type = "button";
    card.className = "catalog-card" + (item.id === activeCatalogId ? " active" : "");
    card.dataset.cartridgeId = item.id;

    const head = document.createElement("div");
    head.className = "catalog-card-head";
    const title = document.createElement("strong");
    title.textContent = item.title;
    const badge = document.createElement("span");
    badge.className = "catalog-badge";
    badge.textContent = item.category === "template" ? "模板" : "游戏";
    head.append(title, badge);

    const desc = document.createElement("p");
    desc.textContent = item.description;

    const tags = document.createElement("div");
    tags.className = "catalog-tags";
    for (const tag of item.tags ?? []) {
      const span = document.createElement("span");
      span.textContent = tag;
      tags.append(span);
    }

    card.append(head, desc, tags);
    card.addEventListener("click", () => void loadCartridge(() => loadBundled(item)));
    ui.catalogGrid.append(card);
  }
}

async function initCatalog() {
  try {
    const response = await fetch("./catalog.json");
    if (!response.ok) return;
    const data = await response.json();
    if (data?.format === "qian-catalog" && Array.isArray(data.items)) {
      catalogItems = data.items;
      renderCatalog();
    }
  } catch {
    // Catalog is optional; bundled quick-load buttons remain usable.
  }
}

ui.catalogFilters?.addEventListener("click", (event) => {
  const button = event.target.closest("button[data-filter]");
  if (!button) return;
  activeFilter = button.dataset.filter;
  for (const item of ui.catalogFilters.querySelectorAll("button[data-filter]")) {
    item.classList.toggle("active", item === button);
  }
  renderCatalog();
});

ui.runButton.addEventListener("click", () => {
  ui.gameCanvas.focus();
  playing = true;
  void advance();
});
ui.pauseButton.addEventListener("click", () => {
  stop();
  showStatus(busy ? "正在暂停" : "已暂停");
});
ui.frameButton.addEventListener("click", () => {
  ui.gameCanvas.focus();
  void advance();
});
ui.resetButton.addEventListener("click", () => void loadCartridge(() => cartridge));
ui.fileInput.addEventListener("change", () => {
  const file = ui.fileInput.files?.[0];
  ui.fileInput.value = "";
  if (file) void loadCartridge(() => readCartridge(file));
});
ui.downloadButton.addEventListener("click", () => {
  const file = new Blob([encodeCartridge(cartridge)], { type: "application/json" });
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  const filename = cartridge.title.replace(/[<>:"/\\|?*\u0000-\u001f]/g, "-").trim();
  link.href = url;
  link.download = `${filename}.qcart`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
});
ui.lanternButton.addEventListener("click", () => void loadCartridge(loadLantern));
ui.starfallButton?.addEventListener("click", () => void loadCartridge(loadStarfall));

if ("serviceWorker" in navigator) {
  const script = new URL("./service-worker.js", import.meta.url);
  const showOfflineStatus = () => {
    ui.offlineStatus.hidden = navigator.serviceWorker.controller?.scriptURL !== script.href;
  };
  navigator.serviceWorker.addEventListener("controllerchange", showOfflineStatus);
  showOfflineStatus();
  navigator.serviceWorker.register(script, { updateViaCache: "none" }).catch(() => {});
}

void initCatalog();
void loadCartridge(loadLantern);
