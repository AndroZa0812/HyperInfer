import { test, expect, type Page, type WebSocketRoute } from '@playwright/test';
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
	let actionBarReplyCount = 0;
	let daemon: ChildProcess;
	let tmpDir: string;
	let configDir: string;

	test.beforeEach(async ({ page }) => {
		// The e2e daemon has no persisted provider config, so the first-run
		// onboarding modal would cover every test. Dismiss it the way a user
		// does; the onboarding test clears this again.
		await page.addInitScript(() =>
			localStorage.setItem('hypercode_onboarding_dismissed', '1')
		);
		// This suite drives the REST/SSE path. A closed ACP socket keeps the
		// page on that path; the ACP path itself is covered by the ACP tests below.
		await page.routeWebSocket('**/api/acp', (ws) => {
			ws.close();
		});
	});

	test.beforeAll(async () => {
		test.setTimeout(120_000);
		// Create temporary git workspace for live diff verification
		tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hypercode-web-e2e-'));
		configDir = path.join(tmpDir, 'config');
		fs.mkdirSync(configDir, { recursive: true });
		fs.writeFileSync(path.join(tmpDir, 'notes.txt'), 'initial line\n');

		// HYP-94: deterministic verification gates
		const gatesDir = path.join(tmpDir, '.hypercode');
		fs.mkdirSync(gatesDir, { recursive: true });
		fs.writeFileSync(
			path.join(gatesDir, 'gates.toml'),
			'[[gates]]\nname = "echo-pass"\ncommand = "echo gate-ok"\n\n[[gates]]\nname = "check-fail"\ncommand = "echo gate-boom >&2; exit 1"\n'
		);

		// HYP-43: deterministic workflow definition
		const workflowsDir = path.join(gatesDir, 'workflows');
		fs.mkdirSync(workflowsDir, { recursive: true });
		fs.writeFileSync(
			path.join(workflowsDir, 'review.toml'),
			'name = "review"\ndescription = "Review a target file"\nprompt = "Please review {{file}} focusing on {{focus}}."\n\n[[params]]\nname = "file"\ndescription = "Path to file"\nrequired = true\n\n[[params]]\nname = "focus"\ndescription = "Review focus"\nrequired = false\ndefault = "correctness"\n'
		);

		execSync(
			'git init && git add notes.txt .hypercode && git -c user.name=E2E -c user.email=e2e@test commit -m init',
			{ cwd: tmpDir, stdio: 'ignore' }
		);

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

				// HYP-93: ActionBar test payload (do not increment callCount)
				if (body.includes('ACTIONBAR_TEST')) {
					actionBarReplyCount += 1;
					const actionBarPayload = `ActionBar reply #${actionBarReplyCount}`;

					if (isStream) {
						res.writeHead(200, {
							'Content-Type': 'text/event-stream',
							'Cache-Control': 'no-cache',
							Connection: 'keep-alive'
						});
						res.write(
							`data: ${JSON.stringify({
								id: `chatcmpl-actionbar-${actionBarReplyCount}`,
								object: 'chat.completion.chunk',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										delta: { role: 'assistant', content: actionBarPayload },
										finish_reason: 'stop'
									}
								]
							})}\n\n`
						);
						res.end('data: [DONE]\n\n');
					} else {
						res.setHeader('Content-Type', 'application/json');
						res.end(
							JSON.stringify({
								id: `chatcmpl-actionbar-${actionBarReplyCount}`,
								object: 'chat.completion',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										message: { role: 'assistant', content: actionBarPayload },
										finish_reason: 'stop'
									}
								]
							})
						);
					}
					return;
				}

				// HYP-94/HYP-43: deterministic responses for gate repair and workflow tests
				if (body.includes('gate-boom') || body.includes('Please review notes.txt')) {
					const content = 'Acknowledged repair/workflow turn.';
					if (isStream) {
						res.writeHead(200, {
							'Content-Type': 'text/event-stream',
							'Cache-Control': 'no-cache',
							Connection: 'keep-alive'
						});
						res.write(
							`data: ${JSON.stringify({
								id: 'chatcmpl-hyp94',
								object: 'chat.completion.chunk',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										delta: { role: 'assistant', content },
										finish_reason: 'stop'
									}
								]
							})}\n\n`
						);
						res.end('data: [DONE]\n\n');
					} else {
						res.setHeader('Content-Type', 'application/json');
						res.end(
							JSON.stringify({
								id: 'chatcmpl-hyp94',
								object: 'chat.completion',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										message: { role: 'assistant', content },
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

					// Parse messages to detect prompt-driven scenarios
					let parsedBody: any = null;
					try {
						parsedBody = JSON.parse(body);
					} catch {
						// ignore
					}
					const messages = parsedBody?.messages ?? [];
					let lastUserText = '';
					let lastUserIdx = -1;
					for (let i = 0; i < messages.length; i++) {
						if (messages[i].role === 'user') {
							lastUserIdx = i;
							const content = messages[i].content;
							if (typeof content === 'string') {
								lastUserText = content;
							} else if (Array.isArray(content)) {
								lastUserText = content
									.filter((p: any) => p.type === 'text')
									.map((p: any) => p.text)
									.join(' ');
							}
						}
					}
					const hasToolResults = lastUserIdx >= 0 && messages.slice(lastUserIdx + 1).some((m: any) => m.role === 'tool');

					// HYP-89: Tool Cards scenario
					if (lastUserText.includes('HYP89_TOOL_CARDS')) {
						if (!hasToolResults) {
							// Emit tool calls for 4 tools
							const tools = [
								{ name: 'read_file', args: { path: 'notes.txt' } },
								{ name: 'grep', args: { pattern: 'initial', path: '.' } },
								{ name: 'bash', args: { command: 'echo hyp89_ok' } },
								{ name: 'edit_file', args: { path: 'notes.txt', target: 'initial line', replacement: 'updated by hyp89' } }
							];
							let toolIdx = 0;
							for (const tool of tools) {
								res.write(
									`data: ${JSON.stringify({
										id: 'chatcmpl-hyp89',
										object: 'chat.completion.chunk',
										model: 'mock-coder',
										choices: [
											{
												index: 0,
												delta: {
													tool_calls: [
														{
															index: toolIdx,
															id: `call_hyp89_${toolIdx}`,
															type: 'function',
															function: { name: tool.name, arguments: JSON.stringify(tool.args) }
														}
													]
												},
												finish_reason: null
											}
										]
									})}\n\n`
								);
								toolIdx++;
							}
							res.write(
								`data: ${JSON.stringify({
									id: 'chatcmpl-hyp89',
									object: 'chat.completion.chunk',
									model: 'mock-coder',
									choices: [{ index: 0, delta: {}, finish_reason: 'tool_calls' }]
								})}\n\n`
							);
							res.end('data: [DONE]\n\n');
						} else {
							// Tool results received, emit final response
							res.write(
								`data: ${JSON.stringify({
									id: 'chatcmpl-hyp89-done',
									object: 'chat.completion.chunk',
									model: 'mock-coder',
									choices: [
										{
											index: 0,
											delta: { role: 'assistant', content: 'All HYP-89 tool cards rendered.' },
											finish_reason: 'stop'
										}
									]
								})}\n\n`
							);
							res.end('data: [DONE]\n\n');
						}
						return;
					}

					// HYP-89: Attachments scenario
					if (lastUserText.includes('HYP89_ATTACHMENTS')) {
						res.write(
							`data: ${JSON.stringify({
								id: 'chatcmpl-hyp89-attach',
								object: 'chat.completion.chunk',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										delta: { role: 'assistant', content: 'Received attached context and media.' },
										finish_reason: 'stop'
									}
								]
							})}\n\n`
						);
						res.end('data: [DONE]\n\n');
						return;
					}

					// HYP-89: Autoscroll scenario
					if (lastUserText.includes('HYP89_AUTOSCROLL')) {
						const lines = [];
						for (let i = 1; i <= 60; i++) {
							lines.push(`Autoscroll line ${i}...`);
						}
						res.write(
							`data: ${JSON.stringify({
								id: 'chatcmpl-hyp89-scroll',
								object: 'chat.completion.chunk',
								model: 'mock-coder',
								choices: [
									{
										index: 0,
										delta: { role: 'assistant', content: lines.join('\n\n') },
										finish_reason: 'stop'
									}
								]
							})}\n\n`
						);
						res.end('data: [DONE]\n\n');
						return;
					}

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
		await expect(page.getByText('+added by hypercode web').first()).toBeVisible();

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
		await expect(page.getByText('Configured (file)')).toBeVisible();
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
		await expect(page.getByRole('option', { name: /mock-coder/ })).toBeVisible();
		await expect(page.getByRole('option', { name: /mock-architect/ })).toBeVisible();

		// Switch to mock-architect
		await page.getByRole('option', { name: /mock-coder/ }).click();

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
		await page.getByRole('button', { name: 'Add', exact: true }).click();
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

	test('renders rich tool-call cards: inline diff, collapsible read/grep chips, and bash terminal card with exit badge & copy', async ({
		page
	}) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Switch to auto-approve so tool calls execute without manual approval
		await page.getByRole('button', { name: 'New Session' }).click();
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('/approval auto');
		await page.getByRole('button', { name: 'Send' }).click();
		await expect(page.getByText('Approval mode set to: auto')).toBeVisible({ timeout: 10000 });

		// Trigger the HYP-89 tool cards scenario
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('HYP89_TOOL_CARDS');
		await page.getByRole('button', { name: 'Send' }).click();

		// Wait for the final assistant message
		await expect(page.getByText('All HYP-89 tool cards rendered.')).toBeVisible({ timeout: 30000 });

		// Verify read_file and grep rendered as collapsible context chips
		const contextChips = page.getByTestId('tool-context-chip');
		const chipCount = await contextChips.count();
		expect(chipCount).toBeGreaterThanOrEqual(2);
		await expect(contextChips.first()).toContainText('read_file');
		await expect(contextChips.nth(1)).toContainText('grep');

		// Verify chip previews are hidden until expanded
		await expect(page.getByTestId('tool-chip-preview')).toHaveCount(0);
		await contextChips.first().click();
		await expect(page.getByTestId('tool-chip-preview').first()).toBeVisible();

		// Verify bash rendered as terminal card with exit badge and copy button
		const terminalCard = page.getByTestId('tool-terminal-card').first();
		await expect(terminalCard).toBeVisible();
		await expect(terminalCard).toContainText('echo hyp89_ok');

		const exitBadge = page.getByTestId('exit-code-badge').first();
		await expect(exitBadge).toBeVisible();
		await expect(exitBadge).toContainText('exit 0');

		// Click copy button and verify feedback
		await page.getByTestId('copy-command-btn').first().click();
		await expect(page.getByTestId('copy-command-btn').first()).toContainText('Copied');

		// Verify edit_file rendered as inline diff card
		const diffCard = page.getByTestId('tool-diff-card').first();
		await expect(diffCard).toBeVisible();
		await expect(diffCard).toContainText('updated by hyp89');
	});

	test('composer supports @file mention chips and image attachment previews with validation', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Start a new session
		await page.getByRole('button', { name: 'New Session' }).click();

		// Type @ to trigger file mention palette
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('@notes');
		await expect(page.getByTestId('file-mention-palette')).toBeVisible({ timeout: 5000 });

		// Select notes.txt from the palette
		await page.getByTestId('file-mention-palette').getByText('notes.txt').click();

		// Verify file chip appears in composer
		await expect(page.getByTestId('file-chip')).toBeVisible();
		await expect(page.getByTestId('file-chip')).toContainText('@notes.txt');

		// Upload a valid image
		const pngBuffer = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==', 'base64');
		await page.locator('input[type="file"]').setInputFiles({
			name: 'shot.png',
			mimeType: 'image/png',
			buffer: pngBuffer
		});

		// Verify image chip with preview appears
		await expect(page.getByTestId('image-chip')).toBeVisible({ timeout: 5000 });
		await expect(page.getByTestId('image-chip').locator('img')).toBeVisible();

		// Upload an invalid image type
		await page.locator('input[type="file"]').setInputFiles({
			name: 'bad.svg',
			mimeType: 'image/svg+xml',
			buffer: Buffer.from('<svg></svg>')
		});

		// Verify validation error appears
		await expect(page.getByTestId('attachment-error')).toBeVisible({ timeout: 5000 });

		// Send a message with the attachments
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('HYP89_ATTACHMENTS');
		await page.getByRole('button', { name: 'Send' }).click();

		// Verify the agent received the context
		await expect(page.getByText('Received attached context and media.')).toBeVisible({ timeout: 15000 });

		// Verify chips are cleared after send
		await expect(page.getByTestId('file-chip')).not.toBeVisible();
		await expect(page.getByTestId('image-chip')).not.toBeVisible();
	});

	test('sticky autoscroll pauses on scroll up and Jump to latest pill re-engages bottom lock', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Start a new session
		await page.getByRole('button', { name: 'New Session' }).click();

		// Trigger the autoscroll scenario (40 streaming lines)
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('HYP89_AUTOSCROLL');
		await page.getByRole('button', { name: 'Send' }).click();

		// Wait for the last line to appear
		await expect(page.getByText('Autoscroll line 60')).toBeVisible({ timeout: 30000 });

		// Jump to latest pill should be hidden while at bottom
		await expect(page.getByTestId('jump-to-latest')).not.toBeVisible();

		// Scroll to top to pause autoscroll
		await page.getByTestId('chat-transcript').evaluate((el) => {
			el.scrollTop = 0;
			el.dispatchEvent(new Event('scroll'));
		});

		// Jump to latest pill should appear
		await expect(page.getByTestId('jump-to-latest')).toBeVisible({ timeout: 5000 });
		await expect(page.getByTestId('jump-to-latest')).toContainText('Jump to latest');

		// Click the pill to re-engage bottom lock
		await page.getByTestId('jump-to-latest').click();

		// Pill should disappear after scrolling to bottom
		await expect(page.getByTestId('jump-to-latest')).not.toBeVisible({ timeout: 5000 });
	});

	test('date-grouped searchable session history sidebar', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Create multiple sessions with different timestamps
		const now = Date.now();
		const today = new Date(now);
		const yesterday = new Date(now - 86400000);
		const threeDaysAgo = new Date(now - 3 * 86400000);
		const twentyDaysAgo = new Date(now - 20 * 86400000);

		const sessions = [
			{ id: 'sess-today', title: 'Today Session', created_at: today.toISOString(), message_count: 5, running: false },
			{ id: 'sess-yesterday', title: 'Yesterday Session', created_at: yesterday.toISOString(), message_count: 3, running: false },
			{ id: 'sess-3days', title: 'Three Days Ago', created_at: threeDaysAgo.toISOString(), message_count: 8, running: false },
			{ id: 'sess-20days', title: 'Old Session', created_at: twentyDaysAgo.toISOString(), message_count: 12, running: false }
		];

		// Mock the sessions endpoint
		await page.route('http://localhost:3219/api/sessions', (route) => {
			route.fulfill({
				status: 200,
				body: JSON.stringify(sessions),
				headers: { 'Content-Type': 'application/json' }
			});
		});

		// Reload to pick up mocked sessions
		await page.reload();
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Verify all 4 group headings appear
		await expect(page.getByTestId('session-group-heading').filter({ hasText: 'Today' })).toBeVisible();
		await expect(page.getByTestId('session-group-heading').filter({ hasText: 'Yesterday' })).toBeVisible();
		await expect(page.getByTestId('session-group-heading').filter({ hasText: 'Last 7 days' })).toBeVisible();
		await expect(page.getByTestId('session-group-heading').filter({ hasText: 'Older' })).toBeVisible();

		// Verify all 4 sessions are visible
		await expect(page.getByTestId('session-item').filter({ hasText: 'Today Session' })).toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Yesterday Session' })).toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Three Days Ago' })).toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Old Session' })).toBeVisible();

		// Search for "Today" - should filter to only Today Session
		await page.getByTestId('session-search-input').fill('Today');
		await expect(page.getByTestId('session-item').filter({ hasText: 'Today Session' })).toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Yesterday Session' })).not.toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Three Days Ago' })).not.toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Old Session' })).not.toBeVisible();

		// Clear search - all should be visible again
		await page.getByTestId('session-search-input').fill('');
		await expect(page.getByTestId('session-item').filter({ hasText: 'Today Session' })).toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Yesterday Session' })).toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Three Days Ago' })).toBeVisible();
		await expect(page.getByTestId('session-item').filter({ hasText: 'Old Session' })).toBeVisible();
	});

	test('first-run 3-choice onboarding modal with local runtime auto-probe', async ({ page }) => {
		// Mock the onboarding probe to return no configured provider and a reachable local runtime
		await page.route('http://localhost:3219/api/onboarding/probe', (route) => {
			route.fulfill({
				status: 200,
				body: JSON.stringify({
					runtimes: [
						{
							name: 'llama-server',
							kind: 'llama',
							base_url: 'http://127.0.0.1:9931',
							reachable: true,
							models: ['local-coder-27b'],
							latency_ms: 45
						}
					],
					any_provider_configured: false
				}),
				headers: { 'Content-Type': 'application/json' }
			});
		});

		await page.addInitScript(() => localStorage.removeItem('hypercode_onboarding_dismissed'));
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Verify onboarding modal opens
		await expect(page.getByTestId('onboarding-modal')).toBeVisible({ timeout: 10000 });

		// Verify all 3 choices are present
		await expect(page.getByTestId('onboarding-choice-local')).toBeVisible();
		await expect(page.getByTestId('onboarding-choice-cloud')).toBeVisible();
		await expect(page.getByTestId('onboarding-choice-gateway')).toBeVisible();

		// Verify the probed runtime is shown
		await expect(page.getByText('llama-server')).toBeVisible();
		await expect(page.getByText('http://127.0.0.1:9931')).toBeVisible();
		await expect(page.getByText('local-coder-27b')).toBeVisible();

		// Dismiss the modal
		await page.getByTestId('onboarding-dismiss').click();
		await expect(page.getByTestId('onboarding-modal')).not.toBeVisible();
	});

	test('HYP-93/HYP-39: per-message ActionBar (Copy, Edit & Resend, Regenerate, Fork) and < 1 / 2 > branch switcher', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible();

		// Start a new session
		await page.getByRole('button', { name: 'New Session' }).click();

		// Send initial prompt
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('ACTIONBAR_TEST initial prompt');
		await page.getByRole('button', { name: 'Send' }).click();

		// Wait for first reply
		await expect(page.getByText('ActionBar reply #1')).toBeVisible({ timeout: 15000 });

		// Copy: click copy button on assistant message
		await page.getByTestId('action-copy').first().click();
		await expect(page.getByText('Copied')).toBeVisible({ timeout: 5000 });

		// Regenerate: click regenerate on assistant message
		await page.getByTestId('action-regenerate').first().click();

		// Wait for second reply
		await expect(page.getByText('ActionBar reply #2')).toBeVisible({ timeout: 15000 });

		// Verify branch switcher is visible and shows 2 / 2
		await expect(page.getByTestId('branch-switcher')).toBeVisible({ timeout: 5000 });
		await expect(page.getByTestId('branch-counter')).toHaveText('2 / 2');

		// Switch to branch 1
		await page.getByTestId('branch-prev').click();
		await expect(page.getByTestId('branch-counter')).toHaveText('1 / 2');
		await expect(page.getByText('ActionBar reply #1')).toBeVisible();

		// Switch back to branch 2
		await page.getByTestId('branch-next').click();
		await expect(page.getByTestId('branch-counter')).toHaveText('2 / 2');
		await expect(page.getByText('ActionBar reply #2')).toBeVisible();

		// Edit & Resend: click edit on user message
		await page.getByTestId('action-edit').first().click();
		await page.getByTestId('edit-message-input').fill('ACTIONBAR_TEST edited prompt');
		await page.getByTestId('edit-message-submit').click();

		// Wait for new reply (should be #3)
		await expect(page.getByText('ActionBar reply #3')).toBeVisible({ timeout: 15000 });

		// Verify branch counter on user message shows 2 / 2
		await expect(page.getByTestId('branch-counter')).toHaveText('2 / 2');

		// Switch back to branch 1 and verify original prompt is restored
		await page.getByTestId('branch-prev').click();
		await expect(page.getByTestId('branch-counter')).toHaveText('1 / 2');
		await expect(page.getByText('ACTIONBAR_TEST initial prompt')).toBeVisible();

		// Fork: click fork on assistant message
		await page.getByTestId('action-fork').first().click();

		// Verify forked session appears in sidebar with (fork) in title
		await expect(page.getByText('(fork)')).toBeVisible({ timeout: 5000 });
	});

	test('worktree toggle creates isolated session with Accept and Discard controls', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		// Open worktree toggle and create a new session
		await page.getByTestId('worktree-toggle').click();
		await page.getByText('+ New Session').click();

		// Worktree bar should be visible with Accept and Discard buttons
		await expect(page.getByTestId('worktree-bar')).toBeVisible({ timeout: 10000 });
		await expect(page.getByTestId('worktree-accept-btn')).toBeVisible();
		await expect(page.getByTestId('worktree-discard-btn')).toBeVisible();

		// Discard the worktree session
		await page.getByTestId('worktree-discard-btn').click();
		await expect(page.getByTestId('worktree-bar')).not.toBeVisible({ timeout: 10000 });
		await expect(page.getByTestId('worktree-notice')).toBeVisible({ timeout: 10000 });

		// Create another worktree session and accept it
		await page.getByTestId('worktree-toggle').click();
		await page.getByText('+ New Session').click();
		await expect(page.getByTestId('worktree-bar')).toBeVisible({ timeout: 10000 });
		await page.getByTestId('worktree-accept-btn').click();
		await expect(page.getByTestId('worktree-bar')).not.toBeVisible({ timeout: 10000 });
		await expect(page.getByTestId('worktree-notice')).toBeVisible({ timeout: 10000 });
	});

	test('verification gate badges and Launch Repair Turn', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		// Run verification gates
		await page.getByTestId('run-verify-btn').click();

		// Wait for gate badges to render
		const gateBadges = page.getByTestId('gate-badge');
		await expect(gateBadges).toHaveCount(2, { timeout: 15000 });

		// Verify echo-pass gate shows PASS
		const passBadge = gateBadges.filter({ hasText: 'echo-pass' });
		await expect(passBadge).toContainText('PASS');

		// Verify check-fail gate shows FAIL
		const failBadge = gateBadges.filter({ hasText: 'check-fail' });
		await expect(failBadge).toContainText('FAIL');

		// Launch repair turn for the failed gate
		await expect(page.getByTestId('launch-repair-btn')).toBeVisible();
		await page.getByTestId('launch-repair-btn').click();

		// Verify repair turn is sent and receives mock response
		await expect(page.getByText('Acknowledged repair/workflow turn.')).toBeVisible({ timeout: 15000 });
	});

	test('workflows panel renders parameter form and submits rendered prompt', async ({ page }) => {
		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 15000 });

		// Open workflows panel
		await page.getByTestId('workflows-btn').click();
		await expect(page.getByTestId('workflows-modal')).toBeVisible({ timeout: 10000 });
		await expect(page.getByTestId('workflow-item-review')).toBeVisible();

		// Fill in the file parameter
		await page.getByTestId('workflow-param-file').fill('notes.txt');

		// Run the workflow
		await page.getByTestId('workflow-run-btn').click();

		// Verify the rendered prompt appears in chat transcript
		await expect(page.getByText('Please review notes.txt focusing on correctness.')).toBeVisible({
			timeout: 15000
		});
	});

	// --- ACP transport (HYP-132) -------------------------------------------------
	// These tests script the ACP socket. The last registered route wins, so the
	// closed-socket stub from beforeEach is overridden here.

	function acpScript(
		ws: WebSocketRoute,
		onMsg: (msg: any, ws: WebSocketRoute) => void,
		onInit?: () => void
	) {
		ws.onMessage((frame) => {
			const msg = JSON.parse(frame.toString());
			if (msg.method === 'initialize') {
				ws.send(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: 1 } }));
				onInit?.();
				return;
			}
			onMsg(msg, ws);
		});
	}

	// The page connects asynchronously after auth: wait until the socket has
	// completed initialize before driving ACP-specific UI.
	async function waitForAcp(page: Page, isInitialized: () => boolean) {
		await expect.poll(isInitialized, { timeout: 5000 }).toBe(true);
	}

	test('ACP (HYP-132): streams the reply over a live socket', async ({ page }) => {
		// Page load and turns are slow when the machine is loaded.
		test.setTimeout(60_000);
		let prompted = false;
		let initialized = false;
		await page.routeWebSocket('**/api/acp', (ws) => {
			acpScript(
				ws,
				(msg, sock) => {
				if (msg.method !== 'session/prompt') return;
				prompted = true;
				const sessionId = msg.params.sessionId;
				const chunk = (text: string) =>
					sock.send(
						JSON.stringify({
							jsonrpc: '2.0',
							method: 'session/update',
							params: {
								sessionId,
								update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text } }
							}
						})
					);
				chunk('Hello ');
				chunk('world!');
				sock.send(
					JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { stopReason: 'end_turn' } })
				);
				},
				() => {
					initialized = true;
				}
			);
		});

		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 20000 });
		await waitForAcp(page, () => initialized);
		await page.getByRole('button', { name: 'New Session', exact: true }).click();
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Say hello');
		await page.getByRole('button', { name: 'Send', exact: true }).click();

		await expect(page.getByText('Hello world!')).toBeVisible({ timeout: 5000 });
		// Exactly one message: an extension duplicate would append a second.
		await expect(page.getByText('Hello world!')).toHaveCount(1);
		expect(prompted).toBe(true);
		// Send only renders when the turn is no longer streaming.
		await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible();
	});

	test('ACP (HYP-132): permission prompt is answered with its request id', async ({ page }) => {
		// Page load and turns are slow when the machine is loaded.
		test.setTimeout(60_000);
		const permissionId = 4242;
		let permissionReply: any = null;
		let promptId: number | null = null;
		let initialized = false;
		await page.routeWebSocket('**/api/acp', (ws) => {
			acpScript(
				ws,
				(msg, sock) => {
				if (msg.method === 'session/prompt') {
					promptId = msg.id;
					sock.send(
						JSON.stringify({
							jsonrpc: '2.0',
							id: permissionId,
							method: 'session/request_permission',
							params: {
								sessionId: msg.params.sessionId,
								toolCall: { toolCallId: 'call-1', title: 'write_file(notes.txt)' },
								options: [
									{ optionId: 'allow', name: 'Allow', kind: 'allow_once' },
									{ optionId: 'reject', name: 'Reject', kind: 'reject_once' }
								]
							}
						})
					);
				} else if (msg.id === permissionId) {
					permissionReply = msg;
					sock.send(
						JSON.stringify({ jsonrpc: '2.0', id: promptId, result: { stopReason: 'end_turn' } })
					);
				}
				},
				() => {
					initialized = true;
				}
			);
		});

		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 20000 });
		await waitForAcp(page, () => initialized);
		await page.getByRole('button', { name: 'New Session', exact: true }).click();
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Write a file');
		await page.getByRole('button', { name: 'Send', exact: true }).click();

		await expect(page.getByRole('button', { name: 'Approve' })).toBeVisible({ timeout: 5000 });
		await page.getByRole('button', { name: 'Approve' }).click();

		await expect.poll(() => permissionReply, { timeout: 5000 }).not.toBeNull();
		expect(permissionReply.jsonrpc).toBe('2.0');
		expect(permissionReply.id).toBe(permissionId);
		expect(permissionReply.result.outcome).toEqual({ outcome: 'selected', optionId: 'allow' });
	});

	test('ACP (HYP-132): cancel sends session/cancel for the active session', async ({ page }) => {
		// Page load and turns are slow when the machine is loaded.
		test.setTimeout(60_000);
		let cancelMsg: any = null;
		let promptSessionId: string | null = null;
		let initialized = false;
		await page.routeWebSocket('**/api/acp', (ws) => {
			acpScript(
				ws,
				(msg, sock) => {
				if (msg.method === 'session/prompt') {
					promptSessionId = msg.params.sessionId;
					sock.send(
						JSON.stringify({
							jsonrpc: '2.0',
							method: 'session/update',
							params: {
								sessionId: msg.params.sessionId,
								update: {
									sessionUpdate: 'agent_message_chunk',
									content: { type: 'text', text: 'Working...' }
								}
							}
						})
					);
					// Deliberately never resolve: the turn stays in flight.
				} else if (msg.method === 'session/cancel') {
					cancelMsg = msg;
				}
				},
				() => {
					initialized = true;
				}
			);
		});

		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 20000 });
		await waitForAcp(page, () => initialized);
		await page.getByRole('button', { name: 'New Session', exact: true }).click();
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Do something slow');
		await page.getByRole('button', { name: 'Send', exact: true }).click();

		await expect(page.getByText('Working...')).toBeVisible({ timeout: 5000 });
		await page.getByRole('button', { name: 'Cancel', exact: true }).click();

		await expect.poll(() => cancelMsg, { timeout: 5000 }).not.toBeNull();
		expect(cancelMsg.method).toBe('session/cancel');
		expect(cancelMsg.params.sessionId).toBe(promptSessionId);
	});

	test('ACP (HYP-132): a dropped socket surfaces the REST fallback banner', async ({ page }) => {
		// Page load and turns are slow when the machine is loaded.
		test.setTimeout(60_000);
		const sessionGetUrls: string[] = [];
		await page.route('**/api/sessions/*', (route) => {
			sessionGetUrls.push(route.request().url());
			return route.continue();
		});
		const sockets: WebSocketRoute[] = [];
		let initialized = false;
		let promptSessionId: string | null = null;
		await page.routeWebSocket('**/api/acp', (ws) => {
			sockets.push(ws);
			acpScript(
				ws,
				(msg) => {
					// Keep the turn in flight: the socket drops underneath it.
					if (msg.method === 'session/prompt') promptSessionId = msg.params.sessionId;
				},
				() => {
					initialized = true;
				}
			);
		});

		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 20000 });
		await waitForAcp(page, () => initialized);
		await page.getByRole('button', { name: 'New Session', exact: true }).click();
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Do something slow');
		await page.getByRole('button', { name: 'Send', exact: true }).click();
		await expect(page.getByRole('button', { name: 'Cancel', exact: true })).toBeVisible({
			timeout: 5000
		});

		const getsBeforeDrop = sessionGetUrls.length;
		sockets[0]?.close();
		await expect(page.getByTestId('acp-reconnecting')).toBeVisible({ timeout: 5000 });
		await expect(page.getByTestId('acp-reconnecting')).toContainText('REST');
		// The dropped turn recovers the server transcript after it stops
		// streaming (the onClose resync alone is skipped while streaming).
		await expect.poll(() => sessionGetUrls.length, { timeout: 5000 }).toBeGreaterThan(getsBeforeDrop);
		// ...and it is the dropped turn's own session that gets recovered.
		expect(sessionGetUrls.at(-1)).toContain(promptSessionId);
	});

	test('ACP (HYP-133): extension updates render and foreign sessions are ignored', async ({ page }) => {
		test.setTimeout(60_000);
		let initialized = false;
		let initializeParams: any = null;
		await page.routeWebSocket('**/api/acp', (ws) => {
			ws.onMessage((frame) => {
				const msg = JSON.parse(frame.toString());
				if (msg.method === 'initialize') {
					initializeParams = msg.params;
					ws.send(
						JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: 1 } })
					);
					initialized = true;
					return;
				}
				if (msg.method !== 'session/prompt') return;
				const extension = (sessionId: string, event: any) =>
					ws.send(
						JSON.stringify({
							jsonrpc: '2.0',
							method: '_hypercode/update',
							params: { sessionId, event }
						})
					);
				extension(msg.params.sessionId, {
					type: 'subagent_update',
					id: 'sa-1',
					role: 'researcher',
					status: 'started',
					summary: 'reading notes.txt'
				});
				// A background session's update must never reach the active view.
				extension('not-the-active-one', {
					type: 'subagent_update',
					id: 'sa-2',
					role: 'intruder',
					status: 'started',
					summary: 'must-not-appear'
				});
				// Standard session/update frames carry a session id too.
				const chunk = (sessionId: string, text: string) =>
					ws.send(
						JSON.stringify({
							jsonrpc: '2.0',
							method: 'session/update',
							params: {
								sessionId,
								update: {
									sessionUpdate: 'agent_message_chunk',
									content: { type: 'text', text }
								}
							}
						})
					);
				chunk('not-the-active-one', 'foreign-delta');
				chunk(msg.params.sessionId, 'own-delta');
				ws.send(
					JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { stopReason: 'end_turn' } })
				);
			});
		});

		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 20000 });
		await waitForAcp(page, () => initialized);
		expect(initializeParams?.clientCapabilities?._meta?.hypercode?.extensions).toContain(
			'_hypercode/update'
		);

		await page.getByRole('button', { name: 'New Session', exact: true }).click();
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Check extensions');
		await page.getByRole('button', { name: 'Send', exact: true }).click();

		await page.getByRole('button', { name: /^Subagents/ }).click();
		await expect(page.getByText('reading notes.txt')).toBeVisible({ timeout: 5000 });
		await expect(page.getByText('reading notes.txt')).toHaveCount(1);
		await expect(page.getByText('must-not-appear')).not.toBeVisible();
		await expect(page.getByText('own-delta')).toBeVisible();
		await expect(page.getByText('foreign-delta')).not.toBeVisible();
	});

	test('ACP (HYP-141): the permission reply uses the offered option id', async ({ page }) => {
		// Page load and turns are slow when the machine is loaded.
		test.setTimeout(60_000);
		let initialized = false;
		let permissionReply: any = null;
		let denyReply: any = null;
		let promptId: number | null = null;
		let promptCount = 0;
		await page.routeWebSocket('**/api/acp', (ws) => {
			ws.onMessage((frame) => {
				const msg = JSON.parse(frame.toString());
				if (msg.method === 'initialize') {
					ws.send(
						JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: 1 } })
					);
					initialized = true;
					return;
				}
				if (msg.method === 'session/prompt') {
					promptId = msg.id;
					promptCount++;
					ws.send(
						JSON.stringify({
							jsonrpc: '2.0',
							id: promptCount === 1 ? 888 : 889,
							method: 'session/request_permission',
							params: {
								sessionId: msg.params.sessionId,
								toolCall: { toolCallId: 'tc-2', title: 'write_file(notes.txt)' },
								options:
									promptCount === 1
										? // Deliberately not the literal allow/reject ids,
											// with the always-kind listed first: the
											// one-shot kind must win by kind, not order.
											[
												{ optionId: 'allow_always', name: 'Always allow', kind: 'allow_always' },
												{ optionId: 'allow_once', name: 'Allow once', kind: 'allow_once' },
												{ optionId: 'reject_once', name: 'Reject', kind: 'reject_once' }
											]
										: // No reject-kind option at all: a Deny must never
											// be answered with an allow option.
											[
												{ optionId: 'allow_once', name: 'Allow once', kind: 'allow_once' },
												{ optionId: 'mystery', name: 'Custom', kind: 'custom' }
											]
							}
						})
					);
				} else if (msg.id === 888) {
					permissionReply = msg;
					ws.send(
						JSON.stringify({ jsonrpc: '2.0', id: promptId, result: { stopReason: 'end_turn' } })
					);
				} else if (msg.id === 889) {
					denyReply = msg;
					ws.send(
						JSON.stringify({ jsonrpc: '2.0', id: promptId, result: { stopReason: 'end_turn' } })
					);
				}
			});
		});

		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 20000 });
		await waitForAcp(page, () => initialized);
		await page.getByRole('button', { name: 'New Session', exact: true }).click();
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Write a file');
		await page.getByRole('button', { name: 'Send', exact: true }).click();

		await expect(page.getByRole('button', { name: 'Approve' })).toBeVisible({ timeout: 5000 });
		await page.getByRole('button', { name: 'Approve' }).click();

		await expect.poll(() => permissionReply, { timeout: 5000 }).not.toBeNull();
		expect(permissionReply.result.outcome).toEqual({
			outcome: 'selected',
			optionId: 'allow_once'
		});

		// Second turn: a Deny with no reject-kind option offered must fail
		// closed, never pick one of the allow options.
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Write another file');
		await page.getByRole('button', { name: 'Send', exact: true }).click();
		await expect(page.getByRole('button', { name: 'Approve' })).toBeVisible({ timeout: 5000 });
		await page.getByRole('button', { name: 'Deny' }).click();
		await expect.poll(() => denyReply, { timeout: 5000 }).not.toBeNull();
		expect(denyReply.result.outcome.optionId).toBe('reject');
	});

	test('ACP (HYP-133): a server-resolved approval clears its ACP card', async ({ page }) => {
		test.setTimeout(60_000);
		let initialized = false;
		let promptId: number | null = null;
		const controls: { resolveApproval?: () => void; finishPrompt?: () => void } = {};
		await page.routeWebSocket('**/api/acp', (ws) => {
			ws.onMessage((frame) => {
				const msg = JSON.parse(frame.toString());
				if (msg.method === 'initialize') {
					ws.send(
						JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: 1 } })
					);
					initialized = true;
					return;
				}
				if (msg.method !== 'session/prompt') return;
				promptId = msg.id;
				const sessionId = msg.params.sessionId;
				ws.send(
					JSON.stringify({
						jsonrpc: '2.0',
						id: 777,
						method: 'session/request_permission',
						params: {
							sessionId,
							toolCall: { toolCallId: 'tc-1', title: 'write_file(notes.txt)' },
							options: [
								{ optionId: 'allow', name: 'Allow', kind: 'allow_once' },
								{ optionId: 'reject', name: 'Reject', kind: 'reject_once' }
							]
						}
					})
				);
				controls.resolveApproval = () =>
					ws.send(
						JSON.stringify({
							jsonrpc: '2.0',
							method: '_hypercode/update',
							params: {
								sessionId,
								// The server-side resolution carries the tool-call id.
								event: {
									type: 'tool_approval_resolved',
									approval_id: 'tc-1',
									tool_name: 'write_file',
									approved: true,
									reason: 'auto-approved'
								}
							}
						})
					);
				controls.finishPrompt = () =>
					ws.send(
						JSON.stringify({
							jsonrpc: '2.0',
							id: promptId,
							result: { stopReason: 'end_turn' }
						})
					);
			});
		});

		await page.goto(`/?token=${AUTH_TOKEN}`);
		await expect(page.getByText('Interactive Agent')).toBeVisible({ timeout: 20000 });
		await waitForAcp(page, () => initialized);
		await page.getByRole('button', { name: 'New Session', exact: true }).click();
		await page.getByPlaceholder('Describe a task for HyperCode...').fill('Write a file');
		await page.getByRole('button', { name: 'Send', exact: true }).click();

		await expect(page.getByRole('button', { name: 'Approve' })).toBeVisible({ timeout: 5000 });
		controls.resolveApproval?.();
		// Cleared while the turn is still open: not the send's finalize cleanup.
		await expect(page.getByRole('button', { name: 'Approve' })).not.toBeVisible({ timeout: 5000 });
		controls.finishPrompt?.();
		await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeVisible();
	});
});
