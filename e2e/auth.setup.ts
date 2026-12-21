import { expect, test as setup } from '@playwright/test';
import { ADMIN, AUTH_STATE } from './fixture';

setup('sign in as the seeded admin', async ({ page }) => {
    await page.goto('/cp/login');
    await page.getByRole('textbox', { name: 'Email' }).fill(ADMIN.email);
    await page.getByRole('textbox', { name: 'Password' }).fill(ADMIN.password);
    await page.getByRole('button', { name: 'Sign in' }).click();

    await expect(page).toHaveURL(/\/cp\/?$/);
    await expect(page.getByRole('button', { name: `Account menu for ${ADMIN.name}` })).toBeVisible();

    await page.context().storageState({ path: AUTH_STATE });
});
