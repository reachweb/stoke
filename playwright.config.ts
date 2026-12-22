import { defineConfig, devices } from '@playwright/test';
import { ADMIN, AUTH_STATE, E2E_BASE_URL, E2E_PORT, E2E_SITE_DIR } from './e2e/fixture';

const isCI = Boolean(process.env.CI);

/**
 * End-to-end suite for the Control Panel, run against a real `stoke serve`
 * on a freshly scaffolded site. Tests share one site and mutate its flat
 * files, so they run serially in a single worker.
 */
export default defineConfig({
    testDir: './e2e',
    fullyParallel: false,
    workers: 1,
    forbidOnly: isCI,
    retries: isCI ? 1 : 0,
    timeout: 30_000,
    expect: { timeout: 7_500 },
    reporter: isCI ? [['github'], ['html', { open: 'never' }]] : [['list']],
    use: {
        baseURL: E2E_BASE_URL,
        trace: 'retain-on-failure',
        screenshot: 'only-on-failure',
        viewport: { width: 1440, height: 900 },
    },
    projects: [
        { name: 'setup', testMatch: /.*\.setup\.ts/ },
        {
            name: 'chromium',
            use: { ...devices['Desktop Chrome'], viewport: { width: 1440, height: 900 }, storageState: AUTH_STATE },
            dependencies: ['setup'],
        },
    ],
    webServer: {
        command: 'bash scripts/e2e-serve.sh',
        url: `${E2E_BASE_URL}/up`,
        // Always boot a fresh fixture site: reusing a server would leak state between runs.
        reuseExistingServer: false,
        timeout: 120_000,
        stdout: 'ignore',
        stderr: 'pipe',
        env: {
            STOKE_E2E_DIR: E2E_SITE_DIR,
            STOKE_E2E_PORT: String(E2E_PORT),
            STOKE_E2E_EMAIL: ADMIN.email,
            STOKE_E2E_PASSWORD: ADMIN.password,
        },
    },
});
