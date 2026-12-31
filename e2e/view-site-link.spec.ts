import { expect, test } from '@playwright/test';
import { E2E_BASE_URL, MODELING_ENTRY } from './fixture';

const viewSite = { name: /^View site,/ };

test('opens the public homepage in a new tab from the top bar', async ({ page, context }) => {
    await page.goto('/cp');
    const [site] = await Promise.all([
        context.waitForEvent('page'),
        page.getByRole('banner').getByRole('link', viewSite).click(),
    ]);
    await expect(site).toHaveURL(`${E2E_BASE_URL}/`);
    await expect(site).toHaveTitle(/Fieldnotes/);
});

test('is on every top bar except the entry editor, without overflowing it', async ({ page }) => {
    for (const path of ['/cp/collections/articles', '/cp/settings', '/cp/globals/site', '/cp/blueprints/collections/articles/article']) {
        await page.goto(path);
        const link = page.getByRole('banner').getByRole('link', viewSite);
        await expect(link, path).toBeVisible();
        await expect(link, path).toBeInViewport({ ratio: 1 });
    }

    await page.setViewportSize({ width: 390, height: 844 });
    for (const path of ['/cp', '/cp/globals/site']) {
        await page.goto(path);
        await expect(page.getByRole('banner').getByRole('link', viewSite), path).toBeInViewport({ ratio: 1 });
    }

    await page.goto(`/cp/collections/articles/entries/${MODELING_ENTRY.id}`);
    await expect(page.getByRole('link', { name: 'Back to Articles' })).toBeVisible();
    await expect(page.getByRole('link', viewSite)).toHaveCount(0);
});
