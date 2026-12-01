import { test, expect, uniqueName } from './fixtures';

test.describe('Models & Access', () => {
    test('creates, edits, filters, and deletes a model', async ({ authedPage: page }) => {
        const modelName = uniqueName('model-alias');
        const aliasName = 'fast-test';

        // Navigate to Models page
        await page.goto('/dashboard/models');
        await expect(page.getByRole('heading', { name: 'Models & Access' })).toBeVisible();

        // Add a new model
        await page.getByRole('button', { name: 'Add Model' }).click();
        await expect(page.getByRole('dialog')).toBeVisible();

        // Fill in model details
        await page.getByLabel('Logical Model Name').fill(modelName);
        await page.getByLabel('Target Model').fill('gpt-4o-mini');
        await page.getByLabel('Global Aliases (optional)').fill(aliasName);

        // Leave Access Scope as Public (default)
        await page.getByRole('button', { name: 'Create' }).click();
        await expect(page.getByRole('dialog')).toBeHidden();

        // Verify the new model appears in the table
        const row = page.locator('tbody tr', { hasText: modelName });
        await expect(row).toBeVisible();
        await expect(row).toContainText(aliasName);
        await expect(row).toContainText('gpt-4o-mini');
        await expect(row).toContainText('Public');
        await expect(row).toContainText('Active');

        // Reload and verify persistence
        await page.reload();
        await expect(page.getByRole('heading', { name: 'Models & Access' })).toBeVisible();
        await expect(page.locator('tbody tr', { hasText: modelName })).toBeVisible();

        // Edit the model - change to Restricted
        await row.getByRole('button', { name: 'Edit' }).click();
        await expect(page.getByRole('dialog')).toBeVisible();

        // Change access scope to Restricted
        await page.getByLabel('Access Scope').click();
        await page.getByRole('option', { name: 'Restricted (Selected Principals)' }).click();

        // Select at least one team if available
        const teamCheckbox = page.locator('label').filter({ hasText: 'team' }).first();
        if (await teamCheckbox.isVisible()) {
            await teamCheckbox.click();
        }

        await page.getByRole('button', { name: 'Update' }).click();
        await expect(page.getByRole('dialog')).toBeHidden();

        // Verify the model is now Restricted
        await expect(page.locator('tbody tr', { hasText: modelName })).toContainText('Restricted');

        // Test search filtering
        await page.getByPlaceholder('Search models or aliases...').fill(modelName);
        await expect(page.locator('tbody tr', { hasText: modelName })).toBeVisible();

        // Clear filter
        await page.getByPlaceholder('Search models or aliases...').fill('');
        await expect(page.locator('tbody tr', { hasText: modelName })).toBeVisible();

        // Delete the model
        await page.locator('tbody tr', { hasText: modelName }).getByRole('button', { name: 'Delete' }).click();
        const confirmModal = page.getByRole('dialog');
        await expect(confirmModal.getByRole('heading', { name: 'Delete Model' })).toBeVisible();
        await confirmModal.getByRole('button', { name: 'Delete', exact: true }).click();
        await expect(confirmModal).toBeHidden();
        await expect(page.locator('tbody tr', { hasText: modelName })).toHaveCount(0);
    });
});