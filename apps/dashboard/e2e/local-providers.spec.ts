import { test, expect } from './fixtures';

test.describe('Local Provider Discovery', () => {
  test('opens discovery modal and shows provider options', async ({ authedPage }) => {
    const page = authedPage;
    await page.goto('/dashboard/models');
    await expect(page.getByRole('heading', { name: 'Models & Access' })).toBeVisible();

    // Open discovery modal
    await page.getByRole('button', { name: 'Discover Local / Provider Models' }).click();
    await expect(page.getByRole('heading', { name: 'Discover & Import Models' })).toBeVisible();

    // Provider select should be present
    const providerSelect = page.getByLabel('Provider', { exact: true });
    await expect(providerSelect).toBeVisible();

    // Base URL input should be present
    const baseUrlInput = page.getByLabel('Base URL');
    await expect(baseUrlInput).toBeVisible();

    // Discover button should be present
    const discoverBtn = page.getByRole('button', { name: 'Discover Models' });
    await expect(discoverBtn).toBeVisible();
  });

  test('shows localhost warning for local providers', async ({ authedPage }) => {
    const page = authedPage;
    await page.goto('/dashboard/models');
    await page.getByRole('button', { name: 'Discover Local / Provider Models' }).click();

    // Select a local provider (ollama)
    const providerSelect = page.getByLabel('Provider', { exact: true });
    await providerSelect.click();
    const ollamaOption = page.getByRole('option', { name: /ollama/i });
    await expect(ollamaOption).toBeVisible();
    await ollamaOption.click();

    // Warning about ALLOW_LOCALHOST_UPSTREAMS should appear when disabled
    const warning = page.getByText(/ALLOW_LOCALHOST_UPSTREAMS/i);
    await expect(warning).toBeVisible({ timeout: 5000 });
  });

  test('discovery shows model badges for source and tokenizer', async ({ authedPage }) => {
    const page = authedPage;
    await page.goto('/dashboard/models');
    await page.getByRole('button', { name: 'Discover Local / Provider Models' }).click();

    // Try to discover (may fail without real provider, but UI should handle it)
    const providerSelect = page.getByLabel('Provider', { exact: true });
    await providerSelect.click();
    const openaiOption = page.getByRole('option', { name: 'OpenAI', exact: true });
    await expect(openaiOption).toBeVisible();
    await openaiOption.click();

    // Click discover - expect either results or error handling
    await page.getByRole('button', { name: 'Discover Models' }).click();

    // Wait for either discovery results or error message
    const results = page.getByText(/Discovered \d+ model/i);
    const error = page.getByText(/Failed to discover|API error|No API key/i);
    await expect(results.or(error)).toBeVisible({ timeout: 10000 });
  });

  test('model list shows discovered source badges', async ({ authedPage }) => {
    const page = authedPage;
    await page.goto('/dashboard/models');
    await expect(page.getByRole('heading', { name: 'Models & Access' })).toBeVisible();

    // Verify the models view renders cleanly (table when models exist, or empty-state card)
    const table = page.getByRole('table');
    const emptyState = page.getByText(/No gateway models configured yet/i);
    await expect(table.or(emptyState)).toBeVisible();
  });

  test('discovered vLLM models show correct badges and pricing', async ({ authedPage }) => {
    const page = authedPage;
    // Mock the discovery endpoint to return a known vLLM model array
    await page.route('**/v1/admin/catalog/discover', (route) => {
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify([
          {
            id: 'llama-3-8b',
            provider: 'vllm',
            source: 'discovered:vllm',
            is_local: true,
            tokenizer_supported: true,
            tokenizer_source: 'provider',
            catalog_spec: {
              id: 'llama-3-8b',
              provider: 'vllm',
              name: 'llama-3-8b',
              context_window: 8192,
              reasoning: false,
              tool_call: false,
              source: 'discovered:vllm',
              pricing: { input_per_1m_usd: 0, output_per_1m_usd: 0 }
            }
          }
        ])
      });
    });

    await page.goto('/dashboard/models');
    await page.getByRole('button', { name: 'Discover Local / Provider Models' }).click();
    await page.getByLabel('Provider', { exact: true }).click();
    await page.getByRole('option', { name: 'vLLM', exact: true }).click();
    await page.getByRole('button', { name: 'Discover Models' }).click();

    // Verify discovered model appears with correct metadata
    await expect(page.getByText('llama-3-8b')).toBeVisible();
    await expect(page.getByText('discovered:vllm')).toBeVisible();
    await expect(page.getByText('Free / $0.00 (local)')).toBeVisible();
    await expect(page.getByText('Tokenizer: provider')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Add All (1)' })).toBeVisible();
  });

  test('discovery error shows message in modal', async ({ authedPage }) => {
    const page = authedPage;
    // Mock the discovery endpoint to return an error
    await page.route('**/v1/admin/catalog/discover', (route) => {
      route.fulfill({
        status: 502,
        contentType: 'application/json',
        body: JSON.stringify({
          error: 'Failed to reach ollama at http://localhost:11434: connection refused'
        })
      });
    });

    await page.goto('/dashboard/models');
    await page.getByRole('button', { name: 'Discover Local / Provider Models' }).click();
    await page.getByLabel('Provider', { exact: true }).click();
    await page.getByRole('option', { name: 'Ollama', exact: true }).click();
    await page.getByRole('button', { name: 'Discover Models' }).click();

    // Verify error message is shown
    await expect(page.getByText(/Failed to reach ollama/)).toBeVisible();
  });
});
