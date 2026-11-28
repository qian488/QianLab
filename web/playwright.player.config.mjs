import { defineConfig } from "@playwright/test";

const port = 5181;
const baseURL = `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "test/player",
  workers: 1,
  use: { baseURL, trace: "retain-on-failure" },
  webServer: {
    command: `python -m http.server ${port} --bind 127.0.0.1 --directory dist`,
    url: `${baseURL}/player/`,
  },
});
