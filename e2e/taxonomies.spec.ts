import { expect, test } from '@playwright/test';
import { appendFileSync, existsSync } from 'node:fs';
import { MODELING_ENTRY, siteFile, sitePath, solidPng } from './fixture';

// Runs last alphabetically: it adds a field to the Articles Blueprint and untags a seeded article.

test('creates a taxonomy, edits and deletes a term, and explains what blocks deleting it', async ({
    page,
}) => {
    await page.goto('/cp');
    const rail = page.getByRole('navigation', { name: 'Primary studio navigation' });
    await rail.getByRole('link', { name: /^Taxonomies/ }).click();
    await expect(page).toHaveURL(/\/cp\/taxonomies$/);
    await expect(page.getByRole('heading', { name: 'Taxonomies', level: 1 })).toBeVisible();
    await expect(rail.getByRole('link', { name: /^Tags/ })).toBeVisible();

    // Create, linked to Articles.
    await page.getByRole('main').getByRole('button', { name: 'New Taxonomy' }).click();
    const create = page.getByRole('dialog', { name: 'Create taxonomy' });
    await create.getByLabel('Title').fill('Field Topics');
    await expect(create.getByLabel('Handle')).toHaveValue('field_topics');
    await expect(create.getByLabel('Route pattern')).toHaveValue('');
    await create.getByRole('checkbox', { name: 'Articles' }).click();
    await create.getByRole('button', { name: 'Create taxonomy' }).click();
    await expect(page).toHaveURL(/\/cp\/taxonomies\/field_topics$/);
    expect(siteFile('content/taxonomies/field_topics/taxonomy.yaml')).not.toContain('route:');
    expect(siteFile('content/collections/articles/collection.yaml')).toContain('field_topics');
    expect(siteFile('blueprints/collections/articles/article.yaml')).toContain('field_topics');

    // Create a term from the index's deep link.
    await page.getByRole('navigation', { name: 'Breadcrumb' }).getByRole('link', { name: 'Taxonomies' }).click();
    await page.getByRole('link', { name: 'New term in Field Topics' }).click();
    const newTerm = page.getByRole('dialog', { name: 'New Field Topic' });
    await newTerm.getByLabel('Title').fill('Robots');
    await newTerm.getByRole('button', { name: 'Create Field Topic' }).click();
    await expect(page).toHaveURL(/\/cp\/taxonomies\/field_topics$/);

    // Edit it in the slideout and save with the keyboard.
    await page.getByRole('button', { name: 'Edit Robots' }).click();
    const editor = page.getByRole('dialog', { name: /Edit Field Topic/ });
    await editor.getByLabel('Title').fill('Robotics');
    await page.keyboard.press('ControlOrMeta+s');
    await expect(editor).toBeHidden();
    await expect(page.getByRole('button', { name: 'Edit Robotics' })).toBeVisible();
    expect(siteFile('content/taxonomies/field_topics/robots.yaml')).toContain('title: Robotics');

    // Delete the unused term.
    await page.getByRole('button', { name: 'Actions for Robotics' }).click();
    await page.getByRole('menuitem', { name: 'Delete' }).click();
    const confirm = page.getByRole('alertdialog', { name: 'Delete “Robotics”?' });
    await expect(confirm).toContainText('No entries use it.');
    await confirm.getByRole('button', { name: 'Delete term' }).click();
    await expect(confirm).toBeHidden();
    await expect
        .poll(() => existsSync(sitePath('content/taxonomies/field_topics/robots.yaml')))
        .toBe(false);

    // The Articles Blueprint field blocks deleting the taxonomy.
    await page.getByRole('button', { name: 'Configure' }).click();
    const settings = page.getByRole('dialog', { name: /Configure taxonomy/ });
    await expect(settings.getByRole('button', { name: 'Delete' })).toBeDisabled();
    await expect(settings).toContainText('collections/articles/article');
});

test('deletes a term in use and takes it out of the entries', async ({ page }) => {
    await page.goto('/cp/taxonomies/tags');
    await page.getByRole('button', { name: 'Edit Guides' }).click();
    const editor = page.getByRole('dialog', { name: /Edit Tag · Guides/ });
    await expect(editor.getByLabel('Slug')).toHaveAttribute('readonly', '');
    await expect(editor.getByRole('button', { name: MODELING_ENTRY.title })).toBeVisible();

    await editor.getByRole('button', { name: 'Delete tag…' }).click();
    const confirm = page.getByRole('alertdialog', { name: 'Delete “Guides”?' });
    await expect(confirm).toContainText(MODELING_ENTRY.title);
    await expect(confirm.getByRole('checkbox', { name: /Also remove it/ })).toBeChecked();
    await confirm.getByRole('button', { name: 'Delete term' }).click();

    // The slideout is aria-hidden behind the dialog, so wait for the dialog itself to close first.
    await expect(confirm).toBeHidden();
    await expect
        .poll(() => existsSync(sitePath('content/taxonomies/tags/guides.yaml')))
        .toBe(false);
    await expect(editor).toBeHidden();
    await expect(page.getByRole('button', { name: 'Edit Architecture' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Edit Guides' })).toBeHidden();
    const article = siteFile('content/collections/articles/2025-02-01.modeling-content-with-blueprints.md');
    expect(article).not.toContain('- guides');
    expect(article).toContain('- architecture');
});

test('picks an image for a term from the media library inside the slideout', async ({ page }) => {
    // No seeded slideout has an asset field, so give tags a cover image.
    appendFileSync(
        sitePath('blueprints/taxonomies/tags/tag.yaml'),
        '      - handle: cover\n        display: Cover image\n        type: asset\n',
    );
    await expect
        .poll(async () => {
            const term = await page.request.get('/cp/taxonomies/tags/terms/architecture', {
                headers: { Accept: 'application/json' },
            });
            return term.text();
        })
        .toContain('Cover image');

    await page.goto('/cp/taxonomies/tags');
    await page.getByRole('button', { name: 'Edit Architecture' }).click();
    const editor = page.getByRole('dialog', { name: /Edit Tag · Architecture/ });
    const choose = editor.locator('button', { hasText: 'Choose from library' });
    await choose.click();

    // Focus moves in, and Escape closes the picker but not the term.
    const picker = page.getByRole('dialog', { name: 'Choose Cover image' });
    await expect(picker.getByLabel('Search assets')).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(picker).toBeHidden();
    await expect(choose).toBeFocused();

    // Real mouse clicks: a modal slideout disables pointer events outside itself.
    await choose.click();
    const chooser = page.waitForEvent('filechooser');
    await picker.getByRole('button', { name: 'Upload', exact: true }).click();
    await (await chooser).setFiles({
        name: 'term-cover-e2e.png',
        mimeType: 'image/png',
        buffer: solidPng(16, 16, [27, 27, 31]),
    });
    await picker.locator('[data-asset-card="term-cover-e2e.png"]').click();
    await picker.getByRole('button', { name: 'Select asset' }).click();
    await expect(picker).toBeHidden();
    await expect(editor.getByText('term-cover-e2e.png').first()).toBeVisible();

    await editor.getByRole('button', { name: /^Save/ }).click();
    await expect(editor).toBeHidden();
    expect(siteFile('content/taxonomies/tags/architecture.yaml')).toContain(
        'cover: term-cover-e2e.png',
    );
});
