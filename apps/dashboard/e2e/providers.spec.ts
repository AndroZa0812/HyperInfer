import { test, expect, uniqueName } from './fixtures';

test.describe('Providers', () => {
    test('creates, toggles, and deletes a provider instance without leaking the key', async ({ authedPage: page }) => {
        const providerName = uniqueName('nim');

        await page.goto('/dashboard/providers');
        await expect(page.getByRole('heading', { name: 'Providers' })).toBeVisible();

        // Add via the preset picker (prefills base URL).
        await page.getByRole('button', { name: 'Add Provider' }).click();
        await expect(page.getByRole('dialog')).toBeVisible();
        await page.getByLabel('Name').fill(providerName);
        await page.getByLabel('Preset').click();
        await page.getByRole('option', { name: 'NVIDIA NIM (hosted)' }).click();
        await expect(page.getByLabel('Base URL')).toHaveValue('https://integrate.api.nvidia.com/v1');
        await page.getByLabel(/API Key/).fill('nvapi-e2e-secret');
        await page.getByRole('button', { name: 'Create' }).click();
        await expect(page.getByRole('dialog')).toBeHidden();

        // Row appears, key configured, raw key nowhere on the page.
        const row = page.locator('tbody tr', { hasText: providerName });
        await expect(row).toBeVisible();
        await expect(row).toContainText('nim');
        expect(await page.content()).not.toContain('nvapi-e2e-secret');

        // Toggle inactive (status button shows current state).
        await row.getByRole('button', { name: 'Active' }).click();
        await expect(page.locator('tbody tr', { hasText: providerName })).toContainText('Inactive');

        // Delete via confirm modal.
        await page.locator('tbody tr', { hasText: providerName }).getByRole('button', { name: 'Delete' }).click();
        const confirmModal = page.getByRole('dialog');
        await expect(confirmModal.getByRole('heading', { name: 'Delete Provider' })).toBeVisible();
        await confirmModal.getByRole('button', { name: 'Delete', exact: true }).click();
        await expect(confirmModal).toBeHidden();
        await expect(page.locator('tbody tr', { hasText: providerName })).toHaveCount(0);
    });
});
