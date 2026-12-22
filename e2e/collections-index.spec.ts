import { expect, test } from '@playwright/test';
import { existsSync } from 'node:fs';
import { siteFile, sitePath } from './fixture';

test('navigates Collections index, expanded rail submenu, collapsed flyout, and creates a collection', async ({
    page,
}) => {
    await page.goto('/cp');

    // Clicking Collections in the left Studio Rail lands on the Collections index (`/cp/collections`).
    const rail = page.getByRole('navigation', { name: 'Primary studio navigation' });
    await rail.getByRole('link', { name: /^Collections/ }).click();
    await expect(page).toHaveURL(/\/cp\/collections$/);
    await expect(page.getByRole('heading', { name: 'Collections' })).toBeVisible();

    // Parent row is active and submenu lists the seeded collections.
    await expect(rail.getByRole('link', { name: /^Collections/ })).toHaveAttribute(
        'aria-current',
        'page',
    );
    await expect(rail.getByRole('link', { name: /^Articles/ })).toBeVisible();
    await expect(rail.getByRole('link', { name: /^Pages/ })).toBeVisible();

    // Clicking a child collection opens it with the child active and breadcrumb linking back to /cp/collections.
    await rail.getByRole('link', { name: /^Articles/ }).click();
    await expect(page).toHaveURL(/\/cp\/collections\/articles$/);
    await expect(rail.getByRole('link', { name: /^Articles/ })).toHaveAttribute(
        'aria-current',
        'page',
    );
    await expect(rail.getByRole('link', { name: /^Collections/ })).not.toHaveAttribute(
        'aria-current',
    );

    const breadcrumb = page.getByRole('navigation', { name: 'Breadcrumb' });
    await breadcrumb.getByRole('link', { name: 'Collections' }).click();
    await expect(page).toHaveURL(/\/cp\/collections$/);

    // Collapsed 56px rail opens the Collections flyout menu.
    await page.getByRole('button', { name: 'Collapse sidebar' }).click();
    await page.getByRole('button', { name: 'Collections', exact: true }).click();
    await expect(page.getByRole('link', { name: /All collections/ })).toBeVisible();
    await page.keyboard.press('Escape');
    await page.getByRole('button', { name: 'Expand sidebar' }).click();

    // Create a new collection via the dialog and verify flat files on disk + navigation.
    await page.getByRole('main').getByRole('button', { name: 'New Collection' }).click();
    const dialog = page.getByRole('dialog', { name: 'Create collection' });
    await dialog.getByLabel('Title').fill('Field Notes');
    await expect(dialog.getByLabel('Handle')).toHaveValue('field_notes');
    await expect(dialog.getByLabel('Route pattern')).toHaveValue('/field_notes/{slug}');
    await dialog.getByRole('switch', { name: 'Dated entries' }).click();
    await dialog.getByRole('button', { name: 'Create collection' }).click();

    await expect(page).toHaveURL(/\/cp\/collections\/field_notes$/);
    await expect.poll(() => existsSync(sitePath('content/collections/field_notes/collection.yaml'))).toBe(
        true,
    );
    expect(siteFile('content/collections/field_notes/collection.yaml')).toContain('dated: true');
    expect(existsSync(sitePath('blueprints/collections/field_notes/field_notes.yaml'))).toBe(true);
});
