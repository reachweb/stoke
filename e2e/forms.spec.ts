import { existsSync, readFileSync } from 'node:fs';
import { expect, test } from '@playwright/test';
import { siteFile, sitePath } from './fixture';

test('creates a form, configures Automagic URL, submits publicly, triages & exports in CP, then deletes it', async ({
    page,
}) => {
    await page.goto('/cp');

    // 1. Navigate to Forms via the Studio Rail.
    const rail = page.getByRole('navigation', { name: 'Primary studio navigation' });
    await rail.getByRole('link', { name: /^Forms/ }).click();
    await expect(page).toHaveURL(/\/cp\/forms$/);
    await expect(page.getByRole('heading', { name: 'Forms', exact: true })).toBeVisible();

    // 2. Create a dedicated `e2e_contact` form via the New form dialog (`Contact` starter).
    await page.getByRole('main').getByRole('button', { name: 'New form' }).first().click();
    const dialog = page.getByRole('dialog', { name: 'New form' });
    await expect(dialog).toBeVisible();
    await dialog.getByLabel('Title').fill('E2E Contact');
    await expect(dialog.getByRole('textbox', { name: 'Handle' })).toHaveValue('e2e_contact');
    await dialog.getByRole('button', { name: 'Create form' }).click();

    // Lands in the 3-panel Visual Form Builder and writes flat files on disk.
    await expect(page).toHaveURL(/\/cp\/forms\/e2e_contact\/builder$/);
    await expect.poll(() => existsSync(sitePath('content/forms/e2e_contact.yaml'))).toBe(true);
    expect(existsSync(sitePath('blueprints/forms/e2e_contact.yaml'))).toBe(true);
    expect(siteFile('content/forms/e2e_contact.yaml')).toContain('handle: e2e_contact');

    // The workspace's own top bar keeps the link to the public homepage.
    await expect(page.getByRole('link', { name: /^View site,/ })).toBeInViewport({ ratio: 1 });

    // 3. Save from the 3-panel Builder.
    await page.getByRole('button', { name: /^Save/ }).first().click();
    await expect(
        page.getByRole('region', { name: /Notifications/ }).getByText(/saved|blueprint/i).first(),
    ).toBeVisible();

    // 4. Visit Connect tab and Settings tab; disable min fill time for deterministic fast submit.
    const tabs = page.getByRole('navigation', { name: 'Form workspace tabs' });
    await tabs.getByRole('link', { name: 'Connect' }).click();
    await expect(page).toHaveURL(/\/cp\/forms\/e2e_contact\/connect$/);
    await expect(page.getByRole('heading', { name: 'Email notifications' })).toBeVisible();

    await tabs.getByRole('link', { name: 'Settings' }).click();
    await expect(page).toHaveURL(/\/cp\/forms\/e2e_contact\/settings$/);

    const minFillInput = page.getByLabel('Minimum fill time seconds');
    await minFillInput.fill('0');
    await page.getByRole('button', { name: /^Save/ }).first().click();
    await expect
        .poll(() => siteFile('content/forms/e2e_contact.yaml'))
        .toContain('min_fill_seconds: 0');

    // 5. Open the live Automagic standalone public form at `/f/e2e_contact` and submit Zero-JS PRG!
    await page.goto('/f/e2e_contact');
    await expect(page.getByRole('heading', { name: 'E2E Contact' })).toBeVisible();

    await page.getByLabel(/Name/i).fill('Clara E2E');
    await page.getByLabel(/Email/i).fill('clara.e2e@fieldnotes.test');
    await page.getByRole('radio', { name: 'Partnerships' }).check();
    await page
        .getByLabel(/Message/i)
        .fill('Verifying full Phase 11 Automagic standalone form submission end to end.');
    await page.getByRole('checkbox', { name: /Privacy consent/i }).check();

    await page.getByRole('button', { name: 'Send message' }).click();
    await expect(page.getByText('Message received')).toBeVisible();

    // 6. Return to CP Submissions inbox, inspect detail slideout, add an internal note, and export CSV.
    await page.goto('/cp/forms/e2e_contact/submissions');
    await expect(page.getByText('Clara E2E').first()).toBeVisible();

    // Click row to open 560px Submission Detail slideout.
    await page.getByText('Clara E2E').first().click();
    const slideout = page.getByRole('dialog', { name: 'Submission details' });
    await expect(slideout).toBeVisible();
    await expect(slideout.getByText('clara.e2e@fieldnotes.test')).toBeVisible();

    // Add internal editorial note.
    await slideout.getByPlaceholder('Add internal note…').fill('Triaged during Playwright E2E');
    await slideout.getByRole('button', { name: 'Add', exact: true }).click();
    await expect(slideout.getByText('Triaged during Playwright E2E')).toBeVisible();

    // Close slideout.
    await slideout.getByRole('button', { name: 'Close submission detail' }).click();
    await expect(slideout).toBeHidden();

    // Export CSV and verify downloaded content contains our submission.
    const downloadPromise = page.waitForEvent('download');
    await page.getByRole('button', { name: /^Export$/i }).click();
    await page.getByRole('menuitem', { name: 'Export as CSV' }).click();
    const download = await downloadPromise;
    expect(download.suggestedFilename()).toContain('e2e_contact');
    const downloadPath = await download.path();
    expect(downloadPath).toBeTruthy();
    if (downloadPath) {
        const csvContent = readFileSync(downloadPath, 'utf8');
        expect(csvContent).toContain('Clara E2E');
        expect(csvContent).toContain('clara.e2e@fieldnotes.test');
    }

    // 7. Clean up the dedicated E2E form via Settings -> Danger zone -> Delete form.
    await page.goto('/cp/forms/e2e_contact/settings');
    await page.getByRole('button', { name: 'Delete form' }).click();
    const confirmDialog = page.getByRole('alertdialog');
    await expect(confirmDialog).toBeVisible();
    await confirmDialog.getByRole('button', { name: 'Delete form' }).click();

    await expect(page).toHaveURL(/\/cp\/forms$/);
    await expect.poll(() => existsSync(sitePath('content/forms/e2e_contact.yaml'))).toBe(false);
});
