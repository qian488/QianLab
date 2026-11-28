import { defineConfig } from "@playwright/test";

const port = 5174;
const baseURL = `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "test/browser",
  workers: 1,
  use: {
    baseURL,
    viewport: { width: 1120, height: 920 },
    deviceScaleFactor: 1,
    trace: "retain-on-failure",
  },
  projects: [{
    name: "chromium",
    use: {
      browserName: "chromium",
      launchOptions: { args: ["--use-angle=swiftshader", "--enable-unsafe-swiftshader"] },
    },
  }],
  webServer: {
    command: "node server.mjs",
    url: `${baseURL}/web/playground/`,
    env: { QIAN_WEB_PORT: String(port) },
    gracefulShutdown: { signal: "SIGTERM", timeout: 2000 },
  },
  snapshotPathTemplate: "{testDir}/snapshots/{arg}{ext}",
});
