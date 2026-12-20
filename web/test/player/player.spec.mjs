import { execFileSync } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { expect, test } from "@playwright/test";

import { frameHash, pixel } from "../canvas.mjs";

const repository = fileURLToPath(new URL("../../../", import.meta.url));
const bundledBytecode = join(repository, "web", "dist", "player", "lantern.qbc");
const filePayload = (name, contents) => ({
  name, mimeType: "application/octet-stream", buffer: Buffer.from(contents),
});

async function openPlayer(page) {
  await page.goto("/player/");
  await expect(page.locator("#gameStatus")).toHaveText("已暂停");
  await expect(page.locator("#gameFrame")).toHaveText("1");
}

test("completes Lantern on the static player with matching CLI replay frames", async ({ page }) => {
  await openPlayer(page);
  const canvas = page.locator("#gameCanvas");
  const frame = page.locator("#gameFrame");
  const next = page.locator("#frameButton");
  const masks = [0];
  const hashes = [await frameHash(canvas)];
  const route = [
    ["Space", 16, 1], ["KeyD", 8, 7], ["KeyS", 2, 7], ["KeyD", 8, 12],
    ["ArrowDown", 2, 6], ["ArrowRight", 8, 6],
  ];
  await canvas.focus();
  for (const [key, mask, moves] of route) {
    await page.keyboard.down(key);
    for (let move = 0; move < moves; move += 1) {
      await next.click();
      masks.push(mask);
      await expect(frame).toHaveText(String(masks.length));
      hashes.push(await frameHash(canvas));
    }
    await page.keyboard.up(key);
  }
  await expect(page.locator("#gameOutput")).toContainText("Gate reached.");

  const executable = join(repository, "target", "debug", process.platform === "win32" ? "qian.exe" : "qian");
  const replay = execFileSync(executable, ["replay", bundledBytecode, masks.join(",")], {
    cwd: repository,
    encoding: "utf8",
  }).trim().split(/\r?\n/);
  expect(replay).toEqual(hashes.map((hash, index) =>
    `console: frame=${index + 1} buttons=${masks[index]} hash=${hash}`));

  await page.locator("#resetButton").click();
  await expect(frame).toHaveText("1");
  expect(await frameHash(canvas)).toBe(hashes[0]);
  await page.locator("#runButton").click();
  await expect(page.locator("#gameStatus")).toHaveText("运行中");
  await page.locator("#pauseButton").click();
  await expect(page.locator("#gameStatus")).toHaveText("已暂停");
});

test("compiles imported source and shares a versioned cartridge using only the static host", async ({ page }) => {
  await openPlayer(page);
  const file = page.locator("#fileInput");
  const canvas = page.locator("#gameCanvas");
  await file.setInputFiles(filePayload("broken.qian", "let missing = ;"));
  await expect(page.locator("#gameError")).toContainText("第 1 行");

  const source = "screen(3);\npresent();\nif buttons() == 16 { pixel(0, 0, 14); }\npresent();";
  await file.setInputFiles(filePayload("my-game.qian", source));
  await expect(page.locator("#gameTitle")).toHaveText("my-game");
  await expect(page.locator("#gameStatus")).toHaveText("已暂停");
  await expect(page.locator("#gameError")).toBeHidden();
  expect(await pixel(canvas, 0, 0)).toEqual([0, 170, 170, 255]);

  const downloadPending = page.waitForEvent("download");
  await page.locator("#downloadButton").click();
  const download = await downloadPending;
  expect(download.suggestedFilename()).toBe("my-game.qcart");
  const exported = await readFile(await download.path());
  expect(JSON.parse(exported)).toEqual({ format: "qian-cart", version: 1, title: "my-game", source });
  await file.setInputFiles(filePayload("future.qcart", JSON.stringify({ ...JSON.parse(exported), version: 2 })));
  await expect(page.locator("#gameError")).toContainText("版本 1");
  await file.setInputFiles(filePayload("my-game.qcart", exported));
  await expect(page.locator("#gameError")).toBeHidden();
  await expect(page.locator("#gameStatus")).toHaveText("已暂停");
  await canvas.focus();
  await page.keyboard.press("Space");
  await page.locator("#frameButton").click();
  await expect(page.locator("#gameFrame")).toHaveText("2");
  expect(await pixel(canvas, 0, 0)).toEqual([255, 255, 85, 255]);

  await file.setInputFiles(filePayload("lantern-copy.qbc", await readFile(bundledBytecode)));
  await expect(page.locator("#gameTitle")).toHaveText("lantern-copy");
  await expect(page.locator("#gameStatus")).toHaveText("已暂停");
  const originalHash = await frameHash(canvas);
  await file.setInputFiles(filePayload("lantern.qcart", await readFile(join(repository, "web", "dist", "player", "lantern.qcart"))));
  await expect(page.locator("#gameStatus")).toHaveText("已暂停");
  expect(await frameHash(canvas)).toBe(originalHash);
});

