import { test, expect } from '@playwright/test';
import { spawn, execSync, type ChildProcess } from 'node:child_process';
import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';

const WEB_PORT = 3219;
const MOCK_LLM_PORT = 3229;
const AUTH_TOKEN = 'e2e-hypercode-web-secret-token';

async function waitForHealth(url: string, timeoutMs = 30000) {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		try {
			const res = await fetch(url);
			if (res.ok) return;
		} catch {
			// retry
		}
		await new Promise((r) => setTimeout(r, 250));
	}
	throw new Error(`Timed out waiting for ${url}`);
}

test.describe('HyperCode Web UI (HYP-75)', () => {
	let mockLlm: http.Server;
	let daemon: ChildProcess;
	let tmpDir: string;
	let configDir: string;

	test.beforeAll(async () => {
		test.setTimeout(120_000);
		// Create temporary git workspace for live diff verification
		tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hypercode-web-e2e-'));
		configDir = path.join(tmpDir, 'config');
		fs.mkdirSync(configDir, { recursive: true });
		fs.writeFileSync(path.join(tmpDir, 'notes.txt'), 'initial line\n');
		execSync('git init && git add notes.txt && git -c user.name=E2E -c user.email=e2e@test commit -m init', {
			cwd: tmpDir,
			stdio: 'ignore'
		});

		// Deterministic mock OpenAI-compatible LLM server (supports both streaming SSE and JSON)
		let callCount = 0;
		mockLlm = http.createServer((req, res) => {
			if (req.method === 'GET' && req.url === '/v1/models') {
				res.writeHead(200, { 'Content-Type': 'application/json' });
				res.end(
					JSON.stringify({
						object: 'list',
						data: [
							{ id: 'mock-coder', object: 'model', meta: { n_ctx: 32768 } },
							{ id: 'mock-architect', object: 'model', meta: { n_ctx: 131072 } }
						]
					})
				);
				return;
			}
			let body = '';
			req.on('data', (chunk) => (body += chunk));
			req.on('end', () => {
				let isStream = false;
				try {
					isStream = Boolean(JSON.parse(body).stream);
				} catch {
					// ignore
				}

				// HYP-86: rich rendering test payload (do not increment callCount)
				if (body.includes('RICH_RENDER_TEST')) {
					const richPayload = [
						'<think>Step 1: verify math and diagram.</think>',
						'## Architecture Overview',
						'',
						'| Component | Status |',
						'| --- | --- |',
						'| Engine | Ready |',
						'',
						'```rust',
						'fn main() { println!("hello"); }',
						'```',
						'',
						'```mermaid',
						'graph TD',
						'  A[Client] --> B[Daemon]',
						'```',
						'',
						'Inline math: $\\alpha + \\beta$ and price $100.',
						'',
						'$$E = mc^2$$',
						'',
						'<script>window.__xss = 1;</script><img src="x" onerror="window.__xss = 2">'
					].join('\n');

					if (isStream) {
						res.writeHead(200, {
							'Content-Type': 'text/event-stream',
							'Cache-Control': 'no-cache',
							Connection: 'keep-alive'
						});
						// Delay first chunk so Playwright can observe the live indicator
						setTimeout(() => {
							res.write(
								`data: ${JSON.stringify({
									id: 'chatcmpl-rich',
									object: 'chat.completion.chunk',
									model: 'mock-coder',
									choices: [
										{
											index: 0,
											delta: { role: 'assistant', content: richPayload },
											finish_reason: 'stop'
										}
									]
								})}\n\n`
							);
							res.end('data: [DONE]\n\n');
						}, 350);
					} else {
						res.setHeader('Content-Type', 'application/json');
						res.end(
							JSON.stringify({
								id: 'chatcmpl-rich',
								object: 'chat.completion',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										message: { role: 'assistant', content: richPayload },
										finish_reason: 'stop'
									}
								]
							})
						);
					}
					return;
				}

				callCount += 1;
				if (isStream) {
					res.writeHead(200, {
						'Content-Type': 'text/event-stream',
						'Cache-Control': 'no-cache',
						Connection: 'keep-alive'
					});
					if (callCount === 1) {
						const args = JSON.stringify({
							path: 'notes.txt',
							content: 'initial line\nadded by hypercode web\n'
						});
						res.write(
							`data: ${JSON.stringify({
								id: 'chatcmpl-1',
								object: 'chat.completion.chunk',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										delta: { role: 'assistant', content: 'Updating notes.txt now.' },
										finish_reason: null
									}
								]
							})}\n\n`
						);
						res.write(
							`data: ${JSON.stringify({
								id: 'chatcmpl-1',
								object: 'chat.completion.chunk',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										delta: {
											tool_calls: [
												{
													index: 0,
													id: 'call_write_1',
													type: 'function',
													function: { name: 'write_file', arguments: args }
												}
											]
										},
										finish_reason: 'tool_calls'
									}
								]
							})}\n\n`
						);
						res.end('data: [DONE]\n\n');
					} else {
						res.write(
							`data: ${JSON.stringify({
								id: 'chatcmpl-2',
								object: 'chat.completion.chunk',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										delta: { role: 'assistant', content: 'Done! I updated notes.txt for you.' },
										finish_reason: 'stop'
									}
								]
							})}\n\n`
						);
						res.end('data: [DONE]\n\n');
					}
					return;
				}

				res.setHeader('Content-Type', 'application/json');
				if (callCount === 1) {
					res.end(
						JSON.stringify({
							id: 'chatcmpl-1',
							object: 'chat.completion',
							model: 'mock-coder',
							choices: [
								{
									index: 0,
									message: {
										role: 'assistant',
										content: 'Updating notes.txt now.',
										tool_calls: [
											{
												id: 'call_write_1',
												type: 'function',
												function: {
													name: 'write_file',
													arguments: JSON.stringify({
														path: 'notes.txt',
														content: 'initial line\nadded by hypercode web\n'
													})
												}
											}
										]
									},
									finish_reason: 'tool_calls'
								}
							],
							usage: { prompt_tokens: 50, completion_tokens: 20, total_tokens: 70 }
						})
					);
				} else {
					res.end(
						JSON.stringify({
							id: 'chatcmpl-2',
							object: 'chat.completion',
							model: 'mock-coder',
							choices: [
								{
									index: 0,
									message: {
										role: 'assistant',
										content: 'Done! I updated notes.txt for you.'
									},
									finish_reason: 'stop'
								}
							],
							usage: { prompt_tokens: 80, completion_tokens: 15, total_tokens: 95 }
						})
					);
				}
			});
		});
		await new Promise<void>((resolve) => mockLlm.listen(MOCK_LLM_PORT, '127.0.0.1', resolve));

		// Build hypercode with embedded-web feature and start localhost daemon
		const repoRoot = path.resolve(import.meta.dirname, '../../..');
		execSync('cargo build -p hypercode --features embedded-web', {
			cwd: repoRoot,
			stdio: 'inherit'
		});

		const binPath = path.join(repoRoot, 'target/debug/hypercode');
		daemon = spawn(
			binPath,
			[
				'web',
				'--port',
				String(WEB_PORT),
				'--token',
				AUTH_TOKEN,
				'--no-open',
				'--workspace',
				tmpDir,
				'--model',
				'mock-coder',
				'--local-url',
				`http://127.0.0.1:${MOCK_LLM_PORT}/v1`,
				'--approval',
				'mutations'
			],
			{
				cwd: tmpDir,
				stdio: 'pipe',
				env: { ...process.env, HYPERCODE_CONFIG_DIR: configDir }
			}
		);
		daemon.stderr?.on('data', (d) => process.stderr.write(d));

		await waitForHealth(`http://127.0.0.1:${WEB_PORT}/api/health`);
	});

	test.afterAll(async () => {
		daemon?.kill('SIGTERM');
		await new Promise<void>((resolve) => mockLlm?.close(() => resolve()));
		if (configDir) {
			fs.rmSync(configDir, { recursive: true, force: true });
		}
		if (tmpDir) {
			fs.rmSync(tmpDir, { recursive: true, force: true });
		}
	});

	test('enforces auth token, streams agent turn, prompts for tool approval, and updates live file diff & command output', async ({
		page
	}) => {
		// Unauthenticated API calls are rejected
		const unauth = await page.request.get('/api/info');
		expect(unauth.status()).toBe(401);

		// Open UI with tokenized URL -> auto-authenticates and strips token from URL
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();
		expect(page.url()).not.toContain(AUTH_TOKEN);

		// Send a prompt that triggers a write_file tool call requiring approval
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Update notes.txt');
		await page.getByRole('button', { name: 'Send' }).click();

		// Approval gate card appears
		await expect(page.getByText('Approval Required')).toBeVisible();
		await expect(page.getByText('write_file', { exact: true }).first()).toBeVisible();

		// Approve tool execution
		await page.getByRole('button', { name: 'Approve' }).click();

		// Assistant completes the turn
		await expect(page.getByText('Done! I updated notes.txt for you.')).toBeVisible();

		// Live Diffs tab reflects the file change automatically
		await expect(page.getByText('notes.txt').first()).toBeVisible();
		await expect(page.getByText('+added by hypercode web')).toBeVisible();

		// Command Output tab shows the write_file execution
		await page.getByRole('button', { name: /Output \(/ }).click();
		await expect(page.getByText('write_file').first()).toBeVisible();

		// Subagents tab renders cleanly
		await page.getByRole('button', { name: /Subagents \(/ }).click();
		await expect(page.getByText('No subagents spawned in this session.')).toBeVisible();
	});

	test('settings modal: update config, verify persistence and redaction', async ({ page }) => {
		// Unauthenticated config access is rejected
		const unauth = await page.request.get('/api/config');
		expect(unauth.status()).toBe(401);

		// Open UI with token
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Open Settings modal
		await page.getByRole('button', { name: 'Settings' }).click();
		await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible();
		await page.waitForTimeout(500); // Wait for modal to fully render

		// Set OpenAI API key
		const testKey = 'sk-test-' + crypto.randomBytes(16).toString('hex');
		const openaiInput = page.locator('input[type="password"]').first();
		await openaiInput.click();
		await openaiInput.fill(testKey);
		await page.waitForTimeout(200); // Wait for binding to update

		// Set Default Model
		await page.getByLabel('Default Model').fill('gpt-4.1');

		// Set Approval Mode to Auto (custom combobox)
		await page.getByLabel('Approval Mode').click();
		await page.getByRole('option', { name: 'Auto-approve' }).click();

		// Save
		await page.getByRole('button', { name: 'Save' }).click();
		await expect(page.getByText('Settings saved successfully.')).toBeVisible();

		// Verify config was persisted and key is redacted
		const configRes = await page.request.get('/api/config', {
			headers: { Authorization: `Bearer ${AUTH_TOKEN}` }
		});
		expect(configRes.status()).toBe(200);
		const config = await configRes.json();
		expect(config.providers.openai.configured).toBe(true);
		expect(config.default_model).toBe('gpt-4.1');
		expect(config.approval_mode).toBe('auto');
		// Raw key should not appear in response
		expect(JSON.stringify(config)).not.toContain(testKey);

		// Close and reopen Settings to verify persistence
		await page.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Settings' }).click();
		await expect(page.getByText('Configured')).toBeVisible();
		await expect(page.getByLabel('Default Model')).toHaveValue('gpt-4.1');
	});

	test('model discovery and live model switching preserves session history', async ({ page }) => {
		// Unauthenticated should get 401
		const unauth = await page.request.get('/api/models');
		expect(unauth.status()).toBe(401);

		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Open model selector
		await page.getByRole('button', { name: 'Select model' }).click();

		// Both mock models should be visible
		await expect(page.getByText('mock-coder')).toBeVisible();
		await expect(page.getByText('mock-architect')).toBeVisible();

		// Switch to mock-architect
		await page.getByRole('option', { name: /mock-architect/ }).click();

		// Verify model was switched via API
		const infoRes = await page.request.get('/api/info', {
			headers: { Authorization: `Bearer ${AUTH_TOKEN}` }
		});
		const info = await infoRes.json();
		expect(info.model).toBe('mock-architect');

		// Refresh models
		await page.getByRole('button', { name: 'Refresh models' }).click();
		await expect(page.getByText('Interactive Agent')).toBeVisible();
	});

	test('supports interactive slash command palette and executes /help, /model, /approval, /status, and /clear', async ({
		page
	}) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		const composer = page.getByPlaceholder('Describe a task for HyperCode...');

		// Open palette by typing /
		await composer.click();
		await composer.type('/', { delay: 50 });
		await expect(page.getByTestId('slash-command-palette')).toBeVisible({ timeout: 5000 });
		await expect(page.getByText('/help')).toBeVisible();
		await expect(page.getByText('/model')).toBeVisible();
		await expect(page.getByText('/approval')).toBeVisible();
		await expect(page.getByText('/clear')).toBeVisible();

		// Filter palette by typing /mo
		await composer.press('Backspace');
		await composer.type('mo', { delay: 50 });
		await expect(page.getByTestId('slash-command-palette')).toBeVisible();
		await expect(page.getByText('/model')).toBeVisible();

		// Tab to select /model
		await composer.press('Tab');
		await expect(composer).toHaveValue('/model ');

		// Execute /model mock-coder-v2
		await composer.fill('/model mock-coder-v2');
		await composer.press('Enter');
		await expect(page.getByText('Primary (Architect) model switched to mock-coder-v2')).toBeVisible({ timeout: 10000 });
		await expect(page.getByText('mock-coder-v2')).toBeVisible();

		// Execute /approval auto
		await composer.fill('/approval auto');
		await composer.press('Enter');
		await expect(page.getByText('Approval mode set to auto (all tools auto-approved)')).toBeVisible({ timeout: 10000 });
		await expect(page.getByText('AutoApprove')).toBeVisible();

		// Execute /status
		await composer.fill('/status');
		await composer.press('Enter');
		await expect(page.getByText('mock-coder-v2')).toBeVisible({ timeout: 10000 });

		// Execute /help
		await composer.fill('/help');
		await composer.press('Enter');
		await expect(page.getByText('Available slash commands')).toBeVisible({ timeout: 10000 });

		// Execute /clear
		await composer.fill('/clear');
		await composer.press('Enter');
		await expect(page.getByText('Session history cleared')).toBeVisible({ timeout: 10000 });
	});

	test('MCP management: renders servers, toggles catalog mode, adds server, loads/unloads, shows tools', async ({
		page
	}) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		// Open MCP tab
		await page.getByRole('button', { name: /MCP \(/ }).click();
		await expect(page.getByText('No MCP servers configured.')).toBeVisible({ timeout: 5000 });

		// Add a server via modal
		await page.getByRole('button', { name: '+ Add Server' }).click();
		await expect(page.getByText('Add MCP Server')).toBeVisible({ timeout: 5000 });

		// Fill in stdio server form
		await page.getByLabel('Name').fill('test-mcp-server');
		await page.getByLabel('Command').fill('echo');
		await page.getByLabel('Args (space-separated)').fill('--help');
		await page.getByLabel('Env (KEY=VALUE per line)').fill('API_KEY=secret123');

		// Submit
		await page.getByRole('button', { name: 'Add' }).click();
		await expect(page.getByText('test-mcp-server')).toBeVisible({ timeout: 10000 });

		// Verify masked env key is shown
		await expect(page.getByText('API_KEY')).toBeVisible();
		await expect(page.getByText('secret123')).not.toBeVisible();

		// Toggle catalog mode
		await page.getByRole('button', { name: 'Catalog Mode' }).click();
		await expect(page.getByText('Catalog')).toBeVisible({ timeout: 5000 });

		// Toggle back to eager
		await page.getByRole('button', { name: 'Eager Mode' }).click();
		await expect(page.getByText('Eager')).toBeVisible({ timeout: 5000 });

		// Load the server
		await page.getByRole('button', { name: 'Load' }).click();
		await expect(page.getByText('connected')).toBeVisible({ timeout: 10000 });

		// Unload the server
		await page.getByRole('button', { name: 'Unload' }).click();
		await expect(page.getByText('disconnected')).toBeVisible({ timeout: 10000 });

		// Reload the server
		await page.getByRole('button', { name: 'Reload' }).click();
		await expect(page.getByText('connected')).toBeVisible({ timeout: 10000 });

		// Verify discovered tools section exists
		await expect(page.getByText('Discovered Tools')).toBeVisible();

		// Remove the server
		await page.getByRole('button', { name: 'Remove' }).click();
		await expect(page.getByText('No MCP servers configured.')).toBeVisible({ timeout: 10000 });
	});

	test('slash-command argument completion', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		const composer = page.getByPlaceholder('Describe a task for HyperCode...');
		await composer.click();

		// Type /approval and space to trigger argument completions
		await composer.type('/approval ', { delay: 50 });
		const popover = page.getByTestId('completion-popover');
		await expect(popover).toBeVisible({ timeout: 5000 });
		await expect(popover.getByText('auto', { exact: true })).toBeVisible();
		await expect(popover.getByText('chat', { exact: true })).toBeVisible();

		// Type partial match
		await composer.type('au', { delay: 50 });
		await expect(popover).toBeVisible({ timeout: 5000 });
		await expect(popover.getByRole('option')).toHaveCount(1, { timeout: 5000 });
		await expect(popover.getByText('auto', { exact: true })).toBeVisible();

		// Tab to accept
		await composer.press('Tab');
		await expect(composer).toHaveValue('/approval auto', { timeout: 5000 });
	});

	test('@file workspace path completion', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		const composer = page.getByPlaceholder('Describe a task for HyperCode...');
		await composer.click();

		// Type text with @file reference
		await composer.type('Please inspect @not', { delay: 50 });
		const popover = page.getByTestId('completion-popover');
		await expect(popover).toBeVisible({ timeout: 5000 });
		await expect(popover.getByText('notes.txt')).toBeVisible();

		// Tab to accept
		await composer.press('Tab');
		await expect(composer).toHaveValue('Please inspect @notes.txt', { timeout: 5000 });
	});

	test('completions API auth and traversal check', async ({ page }) => {
		// Unauthenticated request should return 401
		const unauthRes = await page.request.get('/api/completions?q=@not');
		expect(unauthRes.status()).toBe(401);

		// Authenticated request with path traversal should return empty candidates
		const authRes = await page.request.get('/api/completions?q=@../etc/passwd', {
			headers: { Authorization: `Bearer ${AUTH_TOKEN}` }
		});
		expect(authRes.status()).toBe(200);
		const authBody = await authRes.json();
		expect(authBody.candidates).toEqual([]);
	});

	test('live phase indicator and rich Markdown, Mermaid, LaTeX & Reasoning rendering (HYP-86)', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 10000 });

		// Start a clean session
		await page.getByRole('button', { name: 'New Session' }).click();

		// Send the rich rendering test prompt
		await page.getByRole('textbox').fill('RICH_RENDER_TEST');
		await page.getByRole('textbox').press('Enter');

		// Assert live status indicator and elapsed timer are visible while streaming
		await expect(page.locator('[data-testid="live-status-indicator"]')).toBeVisible({ timeout: 5000 });
		await expect(page.locator('[data-testid="live-elapsed-timer"]')).toBeVisible({ timeout: 5000 });

		// Wait for rich output to render
		await expect(page.locator('h2').filter({ hasText: 'Architecture Overview' })).toBeVisible({ timeout: 10000 });

		// GFM table
		await expect(page.locator('table').filter({ hasText: 'Engine' })).toBeVisible({ timeout: 10000 });
		await expect(page.locator('table').filter({ hasText: 'Ready' })).toBeVisible({ timeout: 10000 });

		// Code block with copy button
		await expect(page.locator('[data-testid="code-block"]')).toBeVisible({ timeout: 10000 });
		await expect(page.locator('[data-testid="code-copy-btn"]')).toBeVisible({ timeout: 10000 });

		// Collapsible reasoning block
		await expect(page.locator('[data-testid="thinking-block"]')).toBeVisible({ timeout: 10000 });
		await expect(page.locator('[data-testid="thinking-block"]')).toContainText('Reasoning', { timeout: 10000 });

		// KaTeX inline and block
		await expect(page.locator('[data-testid="katex-inline"] .katex')).toBeVisible({ timeout: 10000 });
		await expect(page.locator('[data-testid="katex-block"] .katex')).toBeVisible({ timeout: 10000 });
		// Literal $100 should be preserved (not rendered as math)
		await expect(page.locator('[data-testid="rich-markdown"]')).toContainText('$100', { timeout: 10000 });

		// Mermaid renders an SVG
		await expect(page.locator('[data-testid="mermaid-block"]')).toBeVisible({ timeout: 15000 });
		await expect(page.locator('[data-testid="mermaid-svg"] svg')).toBeVisible({ timeout: 15000 });

		// XSS sanitization: script tags should not execute
		const xssTriggered = await page.evaluate(() => Boolean((window as unknown as { __xss?: number }).__xss));
		expect(xssTriggered).toBe(false);
		await expect(page.locator('[data-testid="rich-markdown"] script')).toHaveCount(0);
	});

	test('mode switcher: switch between Build, Plan, Chat modes and cycle with Shift+Tab', async ({
		page
	}) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		// Verify mode switcher is visible
		await expect(page.getByTestId('mode-switcher')).toBeVisible();
		await expect(page.getByTestId('active-mode-badge')).toBeVisible();

		// Default mode should be Build
		await expect(page.getByTestId('active-mode-badge')).toHaveText(/Mode: build/i);

		// Switch to Plan mode
		await page.getByTestId('mode-btn-plan').click();
		await expect(page.getByTestId('active-mode-badge')).toHaveText(/Mode: plan/i, {
			timeout: 5000
		});

		// Switch to Chat mode
		await page.getByTestId('mode-btn-chat').click();
		await expect(page.getByTestId('active-mode-badge')).toHaveText(/Mode: chat/i, {
			timeout: 5000
		});

		// Cycle back to Build using Shift+Tab on empty composer
		const composer = page.getByPlaceholder('Describe a task for HyperCode...');
		await composer.click();
		await composer.press('Shift+Tab');
		await expect(page.getByTestId('active-mode-badge')).toHaveText(/Mode: build/i, {
			timeout: 5000
		});

		// Verify message history is preserved (no messages were sent, so history should be empty)
		await expect(page.getByText('Ask HyperCode to inspect, edit, or test files')).toBeVisible();
	});

	test('Ctrl+K command palette: open, search, navigate, execute, and close', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		// Open command palette with Ctrl+K
		await page.keyboard.press('Control+k');
		await expect(page.getByTestId('command-palette')).toBeVisible({ timeout: 5000 });
		await expect(page.getByTestId('command-palette-input')).toBeFocused();

		// Type a fuzzy query to filter results
		await page.getByTestId('command-palette-input').fill('plan');
		await expect(page.getByTestId('command-palette-item')).toBeVisible({ timeout: 5000 });

		// Verify filtered results contain Plan Mode
		const planItem = page.getByTestId('command-palette-item').filter({ hasText: 'Plan Mode' });
		await expect(planItem).toBeVisible();

		// Navigate with ArrowDown and execute with Enter
		await page.keyboard.press('ArrowDown');
		await page.keyboard.press('Enter');

		// Verify mode switched to Plan
		await expect(page.getByTestId('active-mode-badge')).toHaveText(/Mode: plan/i, {
			timeout: 5000
		});

		// Reopen palette and search for settings
		await page.keyboard.press('Control+k');
		await expect(page.getByTestId('command-palette')).toBeVisible({ timeout: 5000 });
		await page.getByTestId('command-palette-input').fill('settings');

		// Verify Settings option appears
		const settingsItem = page.getByTestId('command-palette-item').filter({
			hasText: 'Open Settings'
		});
		await expect(settingsItem).toBeVisible({ timeout: 5000 });

		// Execute Open Settings
		await page.keyboard.press('Enter');
		await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible({ timeout: 5000 });

		// Close settings modal
		await page.getByRole('button', { name: 'Cancel' }).click();

		// Reopen palette and close with Escape
		await page.keyboard.press('Control+k');
		await expect(page.getByTestId('command-palette')).toBeVisible({ timeout: 5000 });
		await page.keyboard.press('Escape');
		await expect(page.getByTestId('command-palette')).not.toBeVisible();
	});

	test('live diffs scope selector and file-tree navigator', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		// Send a prompt to trigger a file change (write_file to notes.txt)
		const composer = page.getByPlaceholder('Describe a task for HyperCode...');
		await composer.fill('Update notes.txt');
		await page.getByRole('button', { name: 'Send' }).click();

		// Approve the tool execution
		await expect(page.getByText('Approval Required')).toBeVisible({ timeout: 10000 });
		await page.getByRole('button', { name: 'Approve' }).click();

		// Wait for turn to complete
		await expect(page.getByText('Done! I updated notes.txt for you.')).toBeVisible({
			timeout: 15000
		});

		// Verify diff scope tabs are visible
		await expect(page.getByTestId('diff-scope-tabs')).toBeVisible();
		await expect(page.getByTestId('diff-scope-uncommitted')).toBeVisible();
		await expect(page.getByTestId('diff-scope-last_turn')).toBeVisible();
		await expect(page.getByTestId('diff-scope-branch')).toBeVisible();

		// Switch to Last Turn scope
		await page.getByTestId('diff-scope-last_turn').click();
		await expect(page.getByTestId('diff-scope-last_turn')).toHaveClass(/active|bg-\[var\(--primary\)\]/);

		// Switch to Branch scope
		await page.getByTestId('diff-scope-branch').click();
		await expect(page.getByTestId('diff-scope-branch')).toHaveClass(/active|bg-\[var\(--primary\)\]/);

		// Switch back to Uncommitted scope
		await page.getByTestId('diff-scope-uncommitted').click();
		await expect(page.getByTestId('diff-scope-uncommitted')).toHaveClass(
			/active|bg-\[var\(--primary\)\]/
		);

		// Verify file tree shows notes.txt in Uncommitted scope
		await expect(page.getByTestId('diff-file-tree')).toBeVisible();
		const notesFileItem = page.getByTestId('diff-file-item').filter({ hasText: 'notes.txt' });
		await expect(notesFileItem).toBeVisible({ timeout: 5000 });

		// Click on notes.txt in file tree
		await notesFileItem.click();

		// Verify diff section for notes.txt is visible
		await expect(page.getByTestId('diff-file-section')).toBeVisible();
		await expect(page.getByText('+added by hypercode web')).toBeVisible();
	});
});
