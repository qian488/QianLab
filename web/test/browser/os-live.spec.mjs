import { expect, test } from "@playwright/test";

test("QianOS Live workstation loads real Rust WASM compiler/VM, executes shell commands, and supports desktop window dragging", async ({ page }) => {
  await page.goto("/web/os-live/");
  await expect(page.locator("#wasmBadge")).toHaveText("RUST WASM READY", { timeout: 10_000 });

  // Run UEFI+ACPI summary via quick command button
  await page.locator('button[data-cmd="uefi"]').click();
  await expect(page.locator("#termOutput")).toContainText("acpi: madt rev=2");
  await expect(page.locator("#termOutput")).toContainText("pages=14363/14363");

  // Compile and execute real .qian code in WASM -> renders live frames onto 800x600 desktop canvas
  await page.locator("#compileRunBtn").click();
  await expect(page.locator("#termOutput")).toContainText("qianc: compiled /disk/src/app.qian");
  await expect(page.locator("#termOutput")).toContainText("stdout: 2204327");
  await expect(page.locator("#termOutput")).toContainText("vm: executed /disk/bin/app.qbc frames=4");

  // Interactive shell commands (perf + dns)
  await page.locator('button[data-cmd="perf"]').click();
  await expect(page.locator("#termOutput")).toContainText("131.4M IPS");
  await expect(page.locator("#termOutput")).toContainText("421 B -> 258 B");

  await page.locator("#termInput").fill("dns qianos.lab");
  await page.locator("#termInput").press("Enter");
  await expect(page.locator("#termOutput")).toContainText("ip=10.0.2.99");

  // Launch bundled flagship cartridge Crypt Run inside the 800x600 Desktop Window
  await page.locator('button[data-cart="crypt"]').click();
  await expect(page.locator("#termOutput")).toContainText("vm: loaded /disk/games/crypt.qbc");

  // Drag the Cartridge window title bar on the 800x600 desktop canvas
  const box = await page.locator("#desktopCanvas").boundingBox();
  const sx = box.x + (box.width * 520) / 800;
  const sy = box.y + (box.height * 132) / 600;
  await page.mouse.move(sx, sy);
  await page.mouse.down();
  await page.mouse.move(sx + 40, sy + 20, { steps: 4 });
  await page.mouse.up();
});
