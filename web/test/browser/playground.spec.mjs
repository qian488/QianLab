import { execFileSync } from "node:child_process";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { expect, test } from "@playwright/test";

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
