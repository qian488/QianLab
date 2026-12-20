import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { DebugSession } from "./debug-session.mjs";

const host = "127.0.0.1";
const port = Number(process.env.QIAN_WEB_PORT ?? 5173);
const origin = `http://${host}:${port}`;
const repository = fileURLToPath(new URL("../", import.meta.url));
const executable = join(repository, "target", "debug", process.platform === "win32" ? "qian.exe" : "qian");
const sourceLimit = 64 * 1024;
const sessionLimit = 8;
const sessionLifetime = 5 * 60 * 1000;
const routes = new Map([
  ["/web/playground/", ["playground/index.html", "text/html"]],
  ["/web/playground/styles.css", ["playground/styles.css", "text/css"]],
  ["/web/playground/app.js", ["playground/app.js", "text/javascript"]],
  ["/web/playground/console.js", ["playground/console.js", "text/javascript"]],
  ["/web/playground/events.js", ["playground/events.js", "text/javascript"]],
  ["/web/playground/trace.js", ["playground/trace.js", "text/javascript"]],
  ["/web/playground/scene.qian", ["playground/scene.qian", "text/plain"]],
  ["/web/playground/pixel-orbit.qian", ["playground/pixel-orbit.qian", "text/plain"]],
  ["/web/playground/lantern.qian", ["../examples/lantern.qian", "text/plain"]],
  ["/web/playground/starfall.qian", ["../examples/starfall.qian", "text/plain"]],
  ["/web/playground/comet.qian", ["../examples/comet.qian", "text/plain"]],
  ["/web/playground/crypt.qian", ["../examples/crypt.qian", "text/plain"]],
  ["/web/playground/arcade-starter.qian", ["../examples/templates/arcade-starter.qian", "text/plain"]],
  ["/web/playground/puzzle-starter.qian", ["../examples/templates/puzzle-starter.qian", "text/plain"]],
  ["/web/renderer/index.js", ["renderer/index.js", "text/javascript"]],
  ["/web/kernel-lab/", ["kernel-lab/index.html", "text/html"]],
  ["/web/kernel-lab/styles.css", ["kernel-lab/styles.css", "text/css"]],
  ["/web/kernel-lab/app.js", ["kernel-lab/app.js", "text/javascript"]],
  ["/web/kernel-lab/parser.js", ["kernel-lab/parser.js", "text/javascript"]],
  ["/web/kernel-lab/sandbox.js", ["kernel-lab/sandbox.js", "text/javascript"]],
  ["/web/kernel-lab/data/traces.json", ["kernel-lab/data/traces.json", "application/json"]],
  ["/web/os-live/", ["os-live/index.html", "text/html"]],
  ["/web/os-live/styles.css", ["os-live/styles.css", "text/css"]],
  ["/web/os-live/app.js", ["os-live/app.js", "text/javascript"]],
  ["/web/os-live/qian_wasm.wasm", ["dist/player/qian_wasm.wasm", "application/wasm"]],
  ["/web/player/qian_wasm.wasm", ["dist/player/qian_wasm.wasm", "application/wasm"]],
  ["/web/player/lantern.qbc", ["dist/player/lantern.qbc", "application/octet-stream"]],
  ["/web/player/starfall.qbc", ["dist/player/starfall.qbc", "application/octet-stream"]],
  ["/web/player/comet.qbc", ["dist/player/comet.qbc", "application/octet-stream"]],
  ["/web/player/crypt.qbc", ["dist/player/crypt.qbc", "application/octet-stream"]],
  ["/web/README.md", ["README.md", "text/plain"]],
]);

const sessions = new Map();
let startingSessions = 0;

function send(response, status, contentType, body, headers = {}) {
  response.writeHead(status, {
    "Content-Type": `${contentType}; charset=utf-8`,
    "Cache-Control": "no-store",
    "X-Content-Type-Options": "nosniff",
    ...headers,
  });
  response.end(body);
}

function sendJson(response, status, body) {
  send(response, status, "application/json", JSON.stringify(body));
}

async function readSource(request) {
  const chunks = [];
  let size = 0;
  for await (const chunk of request.iterator({ destroyOnReturn: false })) {
    size += chunk.length;
    if (size > sourceLimit) {
      request.resume();
      return { tooLarge: true };
    }
    chunks.push(chunk);
  }
  const { source } = JSON.parse(Buffer.concat(chunks).toString("utf8")) ?? {};
  return { source };
}

