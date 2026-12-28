import { expect, test } from '@playwright/test';
import { siteFile } from './fixture';

/**
 * Wave 4 Control Panel Git & GitHub Remote Settings E2E coverage (`T9.6`).
 *
 * Runs serially alongside the other E2E specs against one throwaway `editorial` site,
 * so it never mutates seeded entries or assets, and restores `config/stoke.yaml` Git
 * settings via Playwright's independent `request` fixture in `afterEach`.
 */

const DEFAULT_GIT_CONFIG = {
    enabled: false,
    branch: 'main',
    remote: 'origin',
    autoCommit: false,
    autoPush: false,
    trackMedia: false,
    queueEnabled: true,
    dispatchDelaySeconds: 60,
    inProcessFallback: false,
    pushMode: 'direct',
    prBranch: 'stoke/content',
    prBranchPrefix: 'stoke/',
    prDraft: false,
    conflictStrategy: 'rebase_then_pr',
    commitCiSkip: false,
    authMethod: 'none',
    githubAppId: null,
    githubInstallationId: null,
    username: 'x-access-token',
    botName: null,
    botEmail: null,
} as const;

function extractYamlSection(yaml: string, key: string): string {
    const lines = yaml.split(/\r?\n/);
    const header = `${key}:`;
    const startIdx = lines.findIndex((line) => line === header || line.startsWith(`${header} `));
    if (startIdx === -1) return '';
    const sectionLines = [lines[startIdx]];
    for (let i = startIdx + 1; i < lines.length; i += 1) {
        if (/^\S+:/.test(lines[i])) break;
        sectionLines.push(lines[i]);
    }
    return sectionLines.join('\n');
}

async function fetchXsrfHeaders(
    request: import('@playwright/test').APIRequestContext,
): Promise<Record<string, string>> {
    const csrfResp = await request.get('/cp/csrf', {
        headers: { 'X-Requested-With': 'XMLHttpRequest' },
    });
    expect(csrfResp.status()).toBe(204);

    const state = await request.storageState();
    const xsrfCookie = state.cookies.find((cookie) => cookie.name === 'XSRF-TOKEN')?.value;
    const headers: Record<string, string> = {
        Accept: 'application/json',
        'Content-Type': 'application/json',
        'X-Requested-With': 'XMLHttpRequest',
    };
    if (xsrfCookie) {
        headers['X-XSRF-TOKEN'] = decodeURIComponent(xsrfCookie);
    }
    return headers;
}

let gitSettingsMutated = false;

test.afterEach(async ({ request }) => {
    if (!gitSettingsMutated) return;
    gitSettingsMutated = false;

    const headers = await fetchXsrfHeaders(request);
    const restoreResp = await request.put('/cp/settings/git', {
        headers,
        data: DEFAULT_GIT_CONFIG,
    });
    expect(restoreResp.ok()).toBe(true);
});

