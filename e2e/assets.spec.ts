import { existsSync } from 'node:fs';
import { expect, test } from '@playwright/test';
import { sitePath, solidPng } from './fixture';

const PNG_FIXTURE = solidPng(16, 16, [232, 93, 74]);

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
