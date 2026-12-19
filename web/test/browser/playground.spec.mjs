import { execFileSync } from "node:child_process";
import { mkdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { expect, test } from "@playwright/test";
import { frameHash, pixel } from "../canvas.mjs";

const repository = fileURLToPath(new URL("../../../", import.meta.url));

async function openPlayground(page) {
  await page.goto("/web/playground/");
  await expect(page.locator("#runStatus")).toHaveText("已暂停");
  await expect(page.locator("#webglError")).toBeHidden();
  await expect(page.locator("#drawValue")).toHaveText("1");
}

test("resets and steps through actual VM instructions", async ({ page }) => {
  await openPlayground(page);
  await page.getByRole("button", { name: "重置" }).click();
  await expect(page.locator("#drawValue")).toHaveText("0");
  await expect(page.locator("#instructionValue")).toHaveText("—");

  const step = page.getByRole("button", { name: "单步" });
  await step.click();
  await expect(page.locator("#instructionValue")).toHaveText("1");
  await expect(page.locator("#stackValue")).toHaveText("1");
  await expect(page.locator("#locationValue")).toHaveText(/:1$/);
  await step.click();
  await expect(page.locator("#instructionValue")).toHaveText("2");
  await expect(page.locator("#stackValue")).toHaveText("2");
});

test("runs edited functions and shows the result, then reports a compiler error", async ({ page }) => {
  await openPlayground(page);
  const source = page.getByRole("textbox", { name: "Qian 场景脚本" });
  await source.fill(`fn twice(n) { return n + n; }\nprint(twice(21));`);
  await page.getByRole("button", { name: "运行" }).click();
  await expect(page.locator("#runStatus")).toHaveText("执行完成");
  await expect(page.locator("#outputLog")).toHaveText("42");
  await expect(page.locator("#instructionValue")).toHaveText(/^[1-9]\d*$/);

  await source.fill("print(unknown_variable);");
  await page.getByRole("button", { name: "运行" }).click();
  await expect(page.locator("#runStatus")).toHaveText("执行出错");
  await expect(page.locator("#errorBanner")).toContainText(/scene\.qian:1:7:.*unknown_variable/);
});

test("shows live VM stack content and estimated heap bytes", async ({ page }) => {
  await openPlayground(page);
  await page.getByRole("textbox", { name: "Qian 场景脚本" }).fill('let message = "hello";');
  await page.getByRole("button", { name: "单步" }).click();
  await expect(page.locator("#heapValue")).toHaveText("5 B");
  await page.getByText("操作数栈和局部变量").click();
  await expect(page.locator("#stackContents")).toContainText('["hello"]');
});

test("draws multiple cubes and runs, pauses, and resumes the pixel animation", async ({ page }) => {
  await openPlayground(page);
  await page.getByRole("combobox", { name: "选择示例" }).selectOption("pixel-orbit.qian");
  await expect(page.locator("#sceneLabel")).toHaveText("像素轨道");
  await expect(page.locator("#runStatus")).toHaveText("已暂停");
  await expect(page.locator("#drawValue")).toHaveText("3");
  const canvas = page.locator("#glCanvas");
  await expect(canvas).toHaveScreenshot("pixel-orbit-first-frame.png", { maxDiffPixelRatio: 0.002 });

  const run = page.getByRole("button", { name: "运行" });
  await run.click();
  await expect(page.locator("#frameValue")).toHaveText(/^(?:[2-9]|1\d)$/);
  await page.getByRole("button", { name: "暂停" }).click();
  await expect(page.locator("#runStatus")).toHaveText("已暂停");
  const pausedFrame = await page.locator("#frameValue").textContent();
  await page.clock.install();
  await page.clock.fastForward(1000);
  await expect(page.locator("#frameValue")).toHaveText(pausedFrame);

  await run.click();
  await expect(page.locator("#runStatus")).toHaveText("执行完成");
  await expect(page.locator("#frameValue")).toHaveText("16");
  await expect(page.locator("#outputLog")).toHaveText("orbit complete");
  await expect(canvas).toHaveScreenshot("pixel-orbit-final-frame.png", { maxDiffPixelRatio: 0.002 });

  const history = page.locator("#traceFrameSelect");
  await history.selectOption("1");
  await expect(history).toHaveValue("1");
  await expect(canvas).toHaveScreenshot("pixel-orbit-first-frame.png", { maxDiffPixelRatio: 0.002 });
  const returnLive = page.getByRole("button", { name: "返回实时画面" });
  await returnLive.click();
  await expect(returnLive).toBeDisabled();
  await expect(page.locator("#frameValue")).toHaveText("16");
  await expect(canvas).toHaveScreenshot("pixel-orbit-final-frame.png", { maxDiffPixelRatio: 0.002 });
});

test("replays NDJSON emitted by qian run --json", async ({ page }) => {
  await openPlayground(page);
  const executable = join(repository, "target", "debug", process.platform === "win32" ? "qian.exe" : "qian");
  const output = execFileSync(executable, ["run", "web/playground/scene.qian", "--json"], { cwd: repository });

  await page.locator("#fileInput").setInputFiles({
    name: "scene.ndjson",
    mimeType: "application/x-ndjson",
    buffer: output,
  });
  await expect(page.locator("#sceneLabel")).toHaveText("scene.ndjson");
  await expect(page.locator("#drawValue")).toHaveText("0");
  await page.getByRole("button", { name: "运行" }).click();
  await expect(page.locator("#runStatus")).toHaveText("执行完成", { timeout: 10000 });
  await expect(page.locator("#drawValue")).toHaveText("1");
  await expect(page.locator("#eventLog")).toContainText("render.color");
  await expect(page.locator("#frameValue")).toHaveText("9");
  await expect(page.locator("#outputLog")).toHaveText("rotation complete");
});

test("keeps VM execution available when WebGL is unavailable", async ({ page }) => {
  await page.addInitScript(() => {
    const getContext = HTMLCanvasElement.prototype.getContext;
    HTMLCanvasElement.prototype.getContext = function (context, ...args) {
      return context === "webgl" ? null : getContext.call(this, context, ...args);
    };
  });
  await page.goto("/web/playground/");
  await expect(page.locator("#webglError")).toContainText("WebGL 不可用");
  await expect(page.locator("#runStatus")).toHaveText("已暂停");
  await page.locator("#fileInput").setInputFiles({
    name: "hello.qian",
    mimeType: "text/plain",
    buffer: Buffer.from('let message = "Hello from the VM";\nprint(message);'),
  });
  await expect(page.locator("#sceneLabel")).toHaveText("hello.qian");
  await page.getByRole("button", { name: "运行" }).click();
  await expect(page.locator("#runStatus")).toHaveText("执行完成");
  await expect(page.locator("#outputLog")).toHaveText("Hello from the VM");
  await expect(page.locator("#drawValue")).toHaveText("0");
});

test("plays Lantern, matches CLI replay frames, and shares edited source", async ({ page }, testInfo) => {
  await page.goto("/");
  await expect(page).toHaveURL(/\?example=lantern$/);
  await expect(page.locator("#sceneLabel")).toHaveText("灯径 · Lantern");
  await expect(page.locator("#runStatus")).toHaveText("已暂停");
  await expect(page.locator("#frameValue")).toHaveText("1");
  const canvas = page.locator("#consoleCanvas");
  await expect(canvas).toBeVisible();
  await expect(canvas).toHaveAttribute("width", "32");
  await expect(canvas).toHaveAttribute("height", "20");
  await expect(page.locator("#glCanvas")).toBeHidden();
  const masks = [0, 16, 8];
  const hashes = [await frameHash(canvas)];

  const nextFrame = page.getByRole("button", { name: "下一帧" });
  await canvas.focus();
  await page.keyboard.press("Space");
  await nextFrame.click();
  await expect(page.locator("#frameValue")).toHaveText("2");
  hashes.push(await frameHash(canvas));
  const playerColor = await pixel(canvas, 3, 3);
  const pathColor = await pixel(canvas, 4, 3);
  expect(playerColor).not.toEqual(pathColor);

  await page.getByRole("button", { name: "向右" }).click();
  await nextFrame.click();
  await expect(page.locator("#frameValue")).toHaveText("3");
  hashes.push(await frameHash(canvas));
  expect(await pixel(canvas, 3, 3)).toEqual(pathColor);
  expect(await pixel(canvas, 4, 3)).toEqual(playerColor);

  const route = [
    ["ArrowRight", 8, 6], ["ArrowDown", 2, 7], ["ArrowRight", 8, 12],
    ["ArrowDown", 2, 6], ["ArrowRight", 8, 6],
  ];
  for (const [key, mask, moves] of route) {
    await page.keyboard.down(key);
    for (let move = 0; move < moves; move += 1) {
      await nextFrame.click();
      masks.push(mask);
      await expect(page.locator("#frameValue")).toHaveText(String(masks.length));
      hashes.push(await frameHash(canvas));
    }
    await page.keyboard.up(key);
  }
  await expect(page.locator("#outputLog")).toContainText("Gate reached.");

  const executable = join(repository, "target", "debug", process.platform === "win32" ? "qian.exe" : "qian");
  await mkdir(testInfo.outputDir, { recursive: true });
  const bytecode = testInfo.outputPath("lantern.qbc");
  execFileSync(executable, ["compile", "examples/lantern.qian", "-o", bytecode], { cwd: repository });
  const replay = execFileSync(executable, ["replay", bytecode, masks.join(",")], {
    cwd: repository,
    encoding: "utf8",
  }).trim().split(/\r?\n/);
  expect(replay).toEqual(hashes.map((hash, index) =>
    `console: frame=${index + 1} buttons=${masks[index]} hash=${hash}`));

  const source = page.locator("#sourceInput");
  const edited = `${await source.inputValue()}\n// browser cartridge\n`;
  await source.fill(edited);
  const download = page.waitForEvent("download");
  await page.getByRole("button", { name: "下载 .qian" }).click();
  const file = await download;
  expect(file.suggestedFilename()).toBe("lantern.qian");
  const bytes = await readFile(await file.path());
  expect(bytes.toString()).toBe(edited);

  await page.locator("#fileInput").setInputFiles({ name: "shared-game.qian", mimeType: "text/plain", buffer: bytes });
  await expect(page.locator("#sceneLabel")).toHaveText("shared-game.qian");
  await expect(source).toHaveValue(edited);
  const run = page.getByRole("button", { name: "运行", exact: true });
  await run.click();
  await expect(canvas).toBeVisible();
  await expect(canvas).toBeFocused();
  await expect(page.locator("#frameValue")).toHaveText(/^[1-9]\d*$/);
  await page.getByRole("button", { name: "暂停", exact: true }).click();
  await expect(page.locator("#runStatus")).toHaveText("已暂停");
});

test("inspects Lantern's right movement and revisits a committed frame", async ({ page }) => {
  await page.goto("/");
  const canvas = page.locator("#consoleCanvas");
  const frame = page.locator("#frameValue");
  const nextFrame = page.getByRole("button", { name: "下一帧" });
  const trace = page.locator("#tracePanel");
  const history = trace.locator("#traceFrameSelect");
  await expect(frame).toHaveText("1");

  await canvas.focus();
  await page.keyboard.press("Space");
  await nextFrame.click();
  await expect(frame).toHaveText("2");
  const previousImage = await frameHash(canvas);
  const playerColor = [255, 255, 255, 255];
  const pathColor = [0, 0, 170, 255];
  expect(await pixel(canvas, 3, 3)).toEqual(playerColor);
  expect(await pixel(canvas, 4, 3)).toEqual(pathColor);

  await page.getByRole("button", { name: "向右" }).click();
  await nextFrame.click();
  await expect(frame).toHaveText("3");
  await expect(trace).toBeVisible();
  await expect(history).toHaveValue("3");
  const input = trace.locator("#traceInput");
  const rows = trace.locator("#traceRows");
  await expect(input).toHaveText("按键 8 · →");
  await expect(trace.locator('#traceSource [aria-current="true"]')).toContainText("buttons()");
  await expect(rows.locator('.trace-change[data-name="x"]').filter({ hasText: "x 3 → 4" })).toBeVisible();

  const collision = page.locator(".trace-call").filter({ hasText: "walkable(4, 3) → true" });
  const collisionRow = rows.locator(".trace-row").filter({ has: collision });
  await expect(collisionRow.locator(collision)).toBeVisible();
  const instructions = collisionRow.locator("details");
  const openInstructions = instructions.getByText(/查看 \d+ 条指令/);
  await expect(instructions).not.toHaveAttribute("open");
  await openInstructions.click();
  await expect(instructions).toHaveAttribute("open", "");
  await expect(instructions.getByText(/Call\("walkable", 2\)/)).toBeVisible();

  const drawing = page.locator('.trace-pixel-link[data-x="4"][data-y="3"]');
  const drawingRow = rows.locator(".trace-row").filter({ has: drawing });
  await expect(drawingRow.locator(drawing)).toHaveText("像素 (4, 3) · 色号 15");
  await drawingRow.locator(drawing).click();
  await expect(trace.locator("#tracePixelStatus")).toHaveText("像素 (4, 3) · 色号 15");
  await expect(page.locator("#tracePixelMark")).toBeVisible();
  await drawingRow.locator(".trace-source-link").click();
  await expect(trace.locator('#traceSource [aria-current="true"][data-line="78"]'))
    .toContainText("pixel(player[0], player[1], 15);");
  const latestImage = await frameHash(canvas);
  expect(await pixel(canvas, 3, 3)).toEqual(pathColor);
  expect(await pixel(canvas, 4, 3)).toEqual(playerColor);

  await history.selectOption("2");
  await expect(history).toHaveValue("2");
  await expect(input).toContainText("按键 16");
  expect(await frameHash(canvas)).toBe(previousImage);
  await trace.getByRole("button", { name: "返回实时画面" }).click();
  await expect(history).toHaveValue("3");
  await expect(input).toHaveText("按键 8 · →");
  expect(await frameHash(canvas)).toBe(latestImage);
  await expect(frame).toHaveText("3");

  const { width, height } = await canvas.boundingBox();
  const scale = Math.min(width / 32, height / 20);
  await canvas.click({ position: { x: (width - 32 * scale) / 2 + 4.5 * scale, y: (height - 20 * scale) / 2 + 3.5 * scale } });
  await expect(trace.locator('#traceSource [aria-current="true"][data-line="78"]')).toBeVisible();

  await trace.locator("#traceView").selectOption("execution");
  await expect(rows.locator(".trace-instruction")).toHaveCount(60);
  await trace.getByRole("button", { name: "显示更多指令" }).click();
  await expect(rows.locator(".trace-instruction")).toHaveCount(120);
});

test("accepts input for a custom game with a blank initial frame", async ({ page }) => {
  await openPlayground(page);
  await page.locator("#fileInput").setInputFiles({
    name: "blank-start.qian",
    mimeType: "text/plain",
    buffer: Buffer.from("present();\nif buttons() == 16 { pixel(5, 8, 14); }\npresent();"),
  });
  await expect(page.locator("#sceneLabel")).toHaveText("blank-start.qian");
  await page.getByRole("button", { name: "单步" }).click();
  await expect(page.locator("#runStatus")).toHaveText("已暂停");
  await expect(page.locator("#frameValue")).toHaveText("1");
  const canvas = page.locator("#consoleCanvas");
  await expect(canvas).toBeVisible();
  expect(await pixel(canvas, 5, 8)).toEqual([0, 0, 0, 255]);
  await canvas.focus();
  await page.keyboard.press("Space");
  await page.getByRole("button", { name: "下一帧" }).click();
  await expect(page.locator("#frameValue")).toHaveText("2");
  expect(await pixel(canvas, 5, 8)).toEqual([255, 255, 85, 255]);
});

test("commits a console recording to the display only at present", async ({ page }) => {
  await openPlayground(page);
  const recording = [
    { type: "render.screen", args: [1] },
    { type: "render.pixel", args: [5, 8, 14] },
    { type: "render.present", args: [] },
    { type: "render.pixel", args: [5, 8, 13] },
    { type: "render.present", args: [] },
  ];
  await page.locator("#fileInput").setInputFiles({
    name: "console.json", mimeType: "application/json", buffer: Buffer.from(JSON.stringify(recording)),
  });
  const canvas = page.locator("#consoleCanvas");
  const step = page.getByRole("button", { name: "单步" });
  await expect(canvas).toBeVisible();
  await step.click();
  await step.click();
  expect(await pixel(canvas, 5, 8)).toEqual([0, 0, 0, 255]);
  await step.click();
  expect(await pixel(canvas, 5, 8)).toEqual([255, 255, 85, 255]);
  expect(await pixel(canvas, 0, 0)).toEqual([0, 0, 170, 255]);
  await step.click();
  expect(await pixel(canvas, 5, 8)).toEqual([255, 255, 85, 255]);
  await step.click();
  expect(await pixel(canvas, 5, 8)).toEqual([255, 85, 255, 255]);
  await expect(page.locator("#frameValue")).toHaveText("2");
});

test("loads a Modern Qian starter template, runs it, and exports a valid .qcart manifest", async ({ page }) => {
  await openPlayground(page);
  await page.locator("#exampleSelect").selectOption("puzzle-starter.qian");
  await expect(page.locator("#sceneLabel")).toHaveText("模板 · 网格解谜");
  await expect(page.locator("#sourceInput")).toHaveValue(/tiles\[idx\] = 1 - tiles\[idx\];/);
  await expect(page.locator("#frameValue")).toHaveText("1");
  await expect(page.locator("#runStatus")).toHaveText("已暂停");

  const nextFrame = page.getByRole("button", { name: "下一帧" });
  const canvas = page.locator("#consoleCanvas");
  await expect(canvas).toBeVisible();
  const initialBg = await pixel(canvas, 0, 0);

  await canvas.focus();
  await page.keyboard.press("Space");
  await nextFrame.click();
  await expect(page.locator("#frameValue")).toHaveText("2");
  expect(await pixel(canvas, 0, 0)).toEqual([0, 170, 0, 255]);
  expect(await pixel(canvas, 0, 0)).not.toEqual(initialBg);

  const downloadPending = page.waitForEvent("download");
  await page.locator("#exportCartButton").click();
  const download = await downloadPending;
  expect(download.suggestedFilename()).toBe("puzzle-starter.qcart");
  const manifest = JSON.parse((await readFile(await download.path())).toString("utf8"));
  expect(manifest.format).toBe("qian-cart");
  expect(manifest.version).toBe(1);
  expect(manifest.title).toBe("模板 · 网格解谜");
  expect(manifest.source).toContain("for v in tiles");
});
