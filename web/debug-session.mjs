import { spawn } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

const outputLimit = 8 * 1024 * 1024;
const commandTimeout = 5000;

export class DebugSession {
  #child;
  #directory;
  #sourcePath;
  #pending;
  #stderr = "";
  #buffer = "";
  #closed = false;

  static async start(executable, cwd, source) {
    const directory = await mkdtemp(join(tmpdir(), "qian-playground-"));
    try {
      const sourcePath = join(directory, "scene.qian");
      await writeFile(sourcePath, source, "utf8");
      return new DebugSession(executable, cwd, directory, sourcePath);
    } catch (error) {
      await rm(directory, { recursive: true, force: true });
      throw error;
    }
  }

  constructor(executable, cwd, directory, sourcePath) {
    this.#directory = directory;
    this.#sourcePath = sourcePath;
    this.#child = spawn(executable, ["debug", sourcePath, "--json"], {
      cwd,
      shell: false,
      windowsHide: true,
      stdio: ["pipe", "pipe", "pipe"],
    });
    this.#child.stdout.setEncoding("utf8");
    this.#child.stdout.on("data", (chunk) => this.#receive(chunk));
    this.#child.stderr.setEncoding("utf8");
    this.#child.stderr.on("data", (chunk) => {
      this.#stderr = (this.#stderr + chunk).slice(-64 * 1024);
    });
    this.#child.stdin.on("error", (error) => this.#stop(error.message));
    this.#child.on("error", (error) => this.#stop(error.code === "ENOENT"
      ? "请先在仓库根目录运行 cargo build -p qian-cli。"
      : error.message));
    this.#child.on("close", () => {
      const diagnostic = this.#stderr.trim().replaceAll(this.#sourcePath, "scene.qian");
      this.#stop(diagnostic || "Qian 调试进程已退出。");
      rm(this.#directory, { recursive: true, force: true }).catch(console.error);
    });
  }

  get busy() {
    return Boolean(this.#pending);
  }

  exchange(command) {
    if (this.#closed || this.#pending) {
      return Promise.reject(new Error("Qian 调试会话不可用。"));
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => this.#stop("这一帧的执行时间超过 5 秒。"), commandTimeout);
      this.#pending = { resolve, reject, timer, size: 0, lines: [] };
      if (command) this.#child.stdin.write(`${command}\n`);
    });
  }

  close() {
    this.#stop("Qian 调试会话已关闭。");
  }

  #receive(chunk) {
    const pending = this.#pending;
    if (!pending) return;
    pending.size += Buffer.byteLength(chunk);
    if (pending.size > outputLimit) {
      this.#stop("这一帧的输出超过 8 MiB。");
      return;
    }
    this.#buffer += chunk;
    let newline = this.#buffer.indexOf("\n");
    while (newline >= 0) {
      const line = this.#buffer.slice(0, newline).trim();
      this.#buffer = this.#buffer.slice(newline + 1);
      if (line) {
        let event;
        try {
          event = JSON.parse(line);
        } catch {
          this.#stop("Qian CLI 返回了无效的调试事件。");
          return;
        }
        pending.lines.push(line);
        if (event?.type === "vm.state") {
          clearTimeout(pending.timer);
          this.#pending = undefined;
          pending.resolve({ data: `${pending.lines.join("\n")}\n`, state: event });
          return;
        }
      }
      newline = this.#buffer.indexOf("\n");
    }
  }

  #stop(message) {
    if (this.#closed) return;
    this.#closed = true;
    if (this.#pending) {
      clearTimeout(this.#pending.timer);
      this.#pending.reject(new Error(message));
      this.#pending = undefined;
    }
    this.#child.kill();
  }
}
