import { expect, test } from '@playwright/test';
import { ADMIN } from './fixture';

// These tests drive the login form itself, so start signed out.
test.use({ storageState: { cookies: [], origins: [] } });

test('redirects a signed-out visitor from /cp to the login page', async ({ page }) => {
    await page.goto('/cp/collections/articles');
    await expect(page).toHaveURL(/\/cp\/login/);
    await expect(page.getByRole('heading', { name: 'Sign in to Fieldnotes' })).toBeVisible();
});

test('rejects a wrong password without signing in', async ({ page }) => {
    await page.goto('/cp/login');
    await page.getByRole('textbox', { name: 'Email' }).fill(ADMIN.email);
    await page.getByRole('textbox', { name: 'Password' }).fill('definitely-not-the-password');
    await page.getByRole('button', { name: 'Sign in' }).click();

    await expect(page.getByRole('alert').first()).toBeVisible();
    await expect(page).toHaveURL(/\/cp\/login/);

    // The session must still be anonymous.
    await page.goto('/cp');
    await expect(page).toHaveURL(/\/cp\/login/);
});

test('signs in, then signs out and loses access', async ({ page }) => {
    await page.goto('/cp/login');
    await page.getByRole('textbox', { name: 'Email' }).fill(ADMIN.email);
    await page.getByRole('textbox', { name: 'Password' }).fill(ADMIN.password);
    await page.getByRole('button', { name: 'Sign in' }).click();

    const accountMenu = page.getByRole('button', { name: `Account menu for ${ADMIN.name}` });
    await expect(accountMenu).toBeVisible();

    await accountMenu.click();
    await page.getByRole('menuitem', { name: 'Sign out' }).click();
    await expect(page).toHaveURL(/\/cp\/login/);

    await page.goto('/cp/collections/articles');
    await expect(page).toHaveURL(/\/cp\/login/);
});