function closeSession(id) {
  const entry = sessions.get(id);
  if (!entry) return;
  clearTimeout(entry.expiration);
  sessions.delete(id);
  entry.debugger.close();
}

function startExpiration(id, entry) {
  clearTimeout(entry.expiration);
  entry.expiration = setTimeout(() => closeSession(id), sessionLifetime);
  entry.expiration.unref();
}

async function startSession(source, response) {
  if (sessions.size + startingSessions >= sessionLimit) {
    sendJson(response, 429, { message: "调试会话已满，请关闭其他 Playground 标签页后重试。" });
    return;
  }
  startingSessions += 1;
  let session;
  try {
    session = await DebugSession.start(executable, repository, source);
    const { data, state } = await session.exchange();
    if (response.destroyed || state.status !== "paused") {
      session.close();
      if (!response.destroyed) send(response, 200, "application/x-ndjson", data);
      return;
    }
    const id = randomUUID();
    const entry = { debugger: session };
    sessions.set(id, entry);
    startExpiration(id, entry);
    send(response, 201, "application/x-ndjson", data, { "X-Qian-Session": id });
  } catch (error) {
    session?.close();
    sendJson(response, 422, { message: error.message });
  } finally {
    startingSessions -= 1;
  }
}

async function runCommand(id, command, response) {
  const entry = sessions.get(id);
  if (!entry) {
    sendJson(response, 404, { message: "调试会话已结束，请重新运行脚本。" });
    return;
  }
  if (entry.debugger.busy) {
    sendJson(response, 409, { message: "正在执行上一条调试命令。" });
    return;
  }
  startExpiration(id, entry);
  try {
    const { data, state } = await entry.debugger.exchange(command);
    if (state.status === "paused" && state.message) {
      closeSession(id);
      sendJson(response, 422, { message: state.message });
      return;
    }
    if (state.status !== "paused") closeSession(id);
    send(response, 200, "application/x-ndjson", data);
  } catch (error) {
    closeSession(id);
    sendJson(response, 422, { message: error.message });
  }
}

