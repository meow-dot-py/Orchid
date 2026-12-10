import { defineConfig } from '@playwright/test';

// README screenshots (`npm run screens`): the real UI against the mock server
// in demo mode (ORCHID_E2E_DEMO=1), rendered at 2x for crisp images. Output
// goes to assets/screenshots/. Separate from the UI tests on purpose.
const PORT = 5198;

export default defineConfig({
  testDir: './tests/screens',
  timeout: 120_000,
  workers: 1,
  reporter: 'list',
  use: {
    baseURL: `http://127.0.0.1:${PORT}`,
    channel: process.env.ORCHID_E2E_BROWSERS === 'chromium' ? undefined : 'msedge',
    headless: true,
    viewport: { width: 1440, height: 900 },
    deviceScaleFactor: 2,
    colorScheme: 'dark',
  },
  webServer: {
    command: `cargo run --quiet --example e2e_server -- ${PORT}`,
    cwd: '..',
    env: { ORCHID_E2E_DEMO: '1' },
    url: `http://127.0.0.1:${PORT}/api/engine`,
    timeout: 300_000,
    reuseExistingServer: false,
    stdout: 'ignore',
    stderr: 'pipe',
  },
});
