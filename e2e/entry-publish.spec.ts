import { expect, test } from '@playwright/test';
import { WELCOME_ENTRY, siteFile } from './fixture';

test('edits and publishes an entry: flat file, CP and public page all update', async ({ page }) => {
    const newTitle = 'Welcome to Stoke, edited end to end';
    const newExcerpt = 'Edited in a real browser by the Playwright suite.';

    await page.goto(`/cp/collections/articles/entries/${WELCOME_ENTRY.id}`);
    const title = page.getByRole('textbox', { name: 'Title', exact: true });
    await expect(title).toHaveValue(WELCOME_ENTRY.title);

    await title.fill(newTitle);
    await page.getByRole('textbox', { name: 'Excerpt' }).fill(newExcerpt);
    await page.getByRole('button', { name: 'Publish', exact: true }).click();

    // The Markdown file on disk is the source of truth.
    await expect.poll(() => siteFile(WELCOME_ENTRY.file)).toContain(`title: ${newTitle}`);
    const file = siteFile(WELCOME_ENTRY.file);
    expect(file).toContain(newExcerpt);
    expect(file).toContain('status: published');
    // Locked slug must not follow the title.
    expect(file).toContain('slug: welcome-to-stoke');

    // A fresh load of the editor shows the saved values.
    await page.reload();
    await expect(page.getByRole('textbox', { name: 'Title', exact: true })).toHaveValue(newTitle);

    // The public site renders the published change.
    const response = await page.request.get('/articles/welcome-to-stoke');
    expect(response.status()).toBe(200);
    expect(await response.text()).toContain(newTitle);
});

test('creates a new article and publishes it to the public site', async ({ page }) => {
    const title = 'Field Report from the Playwright Suite';

    await page.goto('/cp/collections/articles');
    await page.getByRole('link', { name: 'New Article' }).click();
    await expect(page).toHaveURL(/\/cp\/collections\/articles\/create/);

    await page.getByRole('textbox', { name: 'Title', exact: true }).fill(title);
    await expect(page.getByRole('textbox', { name: 'Slug' })).toHaveValue('field-report-from-the-playwright-suite');
    await page.getByRole('textbox', { name: 'Excerpt' }).fill('A short excerpt for the new article.');
    await page.getByRole('button', { name: 'Publish', exact: true }).click();

    // After the first save the editor moves to the persisted entry's URL.
    await expect(page).toHaveURL(/\/cp\/collections\/articles\/entries\/[0-9A-HJKMNP-TV-Z]{26}/);

    await page.goto('/cp/collections/articles');
    await expect(page.getByRole('link', { name: title })).toBeVisible();

    const response = await page.request.get('/articles/field-report-from-the-playwright-suite');
    expect(response.status()).toBe(200);
    expect(await response.text()).toContain(title);
});