test("reloads the player and runs local cartridges offline after the first visit", async ({ page, context }) => {
  await openPlayer(page);
  await expect(page.locator("#offlineStatus")).toBeVisible();
  const canvas = page.locator("#gameCanvas");
  const titleFrame = await frameHash(canvas);

  await context.setOffline(true);
  try {
    const reloaded = await page.reload();
    expect(reloaded.fromServiceWorker()).toBe(true);
    await expect(page.locator("#offlineStatus")).toBeVisible();
    await expect(page.locator("#gameStatus")).toHaveText("已暂停");
    expect(await frameHash(canvas)).toBe(titleFrame);
    await canvas.focus();
    await page.keyboard.press("Space");
    await page.locator("#frameButton").click();
    await expect(page.locator("#gameFrame")).toHaveText("2");
    expect(await pixel(canvas, 3, 3)).toEqual([255, 255, 255, 255]);

    const cartridge = {
      format: "qian-cart", version: 1, title: "Offline cartridge", source: "screen(2); present();",
    };
    await page.locator("#fileInput").setInputFiles(filePayload("offline.qcart", JSON.stringify(cartridge)));
    await expect(page.locator("#gameTitle")).toHaveText("Offline cartridge");
    await expect(page.locator("#gameStatus")).toHaveText("已暂停");
    expect(await pixel(canvas, 0, 0)).toEqual([0, 170, 0, 255]);
    const unsupportedPathWasServed = await page.evaluate(() =>
      fetch("./missing.txt").then(() => true, () => false));
    expect(unsupportedPathWasServed).toBe(false);
  } finally {
    await context.setOffline(false);
  }
});

test.describe("touch controls", () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 740 } });
  test("moves Lantern with the on-screen controls on a narrow display", async ({ page }) => {
    await openPlayer(page);
    const canvas = page.locator("#gameCanvas");
    await page.locator("button[data-button='16']").tap();
    await page.locator("#frameButton").tap();
    await expect(page.locator("#gameFrame")).toHaveText("2");
    const playerColor = await pixel(canvas, 3, 3);
    const pathColor = await pixel(canvas, 4, 3);
    expect(playerColor).not.toEqual(pathColor);
    await page.locator("button[data-button='8']").tap();
    await page.locator("#frameButton").tap();
    await expect(page.locator("#gameFrame")).toHaveText("3");
    expect(await pixel(canvas, 4, 3)).toEqual(playerColor);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390);
  });
});

test("browses the M4 catalog, switches to Comet Dash and solves the puzzle template offline", async ({ page, context }) => {
  await openPlayer(page);
  await expect(page.locator("#offlineStatus")).toBeVisible();
  await expect(page.locator(".catalog-card")).toHaveCount(6);

  await page.locator('.catalog-card[data-cartridge-id="crypt"]').click();
  await expect(page.locator("#gameTitle")).toHaveText("幽牢 · Crypt Run");
  await expect(page.locator("#gameFrame")).toHaveText("1");

  await page.locator('.catalog-card[data-cartridge-id="comet"]').click();
  await expect(page.locator("#gameTitle")).toHaveText("彗阵 · Comet Dash");
  await expect(page.locator("#gameStatus")).toHaveText("已暂停");
  await expect(page.locator("#gameFrame")).toHaveText("1");

  await page.locator('#catalogFilters button[data-filter="template"]').click();
  await expect(page.locator(".catalog-card")).toHaveCount(2);

  await context.setOffline(true);
  try {
    await page.locator('.catalog-card[data-cartridge-id="puzzle-starter"]').click();
    await expect(page.locator("#gameTitle")).toHaveText("网格解谜模板 · Puzzle Starter");
    await expect(page.locator("#gameStatus")).toHaveText("已暂停");
    const canvas = page.locator("#gameCanvas");
    const beforeSolve = await pixel(canvas, 0, 0);
    await canvas.focus();
    await page.keyboard.press("Space");
    await page.locator("#frameButton").click();
    await expect(page.locator("#gameFrame")).toHaveText("2");
    const afterSolve = await pixel(canvas, 0, 0);
    expect(afterSolve).not.toEqual(beforeSolve);
  } finally {
    await context.setOffline(false);
  }
});