test('Settings -> Git persists non-secret remote settings to config/stoke.yaml, rejects secret payloads, and renders cleanly in light & dark mode', async ({
    page,
    request,
}) => {
    const pageErrors: Error[] = [];
    page.on('pageerror', (err) => pageErrors.push(err));

    // Navigate via Settings left rail (`Developers -> Git`)
    await page.goto('/cp/settings');
    await page
        .getByRole('complementary', { name: 'Settings navigation' })
        .getByRole('link', { name: 'Git', exact: true })
        .click();
    await expect(page).toHaveURL(/\/cp\/settings\/git$/);
    await expect(page.getByRole('heading', { name: 'Git & GitHub remote' })).toBeVisible();

    // Strictly secret-free UI: zero password inputs anywhere on the page
    await expect(page.locator('input[type="password"]')).toHaveCount(0);
    await expect(page.getByTestId('git-env-secrets-table')).toBeVisible();
    await expect(page.getByTestId('secret-row-github-app')).toContainText(
        'STOKE_GIT_GITHUB_APP_PRIVATE_KEY',
    );
    await expect(page.getByTestId('secret-row-pat')).toContainText('STOKE_GIT_TOKEN');
    await expect(page.getByTestId('secret-row-ssh')).toContainText('STOKE_GIT_SSH_PRIVATE_KEY');

    const saveBtn = page.getByTestId('settings-git-save-btn');
    await expect(saveBtn).toBeDisabled();

    // Modify switches, debounce, push mode, and GitHub App non-secret IDs
    gitSettingsMutated = true;
    await page.getByTestId('switch-git-enabled').click();
    await page.getByTestId('switch-git-auto-commit').click();
    await page.getByTestId('switch-git-auto-push').click();
    await page.getByTestId('input-git-debounce').fill('45');
    await page.getByTestId('select-git-push-mode').selectOption('pull_request');
    await page.getByTestId('switch-git-pr-draft').click();
    await page.getByTestId('select-git-auth-method').selectOption('github_app');
    await page.getByTestId('input-git-app-id').fill('948210');
    await page.getByTestId('input-git-installation-id').fill('51829403');

    await expect(saveBtn).toBeEnabled();
    await saveBtn.click();
    await expect(page.getByText('Git settings saved and reloaded.')).toBeVisible();

    // Verify atomic YAML persistence inside the `git:` section with zero secret fields
    await expect
        .poll(() => extractYamlSection(siteFile('config/stoke.yaml'), 'git'))
        .toMatch(/^ {2}auto_push:\s+true\b/m);
    const gitSection = extractYamlSection(siteFile('config/stoke.yaml'), 'git');
    expect(gitSection).toMatch(/^ {2}push_mode:\s+pull_request\b/m);
    expect(gitSection).toMatch(/^ {4}dispatch_delay_seconds:\s+45\b/m);
    expect(gitSection).toMatch(/github_app_id:\s*["']?948210["']?/m);
    expect(gitSection).not.toMatch(/private_key|token:/i);

    await page.reload();
    await expect(page.getByTestId('switch-git-auto-push')).toHaveAttribute(
        'data-state',
        'checked',
    );
    await expect(page.getByTestId('select-git-push-mode')).toHaveValue('pull_request');
    await expect(page.getByTestId('input-git-debounce')).toHaveValue('45');
    await expect(page.getByTestId('input-git-app-id')).toHaveValue('948210');

    // Fail-closed API check: secret keys and sshKnownHostsPath must be rejected (422)
    const headers = await fetchXsrfHeaders(request);
    const secretResp = await request.put('/cp/settings/git', {
        headers,
        data: { token: 'ghp_must_never_be_stored' },
    });
    expect(secretResp.status()).toBe(422);

    const sshPathResp = await request.put('/cp/settings/git', {
        headers,
        data: { sshKnownHostsPath: '/dev/null' },
    });
    expect(sshPathResp.status()).toBe(422);

    const apiBaseResp = await request.put('/cp/settings/git', {
        headers,
        data: { githubApiBaseUrl: 'https://attacker.example/api/v3' },
    });
    expect(apiBaseResp.status()).toBe(422);

    // Zero horizontal overflow in Light and Dark mode
    const lightOverflow = await page.evaluate(
        () => document.documentElement.scrollWidth > window.innerWidth,
    );
    expect(lightOverflow).toBe(false);

    const accountMenuTrigger = page.getByRole('button', { name: /Account menu/i });
    await accountMenuTrigger.click();
    const themeGroup = page.getByRole('group', { name: 'Theme preference' });
    const darkThemeBtn = themeGroup.getByRole('button', { name: 'Dark', exact: true });
    try {
        await darkThemeBtn.click();
        await expect
            .poll(() => page.evaluate(() => document.documentElement.classList.contains('dark')))
            .toBe(true);
        const darkOverflow = await page.evaluate(
            () => document.documentElement.scrollWidth > window.innerWidth,
        );
        expect(darkOverflow).toBe(false);
    } finally {
        const lightThemeBtn = themeGroup.getByRole('button', { name: 'Light', exact: true });
        if (!(await lightThemeBtn.isVisible())) {
            await accountMenuTrigger.click();
        }
        if (await lightThemeBtn.isVisible()) {
            await lightThemeBtn.click();
            await expect
                .poll(() =>
                    page.evaluate(() => document.documentElement.classList.contains('dark')),
                )
                .toBe(false);
            await page.keyboard.press('Escape');
        }
    }

    // Also verify `/cp/git` loads cleanly without JS errors or horizontal overflow
    await page.goto('/cp/git');
    await expect(page.getByRole('heading', { name: 'Git', exact: true })).toBeVisible();
    const gitPageOverflow = await page.evaluate(
        () => document.documentElement.scrollWidth > window.innerWidth,
    );
    expect(gitPageOverflow).toBe(false);

    expect(pageErrors).toEqual([]);
});
