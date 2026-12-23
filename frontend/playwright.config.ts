import { defineConfig } from '@playwright/test';

// UI end-to-end tests (spec 02-architecture §4: frontend/tests). They run the
// real API + embedded UI from `examples/e2e_server.rs` (temp Home, scripted
// mock model). Locally they drive the installed Microsoft Edge, so no browser
// download is needed. CI picks others with ORCHID_E2E_BROWSERS
// (e.g. "chromium" or "webkit" on Linux). Run with `npm run test:e2e`.
const PORT = Number(process.env.ORCHID_E2E_PORT || 5199); // Its own port for a second run at the same time.
const BROWSERS = (process.env.ORCHID_E2E_BROWSERS || 'msedge').split(',').map((b) => b.trim()).filter(Boolean);

export default defineConfig({
  testDir: './tests/e2e',
  timeout: 60_000,
  fullyParallel: false,
  workers: 1,
  reporter: 'list',
  use: {
    baseURL: `http://127.0.0.1:${PORT}`,
    headless: true,
    trace: 'retain-on-failure',
  },
  projects: BROWSERS.map((b) => ({
    name: b,
    use: b === 'msedge' || b === 'chrome' ? { channel: b } : { browserName: b as 'chromium' | 'firefox' | 'webkit' },
  })),
  webServer: {
    // The MCP server the tests talk to is an example of its own.
    command: `cargo build --quiet --example mcp_stub && cargo run --quiet --example e2e_server -- ${PORT}`,
    cwd: '..',
    url: `http://127.0.0.1:${PORT}/api/engine`,
    timeout: 300_000,
    reuseExistingServer: false,
    stdout: 'ignore',
    stderr: 'pipe',
  },
});
