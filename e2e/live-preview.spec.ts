import { expect, test } from '@playwright/test';
import { MODELING_ENTRY } from './fixture';

test('live preview reflects unsaved edits and click-to-edit focuses the field', async ({ page }) => {
    await page.goto(`/cp/collections/articles/entries/${MODELING_ENTRY.id}`);
    await page.getByRole('button', { name: 'Preview ⌘⇧P' }).click();

    const preview = page.getByRole('region', { name: 'Live Preview' });
    const frame = preview.locator('iframe').contentFrame();

    const previewTitle = frame.locator('[data-stoke-field="title"]').first();
    await expect(previewTitle).toContainText(MODELING_ENTRY.title);

    // Unsaved edits are morphed into the preview without a save.
    const draftExcerpt = 'Draft excerpt that only exists in the editor.';
    await page.getByRole('textbox', { name: 'Excerpt' }).fill(draftExcerpt);
    await expect(frame.locator('[data-stoke-field="excerpt"]').first()).toContainText(draftExcerpt);

    // Clicking a marked element inside the iframe jumps to the matching CP field.
    await page.getByRole('textbox', { name: 'Body' }).focus();
    await previewTitle.click();
    await expect(page.getByRole('textbox', { name: 'Title', exact: true })).toBeFocused();

    // Turning click-to-edit off stops the jump. (Clicking into the iframe
    // itself still takes focus from the CP, so assert the jump didn't happen.)
    const toggle = preview.getByRole('button', { name: 'Click to edit' });
    await toggle.click();
    await expect(toggle).toHaveAttribute('aria-pressed', 'false');
    await page.getByRole('textbox', { name: 'Body' }).focus();
    await previewTitle.click();
    await expect(page.getByRole('textbox', { name: 'Title', exact: true })).not.toBeFocused();
});
