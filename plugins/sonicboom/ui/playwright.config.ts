import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';
import { defineConfig, devices } from '@playwright/test';

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');

/**
 * Standalone suite for the SonicBoom no-build plugin UI, run against the
 * artifacts produced by TikTools' install-time compiler. The UI talks to a
 * fake `window.tiktools` broker installed per test — never to the real
 * host — so the package stays independently testable.
 *
 * Run from the plugin repository: `bun run e2e:sonicboom`
 */
export default defineConfig({
  testDir: './tests',

  fullyParallel: false,
  workers: 1,

  use: {
    baseURL: 'http://127.0.0.1:4173',
    viewport: { width: 1280, height: 900 },
    deviceScaleFactor: 1,
    colorScheme: 'dark',
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },

  projects: [
    {
      name: 'chromium',
      use: {
        ...devices['Desktop Chrome'],
        viewport: { width: 1280, height: 900 },
      },
    },
  ],

  webServer: {
    command: 'bun plugins/sonicboom/ui/tests/static-server.ts',
    url: 'http://127.0.0.1:4173',
    cwd: repoRoot,
    reuseExistingServer: true,
    timeout: 120_000,
  },

  expect: {
    toHaveScreenshot: {
      animations: 'disabled',
      caret: 'hide',
    },
  },
});
