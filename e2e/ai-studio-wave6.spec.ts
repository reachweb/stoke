import { expect, test } from '@playwright/test';
import { MODELING_ENTRY, siteFile } from './fixture';

/**
 * Wave 6 Control Panel AI & Semantic Search E2E coverage.
 *
 * Runs serially alongside the other E2E specs against one throwaway `editorial` site,
 * so it never mutates seeded entries or uploads assets, and restores `config/stoke.yaml`
 * AI toggles via Playwright's independent `request` fixture in `afterEach` so cleanup
 * succeeds even if `page` closes on timeout.
 */

const DEFAULT_AI_CONFIG = {
    enabled: false,
    draftOnlyPolicy: true,
    modelTier: 'balanced',
    embeddingsEnabled: false,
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

let aiSettingsMutated = false;

test.afterEach(async ({ request }) => {
    if (!aiSettingsMutated) return;
    aiSettingsMutated = false;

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

    const restoreResp = await request.put('/cp/settings/ai', {
        headers,
        data: DEFAULT_AI_CONFIG,
    });
    expect(restoreResp.ok()).toBe(true);
});

test('cleanly hides AI triggers when AI is disabled by default across Entry Editor, Assets, and Inbox', async ({
    page,
}) => {
    const pageErrors: Error[] = [];
    page.on('pageerror', (err) => pageErrors.push(err));

    // Entry Editor (read-only visit)
    await page.goto(`/cp/collections/articles/entries/${MODELING_ENTRY.id}`);
    await expect(page.getByRole('textbox', { name: 'Title', exact: true })).toHaveValue(
        MODELING_ENTRY.title,
    );
    await expect(page.getByTestId('entry-ai-studio-trigger')).toBeHidden();
    await expect(page.getByTestId('editorial-readiness-card')).toBeHidden();

    // Assets library (read-only visit — keeps folder empty for `assets.spec.ts`)
    await page.goto('/cp/assets');
    await expect(page.getByRole('heading', { name: 'Assets' })).toBeVisible();
    await expect(page.getByTestId('assets-generate-alt-btn')).toBeHidden();
    await expect(page.getByTestId('assets-generate-image-btn')).toBeHidden();

    // AI / MCP Inbox — all 4 tabs and segmented Activity source filter render cleanly
    await page.goto('/cp/ai-inbox');
    await expect(page.getByRole('heading', { name: 'AI / MCP Inbox' })).toBeVisible();
    await page.getByTestId('inbox-tab-activity').click();
    await expect(page.getByTestId('source-filter-all')).toBeVisible();
    await expect(page.getByTestId('source-filter-mcp')).toBeVisible();
    await expect(page.getByTestId('source-filter-builtin_ai')).toBeVisible();

    await page.getByTestId('inbox-tab-alt-text').click();
    await expect(page.getByTestId('inbox-alt-text-panel')).toBeVisible();

    await page.getByTestId('inbox-tab-seo').click();
    await expect(page.getByTestId('inbox-seo-panel')).toBeVisible();

    await page.getByTestId('inbox-tab-drafts').click();
    await expect(page.getByTestId('ai-inbox-empty')).toBeVisible();

    expect(pageErrors).toEqual([]);
});

test('Settings -> AI persists policy switches to config/stoke.yaml with zero secret inputs in light and dark mode', async ({
    page,
}) => {
    const pageErrors: Error[] = [];
    page.on('pageerror', (err) => pageErrors.push(err));

    // Navigate via Settings left rail (`Developers -> AI`)
    await page.goto('/cp/settings');
    await page.getByRole('link', { name: 'AI', exact: true }).first().click();
    await expect(page).toHaveURL(/\/cp\/settings\/ai$/);
    await expect(page.getByRole('heading', { name: 'AI providers & search' })).toBeVisible();

    // Strictly secret-free UI: zero password inputs anywhere on the page
    await expect(page.locator('input[type="password"]')).toHaveCount(0);
    await expect(page.getByTestId('ai-providers-table')).toBeVisible();
    await expect(page.getByTestId('daily-token-budget-section')).toBeVisible();
    await expect(page.getByTestId('semantic-backend-badge')).toBeVisible();

    const enableSwitch = page.getByTestId('switch-ai-enabled');
    const draftOnlySwitch = page.getByTestId('switch-ai-draft-only');
    const tierSelect = page.getByTestId('select-ai-model-tier');
    const embeddingsSwitch = page.getByTestId('switch-ai-embeddings');
    const saveBtn = page.getByTestId('settings-ai-save-btn');
    const reindexBtn = page.getByTestId('btn-reindex-embeddings');

    await expect(saveBtn).toBeDisabled();
    await expect(reindexBtn).toBeDisabled();

    // Flip switches & choose a tier distinct from default (`balanced` -> `smartest`)
    aiSettingsMutated = true;
    await enableSwitch.click();
    await tierSelect.selectOption('smartest');
    await embeddingsSwitch.click();
    await expect(saveBtn).toBeEnabled();
    // Reindex must stay disabled until changes are saved to config/stoke.yaml
    await expect(reindexBtn).toBeDisabled();

    await saveBtn.click();
    await expect(page.getByText('AI settings saved and reloaded.')).toBeVisible();

    // Assert strictly within the `ai:` YAML section (sliced up to the next top-level key)
    await expect
        .poll(() => extractYamlSection(siteFile('config/stoke.yaml'), 'ai'))
        .toMatch(/^ {2}enabled:\s+true\b/m);
    const aiSection = extractYamlSection(siteFile('config/stoke.yaml'), 'ai');
    expect(aiSection).toMatch(/^ {2}model_tier:\s+smartest\b/m);

    await page.reload();
    await expect(enableSwitch).toHaveAttribute('data-state', 'checked');
    await expect(draftOnlySwitch).toHaveAttribute('data-state', 'checked');
    await expect(tierSelect).toHaveValue('smartest');
    await expect(embeddingsSwitch).toHaveAttribute('data-state', 'checked');

    // Verify light mode has zero horizontal overflow
    const lightOverflow = await page.evaluate(
        () => document.documentElement.scrollWidth > window.innerWidth,
    );
    expect(lightOverflow).toBe(false);

    // Open Account menu and assert Dark mode renders cleanly with zero horizontal overflow
    const accountMenuTrigger = page.getByRole('button', { name: /Account menu/i });
    await expect(accountMenuTrigger).toBeVisible();
    await accountMenuTrigger.click();
    const themeGroup = page.getByRole('group', { name: 'Theme preference' });
    const darkThemeBtn = themeGroup.getByRole('button', { name: 'Dark', exact: true });
    await expect(darkThemeBtn).toBeVisible();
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
        // Restore Light theme cleanly for subsequent serial specs.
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

    expect(pageErrors).toEqual([]);
});