async function route(request, response) {
  if (request.headers.host !== `${host}:${port}` ||
      (request.headers.origin && request.headers.origin !== origin)) {
    sendJson(response, 403, { message: "请通过 Playground 的本机地址访问。" });
    return;
  }

  const { pathname, searchParams } = new URL(request.url, origin);
  if (request.method === "GET" && pathname === "/") {
    response.writeHead(302, { Location: "/web/playground/?example=lantern" }).end();
    return;
  }
  if (request.method === "GET" && routes.has(pathname)) {
    const [filename, contentType] = routes.get(pathname);
    send(response, 200, contentType, await readFile(new URL(filename, import.meta.url)));
    return;
  }
  if (request.method === "GET" && pathname === "/api/qemu/capabilities") {
    const liveImg = join(repository, "os", "target", "buddy-signal", "release", "buddy-signal.img");
    sendJson(response, 200, {
      liveImageAvailable: existsSync(liveImg),
      replayAvailable: true,
      modes: ["replay", "live"],
    });
    return;
  }
  if (request.method === "GET" && pathname === "/api/qemu/stream") {
    const mode = searchParams.get("mode") === "live" ? "live" : "replay";
    response.writeHead(200, {
      "Content-Type": "text/event-stream; charset=utf-8",
      "Cache-Control": "no-cache",
      Connection: "keep-alive",
      "X-Content-Type-Options": "nosniff",
    });
    const emit = (event, payload) => {
      if (!response.destroyed) {
        response.write(`event: ${event}\ndata: ${JSON.stringify(payload)}\n\n`);
      }
    };
    const liveImg = join(repository, "os", "target", "buddy-signal", "release", "buddy-signal.img");
    if (mode === "live" && existsSync(liveImg)) {
      const qemuBin = process.platform === "win32"
        ? "C:\\Users\\Administrator\\AppData\\Local\\QianLab-QEMU\\qemu-system-x86_64.exe"
        : "qemu-system-x86_64";
      emit("status", { mode: "live", message: "正在启动本地 QEMU 实时串口桥接..." });
      const child = spawn(qemuBin, [
        "-machine", "pc,accel=tcg", "-m", "32M",
        "-drive", `format=raw,file=${liveImg}`, "-boot", "c", "-snapshot", "-no-reboot",
        "-display", "none", "-serial", "stdio", "-monitor", "none",
      ], { stdio: ["ignore", "pipe", "pipe"] });
      let buf = "";
      child.stdout.on("data", (chunk) => {
        buf += chunk.toString("utf8");
        const lines = buf.split("\n");
        buf = lines.pop() ?? "";
        for (const line of lines) {
          emit("serial", { line: line.replace(/\r$/, ""), source: "qemu-live" });
        }
      });
      child.on("error", (err) => {
        emit("status", { mode: "fallback", message: `QEMU 启动失败 (${err.message})，切换真实轨迹回放` });
        response.end();
      });
      child.on("close", () => {
        emit("done", { mode: "live" });
        if (!response.destroyed) response.end();
      });
      request.on("close", () => child.kill());
      return;
    }

    // Replay real exported QEMU Release telemetry live over SSE (works everywhere including CI).
    const traces = JSON.parse(await readFile(new URL("kernel-lab/data/traces.json", import.meta.url), "utf8"));
    const lines = [
      ...(traces.milestones?.buddy_log ?? []),
      ...(traces.milestones?.reactor_log ?? []),
      ...(traces.milestones?.selfhost_log ?? []),
    ].slice(0, 48);
    emit("status", { mode: "replay", total: lines.length, message: "已连接 SSE 实时遥测流（真实 QEMU Release 日志）" });
    let idx = 0;
    const timer = setInterval(() => {
      if (response.destroyed || idx >= lines.length) {
        clearInterval(timer);
        emit("done", { mode: "replay", sent: idx });
        if (!response.destroyed) response.end();
        return;
      }
      emit("serial", { index: idx + 1, line: lines[idx], source: "qemu-release-sse" });
      idx += 1;
    }, 35);
    request.on("close", () => clearInterval(timer));
    return;
  }
  if (request.method === "POST" && pathname === "/api/session") {
    if (request.headers["content-type"]?.split(";")[0] !== "application/json") {
      sendJson(response, 415, { message: "脚本请求需要使用 application/json。" });
      return;
    }
    let input;
    try {
      input = await readSource(request);
    } catch (error) {
      if (!(error instanceof SyntaxError)) throw error;
      sendJson(response, 400, { message: "请求中的 JSON 无法解析。" });
      return;
    }
    if (input.tooLarge) {
      sendJson(response, 413, { message: "脚本请求超过 64 KiB。" });
      return;
    }
    if (typeof input.source !== "string" || !input.source.trim()) {
      sendJson(response, 400, { message: "请输入 Qian 脚本。" });
      return;
    }
    await startSession(input.source, response);
    return;
  }
  const sessionPath = pathname.match(/^\/api\/session\/([a-f0-9-]{36})(?:\/(step|frame))?$/);
  if (sessionPath && request.method === "DELETE" && !sessionPath[2]) {
    closeSession(sessionPath[1]);
    response.writeHead(204).end();
    return;
  }
  if (sessionPath?.[2] && request.method === "POST") {
    if (request.headers.origin !== origin) {
      sendJson(response, 403, { message: "请通过 Playground 页面发送调试命令。" });
      return;
    }
    let command = sessionPath[2];
    const buttons = searchParams.get("buttons");
    if (buttons !== null) {
      if (command !== "frame" || !/^(?:[0-9]|[12][0-9]|3[01])$/.test(buttons)) {
        sendJson(response, 400, { message: "按键掩码必须是 0 到 31 的整数，仅用于逐帧执行。" });
        return;
      }
      command = `frame ${buttons}`;
    }
    if (searchParams.get("trace") === "1") command = `trace ${command}`;
    await runCommand(sessionPath[1], command, response);
    return;
  }
  sendJson(response, 404, { message: "页面或 API 路径不存在。" });
}

const server = createServer((request, response) => {
  route(request, response).catch((error) => {
    console.error(error);
    if (!response.headersSent) {
      sendJson(response, 500, { message: "Playground 服务运行失败，请检查终端日志。" });
    }
  });
});

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    server.close();
    for (const id of sessions.keys()) closeSession(id);
  });
}

server.listen(port, host, () => console.log(`Qian Web Playground ${origin}/web/playground/`));
