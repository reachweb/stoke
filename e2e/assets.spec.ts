import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { expect, test } from '@playwright/test';
import { siteFile, sitePath, solidPng } from './fixture';

const PNG_FIXTURE = solidPng(16, 16, [232, 93, 74]);
const CROP_SOURCE_FIXTURE = solidPng(640, 480, [48, 128, 184]);

test('uploads an image, shows it in the library and stores it on disk', async ({ page }) => {
    await page.goto('/cp/assets');
    await expect(page.getByText('This folder is empty')).toBeVisible();

    const chooser = page.waitForEvent('filechooser');
    await page.getByRole('button', { name: 'Upload files' }).click();
    await (await chooser).setFiles({ name: 'robin-e2e.png', mimeType: 'image/png', buffer: PNG_FIXTURE });

    const main = page.getByRole('main');
    await expect(main.getByText('robin-e2e.png').first()).toBeVisible();
    await expect(page.getByText('This folder is empty')).toBeHidden();

    expect(existsSync(sitePath('storage/app/public/assets/robin-e2e.png'))).toBe(true);

    // The upload survives a reload (server-side listing, not optimistic UI).
    await page.reload();
    await expect(main.getByText('robin-e2e.png').first()).toBeVisible();
    await expect(page.getByRole('link', { name: /Assets 1/ })).toBeVisible();
});

test('rejects a file type that is not allowed', async ({ page }) => {
    await page.goto('/cp/assets');

    const chooser = page.waitForEvent('filechooser');
    await page.getByRole('button', { name: 'Upload', exact: true }).click();
    await (await chooser).setFiles({
        name: 'payload.exe',
        mimeType: 'application/x-msdownload',
        buffer: Buffer.from('MZ not really an executable'),
    });

    await expect(page.getByRole('region', { name: /Notifications/ }).getByText(/payload\.exe|not allowed|unsupported/i)).toBeVisible();
    expect(existsSync(sitePath('storage/app/public/assets/payload.exe'))).toBe(false);
});

test('crops an image from Assets, selects the new file, refreshes counts, and preserves the original', async ({ page }) => {
    await page.goto('/cp/assets');

    const chooser = page.waitForEvent('filechooser');
    await page.getByRole('button', { name: 'Upload', exact: true }).click();
    await (await chooser).setFiles({
        name: 'crop-source.png',
        mimeType: 'image/png',
        buffer: CROP_SOURCE_FIXTURE,
    });

    const sourceTile = page.locator('[data-asset-tile="crop-source.png"]');
    await expect(sourceTile).toBeVisible();
    await expect(sourceTile).toHaveAttribute('aria-pressed', 'true');
    const originalBytes = readFileSync(sitePath('storage/app/public/assets/crop-source.png'));

    // Open the redesigned Crop dialog from the always-visible sidebar button.
    await page.getByTestId('sidebar-preview-actions').getByRole('button', { name: 'Crop' }).click();
    const cropDialog = page.getByTestId('crop-image-dialog');
    await expect(cropDialog).toBeVisible();

    // Pick the configured Thumb preset (320 x 240 in the editorial preset, fits inside 640 x 480).
    await cropDialog.getByTestId('crop-size-site-thumb').click();
    await expect(cropDialog.getByLabel('File name')).toHaveValue('crop-source-320x240');
    await expect(cropDialog.getByTestId('crop-saves-as')).toContainText('320 × 240, PNG');

    await cropDialog.getByRole('button', { name: 'Save as new image' }).click();

    await expect(cropDialog).toBeHidden();
    await expect(
        page.getByRole('region', { name: /Notifications/ }).getByText(/crop-source-320x240\.png/),
    ).toBeVisible();

    // New cropped image is selected in Assets, counts refreshed, and original file is byte-identical.
    const croppedTile = page.locator('[data-asset-tile="crop-source-320x240.png"]');
    await expect(croppedTile).toBeVisible();
    await expect(croppedTile).toHaveAttribute('aria-pressed', 'true');
    await expect(page.getByRole('link', { name: /Assets 3/ })).toBeVisible();
    expect(existsSync(sitePath('storage/app/public/assets/crop-source-320x240.png'))).toBe(true);
    expect(readFileSync(sitePath('storage/app/public/assets/crop-source.png'))).toEqual(originalBytes);
});

test('crops an image from an entry image field and persists the cropped path when saving the entry', async ({ page }) => {
    await page.goto('/cp/collections/articles/create');

    await page.getByRole('textbox', { name: 'Title', exact: true }).fill('Cropped Cover E2E Story');
    await page.getByRole('textbox', { name: 'Excerpt' }).fill('Verifies cropping an image directly from an entry field.');

    // Attach `crop-source.png` to the Social Share Image asset field in the right-hand inspector.
    await page.getByRole('button', { name: 'Social Share Image' }).click();
    const picker = page.getByTestId('media-picker-modal');
    await expect(picker).toBeVisible();
    await picker.locator('[data-asset-card="crop-source.png"]').click();
    await picker.getByRole('button', { name: 'Select asset' }).click();
    await expect(picker).toBeHidden();

    const fieldItem = page.locator('[data-asset-field-item="crop-source.png"]');
    await expect(fieldItem).toBeVisible();

    // Click Crop directly on the image field row and save with "Save and use".
    await fieldItem.getByRole('button', { name: 'Crop crop-source.png' }).click();
    const cropDialog = page.getByTestId('crop-image-dialog');
    await expect(cropDialog).toBeVisible();

    await cropDialog.getByTestId('crop-size-site-thumb').click();
    await cropDialog.getByLabel('File name').fill('field-cover-320x240');
    await cropDialog.getByRole('button', { name: 'Save and use' }).click();

    await expect(cropDialog).toBeHidden();
    await expect(page.locator('[data-asset-field-item="field-cover-320x240.png"]')).toBeVisible();

    // Publish the entry and verify both reload persistence and flat-file Markdown on disk.
    await page.getByRole('button', { name: 'Publish', exact: true }).click();
    await expect(page).toHaveURL(/\/cp\/collections\/articles\/entries\/[0-9A-HJKMNP-TV-Z]{26}/);

    await page.reload();
    await expect(page.locator('[data-asset-field-item="field-cover-320x240.png"]')).toBeVisible();

    const articlesDir = sitePath('content/collections/articles');
    const createdFile = readdirSync(articlesDir).find((f) => f.includes('cropped-cover-e2e-story'));
    expect(createdFile).toBeTruthy();
    expect(siteFile(`content/collections/articles/${createdFile}`)).toContain(
        'seo_image: field-cover-320x240.png',
    );
});
