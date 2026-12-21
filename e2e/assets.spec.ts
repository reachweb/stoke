import { existsSync } from 'node:fs';
import { crc32, deflateSync } from 'node:zlib';
import { expect, test } from '@playwright/test';
import { sitePath } from './fixture';

/** Encodes a solid-colour RGB PNG so the test needs no binary fixture. */
function solidPng(width: number, height: number, rgb: [number, number, number]): Buffer {
    const chunk = (type: string, data: Buffer): Buffer => {
        const length = Buffer.alloc(4);
        length.writeUInt32BE(data.length);
        const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
        const crc = Buffer.alloc(4);
        crc.writeUInt32BE(crc32(body));
        return Buffer.concat([length, body, crc]);
    };
    const header = Buffer.alloc(13);
    header.writeUInt32BE(width, 0);
    header.writeUInt32BE(height, 4);
    header.set([8, 2, 0, 0, 0], 8); // 8-bit depth, truecolour, no interlace
    const row = Buffer.concat([Buffer.from([0]), Buffer.from(Array.from({ length: width }, () => rgb).flat())]);
    const pixels = Buffer.concat(Array.from({ length: height }, () => row));
    return Buffer.concat([
        Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
        chunk('IHDR', header),
        chunk('IDAT', deflateSync(pixels)),
        chunk('IEND', Buffer.alloc(0)),
    ]);
}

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
