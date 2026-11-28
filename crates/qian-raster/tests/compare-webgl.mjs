import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { mkdtemp, readFile, rm, rmdir } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const require = createRequire(new URL("../../../web/package.json", import.meta.url));
const { chromium } = require("@playwright/test");
const executable = (name) => join(root, "target", "debug", name + (process.platform === "win32" ? ".exe" : ""));
const source = "web/playground/pixel-orbit.qian";
const port = process.env.QIAN_RASTER_WEB_PORT ?? "5392";
const origin = `http://127.0.0.1:${port}`;
const events = execFileSync(executable("qian"), ["run", source, "--json"], {
  cwd: root, encoding: "utf8",
}).trim().split(/\r?\n/).map(JSON.parse);
const scratch = await mkdtemp(join(tmpdir(), "qian-raster-"));
const ppm = join(scratch, "compare.ppm");
const size = 64;

async function readWebGL(page, sceneFrame) {
  return page.evaluate(async ({ events, sceneFrame, size }) => {
    const { createRenderer } = await import("/web/renderer/index.js");
    const canvas = document.createElement("canvas");
    canvas.style.cssText = `position:absolute;width:${size}px;height:${size}px`;
    document.body.append(canvas);
    const renderer = createRenderer(canvas);
    let frame = 0;
    for (const event of events) {
      renderer.applyEvent(event);
      if (event.type === "render.present" && ++frame === sceneFrame) break;
    }
    renderer.render();
    const gl = canvas.getContext("webgl");
    const pixels = new Uint8Array(size * size * 4);
    gl.readPixels(0, 0, size, size, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    canvas.remove();
    return Array.from(pixels);
  }, { events, sceneFrame, size });
}

function compare(cpu, gpu) {
  let exact = 0;
  let interior = 0;
  let mismatches = 0;
  const color = (x, y) => {
    const offset = (y * size + x) * 3;
    return cpu.subarray(offset, offset + 3);
  };
  for (let y = 0; y < size; y += 1) {
    for (let x = 0; x < size; x += 1) {
      const rgb = color(x, y);
      const offset = ((size - 1 - y) * size + x) * 4;
      const differences = Array.from(rgb, (channel, index) => Math.abs(channel - gpu[offset + index]));
      if (differences.every((value) => value === 0)) exact += 1;

      // Antialiasing differences occur along the rendered edges.
      const inside = x > 0 && y > 0 && x < size - 1 && y < size - 1 &&
        [-1, 0, 1].every((dy) => [-1, 0, 1].every((dx) => rgb.equals(color(x + dx, y + dy))));
      if (inside) {
        interior += 1;
        if (differences.some((value) => value > 1)) mismatches += 1;
      }
    }
  }
  return { exact, interior, mismatches };
}

const server = spawn(process.execPath, [join(root, "web", "server.mjs")], {
  env: { ...process.env, QIAN_WEB_PORT: port },
  stdio: ["ignore", "pipe", "inherit"],
  windowsHide: true,
});
let browser;
try {
  await new Promise((resolve, reject) => {
    server.stdout.once("data", resolve);
    server.once("error", reject);
    server.once("exit", (code) => reject(new Error(`Playground server exited with code ${code}`)));
  });
  browser = await chromium.launch({ args: ["--use-angle=swiftshader", "--enable-unsafe-swiftshader"] });
  const page = await browser.newPage({ deviceScaleFactor: 1 });
  await page.goto(`${origin}/web/playground/`);
  for (const frame of [1, 16]) {
    execFileSync(executable("qian-raster"), ["scene", source, String(frame), ppm], { cwd: root });
    const file = await readFile(ppm);
    const header = Buffer.from(`P6\n${size} ${size}\n255\n`);
    assert.deepEqual(file.subarray(0, header.length), header);
    assert.equal(file.length, header.length + size * size * 3);
    const result = compare(file.subarray(header.length), await readWebGL(page, frame));
    console.log(`Frame ${frame} matched ${result.exact}/${size * size} RGB pixels exactly and ${result.interior - result.mismatches}/${result.interior} interior pixels within 1 RGB level.`);
    assert.equal(result.mismatches, 0);
  }
} finally {
  await browser?.close();
  server.kill();
  await rm(ppm, { force: true });
  await rmdir(scratch);
}
