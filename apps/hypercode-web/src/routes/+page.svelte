<script lang="ts">
	import { onMount } from 'svelte';
	import { webApi } from '#lib/api';
	import type {
		AgentUiMode,
		CompletionCandidate,
		DiscoveredModelInfo,
		DiffScope,
		GitDiffResponse,
		McpServerView,
		McpToolInfo,
		PendingApprovalInfo,
		ScopedDiffResponse,
		SessionDetail,
		SessionSummary,
		SlashCommandInfo,
		SubagentStatusEntry,
		WebChatMessage,
		WebInfo,
		WebToolExecution
	} from '#lib/types';
	import Button from '@hyperinfer/ui/Button.svelte';
	import Card from '@hyperinfer/ui/Card.svelte';
	import Input from '@hyperinfer/ui/Input.svelte';
	import Badge from '@hyperinfer/ui/Badge.svelte';
	import SettingsModal from '#lib/SettingsModal.svelte';
	import ModelSelector from '#lib/ModelSelector.svelte';
	import McpPanel from '#lib/McpPanel.svelte';
	import GatewayModal from '#lib/GatewayModal.svelte';
	import RichMarkdown from '#lib/RichMarkdown.svelte';
	import CommandPalette from '#lib/CommandPalette.svelte';
	import type { GatewayStatus } from '#lib/types';

	let theme = $state<'light' | 'dark'>('dark');
	let authenticated = $state(false);
	let checkingAuth = $state(true);
	let tokenInput = $state('');
	let authError = $state('');
	let authenticating = $state(false);

	let info = $state<WebInfo | null>(null);
	let sessions = $state<SessionSummary[]>([]);
	let activeSessionId = $state<string | null>(null);
	let models = $state<DiscoveredModelInfo[]>([]);
	let activeModel = $state('');
	let modelsLoading = $state(false);
	let modelSwitching = $state(false);
	let messages = $state<WebChatMessage[]>([]);
	let commandLogs = $state<WebToolExecution[]>([]);
	let subagents = $state<SubagentStatusEntry[]>([]);
	let pendingApprovals = $state<PendingApprovalInfo[]>([]);

	let promptText = $state('');
	let streaming = $state(false);
	let streamingDelta = $state('');
	let currentStep = $state(0);
	let lastUsage = $state<{ input: number; output: number; steps: number } | null>(null);
	let streamError = $state('');

	// Live activity indicators
	let activePhase = $state<string>('idle');
	let activePhaseLabel = $state<string>('');
	let phaseStartedAt = $state<number>(0);
	let elapsedSeconds = $state<number>(0);
	let activeToolRun = $state<{ tool_name: string; target: string } | null>(null);

	$effect(() => {
		if (!streaming || phaseStartedAt === 0) {
			return;
		}
		const interval = setInterval(() => {
			elapsedSeconds = Math.max(0, (Date.now() - phaseStartedAt) / 1000);
		}, 100);
		return () => clearInterval(interval);
	});

	function formatElapsed(sec: number): string {
		if (sec >= 60) {
			const m = Math.floor(sec / 60);
			const s = Math.floor(sec % 60);
			return `${m}m ${String(s).padStart(2, '0')}s`;
		}
		return `${sec.toFixed(1)}s`;
	}

	// Slash command palette state
	let slashCommands = $state<SlashCommandInfo[]>([]);
	let paletteDismissed = $state(false);
	let paletteSelectedIndex = $state(0);

	// Server-backed completions (slash command args, @file refs)
	let completionCandidates = $state<CompletionCandidate[]>([]);
	let completionSelectedIndex = $state(0);
	let completionDismissed = $state(false);
	let completionReqId = 0;
	let completionTimer: ReturnType<typeof setTimeout> | null = null;
	let completionSourceText = '';
	let completionSourceCursor: number | null = null;
	let composerEl = $state<HTMLTextAreaElement | null>(null);

	// Live session settings (updated by /model, /approval, /compact commands)
	let activeApprovalMode = $state<string | null>(null);
	let lastCompacted = $state<{ before: number; after: number } | null>(null);

	// Derived: detect when user is typing a slash command
	let paletteQuery = $derived(
		promptText.startsWith('/') && !/\s/.test(promptText) ? promptText.slice(1).toLowerCase() : null
	);

	// Derived: filter commands matching the query
	let filteredCommands = $derived(
		paletteQuery !== null && !paletteDismissed
			? slashCommands.filter(
					(cmd) =>
						cmd.name.toLowerCase().startsWith(paletteQuery!) ||
						cmd.aliases.some((a) => a.toLowerCase().startsWith(paletteQuery!))
			  )
			: []
	);

	// Derived: is the palette currently open?
	let paletteOpen = $derived(
		paletteQuery !== null && !paletteDismissed && filteredCommands.length > 0 && !streaming
	);

	// Derived: is the completion popover currently open?
	let completionOpen = $derived(
		!paletteOpen && !completionDismissed && completionCandidates.length > 0 && !streaming
	);

	let rightTab = $state<'diffs' | 'output' | 'subagents' | 'mcp'>('diffs');
	let gitDiff = $state<GitDiffResponse>({ branch: null, files: [], diff: '' });
	let settingsOpen = $state(false);

	// MCP state
	let mcpServers = $state<McpServerView[]>([]);
	let mcpTools = $state<McpToolInfo[]>([]);
	let mcpCatalogMode = $state(false);
	let mcpLoadedSkills = $state<string[]>([]);

	// Gateway state
	let gatewayStatus = $state<GatewayStatus | null>(null);
	let gatewayModalOpen = $state(false);
	let bannerDismissed = $state(false);

	// Command palette state
	let commandPaletteOpen = $state(false);

	// Agent mode switcher state
	let activeUiMode = $state<AgentUiMode>('build');

	// Live diffs scope state
	let diffScope = $state<DiffScope>('uncommitted');
	let scopedDiff = $state<ScopedDiffResponse>({
		scope: 'uncommitted',
		files: [],
		total_additions: 0,
		total_deletions: 0
	});
	let selectedDiffFile = $state<string | null>(null);

	function applyTheme(next: 'light' | 'dark') {
		theme = next;
		if (typeof document !== 'undefined') {
			document.documentElement.setAttribute('data-theme', next);
			try {
				localStorage.setItem('hypercode-web-theme', next);
			} catch {
				// ignore storage errors
			}
		}
	}

	function toggleTheme() {
		applyTheme(theme === 'dark' ? 'light' : 'dark');
	}

	function toUiMode(approvalMode: string | null | undefined): AgentUiMode {
		if (approvalMode === 'chat' || approvalMode === 'chatonly') return 'chat';
		if (approvalMode === 'plan') return 'plan';
		return 'build';
	}

	onMount(async () => {
		try {
			const saved = localStorage.getItem('hypercode-web-theme');
			if (saved === 'light' || saved === 'dark') {
				applyTheme(saved);
			} else {
				applyTheme('dark');
			}
		} catch {
			applyTheme('dark');
		}

		// Auto-consume ?token=... from URL and strip it from browser history
		const url = new URL(window.location.href);
		const urlToken = url.searchParams.get('token');
		if (urlToken) {
			url.searchParams.delete('token');
			window.history.replaceState({}, '', url.pathname + url.search + url.hash);
			try {
				await webApi.authenticate(urlToken);
				authenticated = true;
			} catch {
				authError = 'Token from URL was rejected.';
			}
		}

		if (!authenticated) {
			try {
				info = await webApi.getInfo();
				authenticated = true;
			} catch {
				authenticated = false;
			}
		}

		checkingAuth = false;
		if (authenticated) {
			await bootstrapWorkspace();
		}
	});

	async function handleTokenLogin(e: Event) {
		e.preventDefault();
		if (!tokenInput.trim()) {
			authError = 'Please enter the auth token printed by hypercode web.';
			return;
		}
		authenticating = true;
		authError = '';
		try {
			await webApi.authenticate(tokenInput.trim());
			authenticated = true;
			tokenInput = '';
			await bootstrapWorkspace();
		} catch {
			authError = 'Invalid auth token.';
		} finally {
			authenticating = false;
		}
	}

	async function bootstrapWorkspace() {
		try {
			const [infoRes, listRes, diffRes, cmdsRes, mcpRes] = await Promise.all([
				webApi.getInfo(),
				webApi.listSessions(),
				webApi.getGitDiff(),
				webApi.getCommands(),
				webApi.listMcpServers()
			]);
			info = infoRes;
			sessions = listRes;
			gitDiff = diffRes;
			slashCommands = cmdsRes.commands;
			activeModel = infoRes.model;
			activeApprovalMode = infoRes.approval_mode;
			activeUiMode = toUiMode(infoRes.approval_mode);
			mcpServers = mcpRes.servers;
			mcpCatalogMode = mcpRes.catalog_mode;
			mcpLoadedSkills = mcpRes.loaded_skills;

			// Load tools in parallel
			try {
				const toolsRes = await webApi.listMcpTools();
				mcpTools = toolsRes.tools;
			} catch {
				// ignore tool listing errors
			}

			try {
				const infoRes = await webApi.listModels();
				models = infoRes.models;
				activeModel = infoRes.active_model;
			} catch (e) {
				console.warn('Failed to load models', e);
			}

			// Non-blocking gateway status refresh
			refreshGatewayStatus();

			if (sessions.length === 0) {
				await createNewSession();
			} else {
				await selectSession(sessions[0].id);
			}
		} catch (e) {
			console.error('Failed to initialize workspace', e);
		}
	}

	async function refreshMcp() {
		try {
			const mcpRes = await webApi.listMcpServers();
			mcpServers = mcpRes.servers;
			mcpCatalogMode = mcpRes.catalog_mode;
			mcpLoadedSkills = mcpRes.loaded_skills;
			const toolsRes = await webApi.listMcpTools();
			mcpTools = toolsRes.tools;
		} catch (e) {
			console.error('Failed to refresh MCP', e);
		}
	}

	async function createNewSession() {
		const created = await webApi.createSession();
		sessions = [created, ...sessions];
		await selectSession(created.id);
	}

	async function selectSession(id: string) {
		activeSessionId = id;
		streamError = '';
		try {
			const detail: SessionDetail = await webApi.getSession(id);
			messages = detail.messages;
			commandLogs = detail.command_logs;
			subagents = detail.subagents;
			pendingApprovals = detail.pending_approvals;
			if (detail.model) activeModel = detail.model;
			if (detail.approval_mode) {
				activeApprovalMode = detail.approval_mode;
				activeUiMode = toUiMode(detail.approval_mode);
			}
		} catch (e) {
			console.error('Failed to load session', e);
		}
	}

	async function refreshGitDiff() {
		try {
			if (activeSessionId) {
				scopedDiff = await webApi.getSessionDiff(activeSessionId, diffScope);
			} else {
				gitDiff = await webApi.getGitDiff();
			}
		} catch {
			// ignore diff errors on non-git dirs
		}
	}

	async function handleModelSelect(modelId: string) {
		if (!activeSessionId) return;
		modelSwitching = true;
		try {
			const res = await webApi.switchSessionModel(activeSessionId, modelId);
			activeModel = res.model;
			if (info) info = { ...info, model: res.model };
			sessions = sessions.map((s) =>
				s.id === activeSessionId ? { ...s, model: res.model } : s
			);
		} catch (e) {
			console.error('Failed to switch model', e);
		} finally {
			modelSwitching = false;
		}
	}

	async function handleRefreshModels() {
		modelsLoading = true;
		try {
			const res = await webApi.listModels(true);
			models = res.models;
		} catch (e) {
			console.warn('Failed to refresh models', e);
		} finally {
			modelsLoading = false;
		}
	}

	async function handleModeChange(mode: AgentUiMode) {
		if (!activeSessionId) return;
		try {
			const res = await webApi.setSessionMode(activeSessionId, mode);
			activeUiMode = toUiMode(res.approval_mode);
			activeApprovalMode = res.approval_mode;
			if (info) info = { ...info, approval_mode: res.approval_mode };
		} catch (e) {
			console.error('Failed to switch mode', e);
		}
	}

	async function handleToggleMcpServer(server: McpServerView) {
		try {
			if (server.status.state === 'connected') {
				await webApi.unloadMcpServer(server.name);
			} else {
				await webApi.loadMcpServer(server.name);
			}
			await refreshMcp();
			rightTab = 'mcp';
		} catch (e) {
			console.error('Failed to toggle MCP server', e);
		}
	}

	async function handleRunSlashCommand(cmd: SlashCommandInfo) {
		promptText = '/' + cmd.name;
		await sendPrompt();
	}

	function applyPaletteSelection(cmd: SlashCommandInfo, executeImmediately = false) {
		const takesArgs = cmd.usage.includes('[');
		if (executeImmediately && !takesArgs) {
			promptText = '/' + cmd.name;
			paletteDismissed = true;
			sendPrompt();
		} else {
			promptText = '/' + cmd.name + (takesArgs ? ' ' : '');
			paletteDismissed = true;
			// If we just inserted a command with a trailing space, trigger arg completions
			if (takesArgs) {
				scheduleCompletions(promptText, promptText.length, true);
			}
		}
	}

	function shouldFetchCompletions(text: string, cursorUtf16: number): boolean {
		const before = text.slice(0, cursorUtf16);
		// @file reference anywhere
		if (/(?:^|\s)@[^\s]*$/.test(before)) {
			return true;
		}
		// Slash command arguments
		if (before.trimStart().startsWith('/') && /\s/.test(before.trimStart())) {
			return true;
		}
		return false;
	}

	function scheduleCompletions(text: string, cursorUtf16?: number, immediate = false) {
		if (completionTimer !== null) {
			clearTimeout(completionTimer);
			completionTimer = null;
		}
		const pos = cursorUtf16 ?? composerEl?.selectionStart ?? text.length;
		const reqId = ++completionReqId;
		if (streaming || !shouldFetchCompletions(text, pos)) {
			completionCandidates = [];
			completionSourceText = '';
			completionSourceCursor = null;
			return;
		}
		const cursorChars = Array.from(text.slice(0, pos)).length;
		const doFetch = () => {
			webApi
				.getCompletions(text, cursorChars, activeSessionId ?? undefined)
				.then((res) => {
					if (reqId === completionReqId) {
						completionCandidates = res.candidates;
						completionSourceText = text;
						completionSourceCursor = pos;
						completionSelectedIndex = 0;
					}
				})
				.catch(() => {
					if (reqId === completionReqId) {
						completionCandidates = [];
					}
				});
		};
		if (immediate) {
			doFetch();
		} else {
			completionCandidates = [];
			completionTimer = setTimeout(doFetch, 30);
		}
	}

	function handleComposerCursorChange() {
		const pos = composerEl?.selectionStart ?? promptText.length;
		if (pos !== completionSourceCursor && (completionCandidates.length > 0 || completionTimer !== null)) {
			scheduleCompletions(promptText, pos);
		}
	}

	function applyCompletionCandidate(cand: CompletionCandidate) {
		const currentCursor = composerEl?.selectionStart ?? promptText.length;
		if (completionSourceText !== promptText || completionSourceCursor !== currentCursor) {
			completionCandidates = [];
			completionDismissed = true;
			completionSourceText = '';
			completionSourceCursor = null;
			return;
		}
		const chars = Array.from(promptText);
		const start = Math.min(Math.max(cand.replace_start, 0), chars.length);
		const end = Math.min(Math.max(cand.replace_end, start), chars.length);
		const nextText = chars.slice(0, start).join('') + cand.value + chars.slice(end).join('');
		const nextCursorUtf16 = (chars.slice(0, start).join('') + cand.value).length;
		promptText = nextText;
		requestAnimationFrame(() => {
			composerEl?.focus();
			composerEl?.setSelectionRange(nextCursorUtf16, nextCursorUtf16);
		});
		if (cand.kind === 'directory' || cand.value.endsWith('/') || cand.value.endsWith(' ')) {
			scheduleCompletions(nextText, nextCursorUtf16, true);
		} else {
			completionCandidates = [];
			completionDismissed = true;
		}
	}

	async function refreshGatewayStatus() {
		try {
			gatewayStatus = await webApi.getGatewayStatus();
		} catch {
			// ignore errors so offline mode works cleanly
		}
	}

	async function sendPrompt(e?: Event) {
		if (e) e.preventDefault();
		const text = promptText.trim();
		if (!text || streaming) return;

		if (!activeSessionId) {
			await createNewSession();
		}
		const sid = activeSessionId!;

		promptText = '';
		completionCandidates = [];
		completionReqId++;
		if (completionTimer !== null) {
			clearTimeout(completionTimer);
			completionTimer = null;
		}
		completionSourceText = '';
		completionSourceCursor = null;
		streamError = '';
		streaming = true;
		streamingDelta = '';
		currentStep = 0;
		activePhase = 'waiting_for_model';
		activePhaseLabel = 'Waiting for model...';
		phaseStartedAt = Date.now();
		elapsedSeconds = 0;
		activeToolRun = null;

		messages = [
			...messages,
			{
				id: `local-${Date.now()}`,
				role: 'user',
				content: text,
				timestamp: new Date().toISOString()
			}
		];

		try {
			await webApi.streamMessage(sid, text, (ev) => {
				switch (ev.type) {
					case 'step_started':
						currentStep = ev.step;
						break;
					case 'assistant_delta':
						streamingDelta += ev.text;
						break;
					case 'phase_changed':
						if (ev.phase !== activePhase || ev.label !== activePhaseLabel) {
							activePhase = ev.phase;
							activePhaseLabel = ev.label;
							phaseStartedAt = Date.now();
							elapsedSeconds = 0;
						}
						if (ev.phase !== 'running_tool') {
							activeToolRun = null;
						}
						break;
					case 'tool_started':
						activeToolRun = { tool_name: ev.tool_name, target: ev.target };
						activePhase = 'running_tool';
						activePhaseLabel = ev.target
							? `Running ${ev.tool_name} (${ev.target})...`
							: `Running ${ev.tool_name}...`;
						phaseStartedAt = Date.now();
						elapsedSeconds = 0;
						break;
					case 'tool_approval_required':
						pendingApprovals = [
							...pendingApprovals,
							{
								approval_id: ev.approval_id,
								session_id: sid,
								tool_name: ev.tool_name,
								preview: ev.preview,
								reason: ev.reason
							}
						];
						activePhase = 'awaiting_approval';
						activePhaseLabel = 'Awaiting approval...';
						phaseStartedAt = Date.now();
						elapsedSeconds = 0;
						break;
					case 'tool_approval_resolved':
						pendingApprovals = pendingApprovals.filter(
							(p) => p.approval_id !== ev.approval_id
						);
						break;
					case 'tool_executed': {
						const exec: WebToolExecution = {
							tool_name: ev.tool_name,
							arguments: ev.arguments,
							output: ev.output,
							is_error: ev.is_error,
							timestamp: new Date().toISOString()
						};
						commandLogs = [...commandLogs, exec];
						refreshGitDiff();
						break;
					}
					case 'subagent_update': {
						const idx = subagents.findIndex((s) => s.id === ev.id);
						const updated: SubagentStatusEntry = {
							id: ev.id,
							role: ev.role,
							status: ev.status,
							summary: ev.summary,
							updated_at: new Date().toISOString()
						};
						if (idx === -1) {
							subagents = [...subagents, updated];
						} else {
							subagents = subagents.map((s, i) => (i === idx ? updated : s));
						}
						break;
					}
					case 'context_compacted':
						lastCompacted = { before: ev.tokens_before, after: ev.tokens_after };
						break;
					case 'command_result':
						streaming = false;
						if (ev.model) {
							activeModel = ev.model;
							if (info) info = { ...info, model: ev.model };
						}
						if (ev.approval_mode) {
							activeApprovalMode = ev.approval_mode;
							if (info) info = { ...info, approval_mode: ev.approval_mode };
						}
						if (ev.tokens_before !== undefined && ev.tokens_after !== undefined) {
							lastCompacted = { before: ev.tokens_before, after: ev.tokens_after };
						}
						if (ev.cleared) {
							messages = [
								{
									id: `cmd-${Date.now()}`,
									role: 'command',
									command: ev.command,
									content: ev.output,
									is_error: ev.is_error,
									timestamp: new Date().toISOString()
								}
							];
							commandLogs = [];
						} else {
							messages = [
								...messages,
								{
									id: `cmd-${Date.now()}`,
									role: 'command',
									command: ev.command,
									content: ev.output,
									is_error: ev.is_error,
									timestamp: new Date().toISOString()
								}
							];
						}
						webApi.listSessions().then((list) => {
							sessions = list;
						});
						break;
					case 'turn_completed':
						streaming = false;
						activePhase = 'idle';
						activePhaseLabel = '';
						phaseStartedAt = 0;
						elapsedSeconds = 0;
						activeToolRun = null;
						messages = [
							...messages,
							{
								id: `asst-${Date.now()}`,
								role: 'assistant',
								content: ev.final_response,
								timestamp: new Date().toISOString()
							}
						];
						streamingDelta = '';
						lastUsage = {
							input: ev.input_tokens,
							output: ev.output_tokens,
							steps: ev.steps_taken
						};
						refreshGitDiff();
						refreshGatewayStatus();
						webApi.listSessions().then((list) => {
							sessions = list;
						});
						break;
					case 'error':
						streaming = false;
						activePhase = 'idle';
						activePhaseLabel = '';
						phaseStartedAt = 0;
						elapsedSeconds = 0;
						activeToolRun = null;
						streamError = ev.message;
						break;
				}
			});
		} catch (err) {
			streamError = err instanceof Error ? err.message : 'Streaming failed';
		} finally {
			streaming = false;
			activePhase = 'idle';
			activePhaseLabel = '';
			phaseStartedAt = 0;
			elapsedSeconds = 0;
			activeToolRun = null;
			pendingApprovals = [];
		}
	}

	async function decideApproval(approvalId: string, approved: boolean) {
		try {
			await webApi.resolveApproval(approvalId, approved);
			pendingApprovals = pendingApprovals.filter((p) => p.approval_id !== approvalId);
		} catch (e) {
			console.error('Failed to resolve approval', e);
		}
	}

	async function cancelTurn() {
		if (!activeSessionId) return;
		try {
			await webApi.cancelSession(activeSessionId);
		} catch (e) {
			console.error('Failed to cancel turn', e);
		}
	}

	function diffLineClass(line: string): string {
		if (line.startsWith('+++') || line.startsWith('---'))
			return 'text-[var(--on-surface-variant)] font-semibold';
		if (line.startsWith('@@')) return 'text-[var(--primary)] bg-[var(--primary)]/10';
		if (line.startsWith('+')) return 'text-[var(--success)] bg-[var(--success)]/10';
		if (line.startsWith('-')) return 'text-[var(--error)] bg-[var(--error)]/10';
		return 'text-[var(--on-surface-variant)]';
	}
</script>

<svelte:window
	onkeydown={(e) => {
		if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
			e.preventDefault();
			commandPaletteOpen = !commandPaletteOpen;
		}
		if (e.ctrlKey && !e.metaKey && e.key.toLowerCase() === 'p') {
			e.preventDefault();
			commandPaletteOpen = !commandPaletteOpen;
		}
	}}
/>

{#if checkingAuth}
	<div class="min-h-screen flex items-center justify-center">
		<p class="text-sm text-[var(--on-surface-variant)]">Connecting to HyperCode daemon...</p>
	</div>
{:else if !authenticated}
	<div class="min-h-screen flex items-center justify-center p-6">
		<div class="w-full max-w-md">
			<Card variant="elevated">
				<div class="space-y-5">
					<div>
						<h1 class="text-2xl font-bold text-[var(--on-surface)]">HyperCode Web</h1>
						<p class="text-sm text-[var(--on-surface-variant)] mt-1">
							Enter the local daemon auth token printed by <code class="font-mono">hypercode web</code>.
						</p>
					</div>
					<form onsubmit={handleTokenLogin} class="space-y-4">
						<Input
							label="Auth Token"
							type="password"
							bind:value={tokenInput}
							placeholder="Paste token from terminal"
							error={authError}
						/>
						<Button type="submit" disabled={authenticating} class="w-full">
							{authenticating ? 'Authenticating...' : 'Connect'}
						</Button>
					</form>
				</div>
			</Card>
		</div>
	</div>
{:else}
	<div class="flex h-screen overflow-hidden">
		<!-- Left Sidebar: Sessions & Workspace Info -->
		<aside class="w-64 shrink-0 flex flex-col border-r border-[var(--ghost-border)] bg-[var(--surface-container-low)]">
			<div class="p-4 border-b border-[var(--ghost-border)] space-y-3">
				<div class="flex items-center justify-between">
					<div class="flex items-center gap-2">
						<span class="material-symbols-outlined text-[var(--primary)]" style="font-size: 20px">terminal</span>
						<span class="font-bold text-sm text-[var(--on-surface)]">HyperCode</span>
					</div>
					<button
						type="button"
						aria-label="Toggle theme"
						class="p-1.5 rounded-lg text-[var(--on-surface-variant)] hover:bg-[var(--surface-container)] cursor-pointer"
						onclick={toggleTheme}
					>
						<span class="material-symbols-outlined" style="font-size: 18px">
							{theme === 'dark' ? 'light_mode' : 'dark_mode'}
						</span>
					</button>
					<button
						type="button"
						aria-label="Settings"
						title="Settings"
						class="p-1.5 rounded-lg text-[var(--on-surface-variant)] hover:bg-[var(--surface-container)] cursor-pointer"
						onclick={() => { settingsOpen = true; }}
					>
						<span class="material-symbols-outlined" style="font-size: 18px">settings</span>
					</button>
				</div>

				<Button size="sm" class="w-full" onclick={createNewSession}>
					New Session
				</Button>
			</div>

			<div class="flex-1 overflow-y-auto p-2 space-y-1">
				{#each sessions as s}
					<button
						type="button"
						onclick={() => selectSession(s.id)}
						class="w-full text-left px-3 py-2 rounded-lg text-xs transition-colors cursor-pointer {activeSessionId === s.id
							? 'bg-[var(--primary)]/15 text-[var(--primary)] font-medium'
							: 'text-[var(--on-surface-variant)] hover:bg-[var(--surface-container)]'}"
					>
						<p class="truncate">{s.title}</p>
						<p class="text-[10px] opacity-70 mt-0.5">{s.message_count} messages</p>
					</button>
				{/each}
			</div>

			{#if info}
				<div class="p-3 border-t border-[var(--ghost-border)] space-y-1.5 text-[11px]">
					<p class="font-mono text-[var(--on-surface)] truncate" title={info.workspace}>
						{info.workspace}
					</p>
					<div class="flex flex-wrap gap-1">
						<Badge variant="info" label={activeModel || info.model} />
						{#if info.git_branch}
							<Badge variant="neutral" label={info.git_branch} />
						{/if}
						<Badge variant="warning" label={activeApprovalMode ?? info.approval_mode} />
					</div>
				</div>
			{/if}
		</aside>

		<!-- Center Pane: Streaming Chat & Tool Approvals -->
		<main class="flex-1 flex flex-col min-w-0">
			<header class="px-6 py-3 border-b border-[var(--ghost-border)] flex items-center justify-between bg-[var(--surface-container-lowest)]">
				<div class="flex items-center gap-3">
					<h1 class="text-sm font-semibold text-[var(--on-surface)]">Interactive Agent</h1>
					{#if streaming}
						<div data-testid="live-status-indicator" class="flex items-center gap-2 px-3 py-1.5 rounded-full bg-[var(--primary)]/15 border border-[var(--primary)]/30">
							<span class="relative flex h-2 w-2">
								<span class="animate-ping absolute inline-flex h-full w-full rounded-full bg-[var(--primary)] opacity-75"></span>
								<span class="relative inline-flex rounded-full h-2 w-2 bg-[var(--primary)]"></span>
							</span>
							<span class="text-xs font-medium text-[var(--primary)]">{activePhaseLabel || 'Waiting for model...'}</span>
							<span data-testid="live-elapsed-timer" class="text-xs font-mono text-[var(--on-surface-variant)]">{formatElapsed(elapsedSeconds)}</span>
							<span class="text-xs text-[var(--on-surface-variant)]">(step {currentStep || 1})</span>
						</div>
					{:else if lastUsage}
						<span class="text-xs font-mono text-[var(--on-surface-variant)]">
							{lastUsage.steps} steps · {lastUsage.input} in / {lastUsage.output} out
						</span>
					{/if}
					{#if lastCompacted}
						<Badge variant="success" label={`Compacted: ${lastCompacted.before} → ${lastCompacted.after} tokens`} />
					{/if}
				</div>
				<div class="flex items-center gap-3">
					<button
						type="button"
						data-testid="command-palette-trigger"
						class="flex items-center gap-2 px-3 py-1.5 rounded-full bg-[var(--surface-container)] text-[var(--on-surface-variant)] text-xs font-medium hover:bg-[var(--surface-container-high)] transition-colors cursor-pointer"
						onclick={() => { commandPaletteOpen = true; }}
					>
						<span class="material-symbols-outlined" style="font-size: 16px">search</span>
						<span>Command Palette</span>
						<kbd class="px-1.5 py-0.5 rounded bg-[var(--surface-container-high)] text-[10px] font-mono">Ctrl+K</kbd>
					</button>
					<ModelSelector
						{models}
						{activeModel}
						loading={modelsLoading}
						switching={modelSwitching}
						disabled={streaming}
						onSelect={handleModelSelect}
						onRefresh={handleRefreshModels}
					/>
					{#if gatewayStatus?.connected}
						<div class="flex items-center gap-2">
							<button
								type="button"
								class="flex items-center gap-2 px-3 py-1.5 rounded-full bg-[var(--success)]/10 text-[var(--success)] text-xs font-medium hover:bg-[var(--success)]/20 transition-colors cursor-pointer"
								onclick={() => { gatewayModalOpen = true; }}
							>
								<span class="material-symbols-outlined" style="font-size: 16px">shield</span>
								{#if gatewayStatus.pii_redaction_active}
									<span>Protected by Gateway PII Redaction</span>
								{:else}
									<span>Gateway Connected</span>
								{/if}
								{#if gatewayStatus.budget_remaining_cents != null}
									<span class="ml-1">(${(gatewayStatus.budget_remaining_cents / 100).toFixed(2)} left)</span>
								{:else if gatewayStatus.total_cost_cents != null}
									<span class="ml-1">(${(gatewayStatus.total_cost_cents / 100).toFixed(2)} spent)</span>
								{/if}
								{#if gatewayStatus.rpm_remaining != null}
									<span class="ml-1">({gatewayStatus.rpm_remaining} RPM)</span>
								{/if}
							</button>
							{#if gatewayStatus.fleet_dashboard_url}
								<a
									href={gatewayStatus.fleet_dashboard_url}
									target="_blank"
									rel="noopener noreferrer"
									class="px-3 py-1.5 rounded-full bg-[var(--success)]/10 text-[var(--success)] text-xs font-medium underline hover:no-underline hover:bg-[var(--success)]/20 transition-colors cursor-pointer"
								>
									Fleet
								</a>
							{/if}
						</div>
					{:else}
						<button
							type="button"
							class="px-3 py-1.5 rounded-full bg-[var(--surface-container)] text-[var(--on-surface-variant)] text-xs font-medium hover:bg-[var(--surface-container-high)] transition-colors cursor-pointer"
							onclick={() => { gatewayModalOpen = true; }}
						>
							Connect Gateway
						</button>
					{/if}
					{#if info}
						<span class="text-xs text-[var(--on-surface-variant)]">{info.sandbox}</span>
					{/if}
				</div>
			</header>

			{#if gatewayStatus && !gatewayStatus.connected && !bannerDismissed}
				<div class="px-6 py-3 bg-[var(--primary)]/5 border-b border-[var(--primary)]/20 flex items-center justify-between gap-4">
					<div class="flex items-center gap-3">
						<span class="material-symbols-outlined text-[var(--primary)]" style="font-size: 20px">rocket_launch</span>
						<div>
							<p class="text-sm font-medium text-[var(--on-surface)]">
								Connect to HyperInfer Gateway for 1-click routing with budget governance
							</p>
							<p class="text-xs text-[var(--on-surface-variant)]">
								Virtual-key budget limits, PII redaction, automatic trajectory sync, and Architect/Editor/Compaction role presets.
							</p>
						</div>
					</div>
					<div class="flex items-center gap-2 shrink-0">
						<Button size="sm" onclick={() => { gatewayModalOpen = true; }}>
							Connect Gateway
						</Button>
						<Button variant="ghost" size="sm" onclick={() => { bannerDismissed = true; }}>
							Dismiss
						</Button>
					</div>
				</div>
			{/if}

			<div class="flex-1 overflow-y-auto p-6 space-y-4">
				{#if messages.length === 0 && !streaming}
					<div class="h-full flex items-center justify-center">
						<p class="text-sm text-[var(--on-surface-variant)]">
							Ask HyperCode to inspect, edit, or test files in your local workspace.
						</p>
					</div>
				{/if}

				{#each messages as msg}
					{#if msg.role === 'command'}
						<div class="flex justify-start">
							<div
								class="max-w-2xl rounded-xl px-4 py-3 text-sm font-mono {msg.is_error
									? 'bg-[var(--error-container)]/20 border border-[var(--error)]/40 text-[var(--error)]'
									: 'bg-[var(--surface-container-lowest)] border border-[var(--primary)]/30 text-[var(--on-surface)]'}"
							>
								<div class="flex items-center gap-2 mb-1">
									<Badge variant="info" label={msg.command ?? 'command'} />
									{#if msg.is_error}
										<Badge variant="error" label="error" />
									{/if}
								</div>
								<div class="whitespace-pre-wrap break-words text-xs">{msg.content}</div>
							</div>
						</div>
					{:else}
						<div class="flex {msg.role === 'user' ? 'justify-end' : 'justify-start'}">
							<div
								class="max-w-2xl rounded-xl px-4 py-3 text-sm {msg.role === 'user'
									? 'bg-[var(--primary)]/15 text-[var(--on-surface)]'
									: 'bg-[var(--surface-container-lowest)] border border-[var(--ghost-border)] text-[var(--on-surface)]'}"
							>
								<p class="text-[10px] uppercase tracking-wider text-[var(--on-surface-variant)] mb-1">
									{msg.role}
								</p>
								{#if msg.role === 'assistant'}
									<RichMarkdown content={msg.content} {theme} />
								{:else}
									<div class="whitespace-pre-wrap break-words font-sans">{msg.content}</div>
								{/if}
							</div>
						</div>
					{/if}
				{/each}

				{#if streamingDelta}
					<div class="flex justify-start">
						<div class="max-w-2xl rounded-xl px-4 py-3 text-sm bg-[var(--surface-container-lowest)] border border-[var(--primary)]/40 text-[var(--on-surface)]">
							<p class="text-[10px] uppercase tracking-wider text-[var(--primary)] mb-1">
								assistant (streaming)
							</p>
							<RichMarkdown content={streamingDelta} streaming={true} {theme} />
						</div>
					</div>
				{/if}

				{#if streaming}
					<div data-testid="live-activity-bar" class="flex items-center gap-2 px-4 py-2 text-xs text-[var(--on-surface-variant)] bg-[var(--surface-container-lowest)] border-t border-[var(--ghost-border)]">
						<span class="relative flex h-1.5 w-1.5">
							<span class="animate-ping absolute inline-flex h-full w-full rounded-full bg-[var(--primary)] opacity-75"></span>
							<span class="relative inline-flex rounded-full h-1.5 w-1.5 bg-[var(--primary)]"></span>
						</span>
						<span>{activePhaseLabel || 'Waiting for model...'}</span>
						<span class="font-mono">{formatElapsed(elapsedSeconds)}</span>
					</div>
				{/if}

				{#each pendingApprovals as req}
					<Card variant="outlined" padding="sm" class="border-[var(--warning)]">
						<div class="space-y-3">
							<div class="flex items-center justify-between gap-2">
								<div class="flex items-center gap-2">
									<Badge variant="warning" label="Approval Required" />
									<span class="font-mono text-xs font-semibold text-[var(--on-surface)]">
										{req.tool_name}
									</span>
								</div>
								<span class="text-xs text-[var(--on-surface-variant)]">{req.reason}</span>
							</div>
							<pre class="p-2.5 rounded-lg bg-[var(--surface-container-low)] text-xs font-mono text-[var(--on-surface)] overflow-x-auto whitespace-pre-wrap">{req.preview}</pre>
							<div class="flex justify-end gap-2">
								<Button
									variant="secondary"
									size="sm"
									onclick={() => decideApproval(req.approval_id, false)}
								>
									Deny
								</Button>
								<Button
									size="sm"
									onclick={() => decideApproval(req.approval_id, true)}
								>
									Approve
								</Button>
							</div>
						</div>
					</Card>
				{/each}

				{#if streamError}
					<div class="p-3 rounded-lg bg-[var(--error-container)]/30 text-xs text-[var(--error)]">
						{streamError}
					</div>
				{/if}
			</div>

			<div class="relative">
				{#if paletteOpen}
					<div
						role="listbox"
						aria-label="Slash commands"
						data-testid="slash-command-palette"
						class="absolute bottom-full left-0 right-0 mb-2 bg-[var(--surface-container)] border border-[var(--ghost-border)] rounded-xl shadow-lg max-h-64 overflow-y-auto z-10"
					>
						{#each filteredCommands as cmd, i}
							<button
								type="button"
								role="option"
								aria-selected={i === paletteSelectedIndex}
								onclick={() => applyPaletteSelection(cmd, true)}
								class="w-full text-left px-4 py-3 text-sm cursor-pointer transition-colors {i === paletteSelectedIndex
									? 'bg-[var(--primary)]/15 text-[var(--primary)]'
									: 'text-[var(--on-surface)] hover:bg-[var(--surface-container-low)]'}"
							>
								<div class="flex items-center gap-2">
									<span class="font-mono font-semibold">/{cmd.name}</span>
									{#if cmd.aliases.length > 0}
										<span class="text-xs text-[var(--on-surface-variant)]">({cmd.aliases.join(', ')})</span>
									{/if}
								</div>
								<p class="text-xs text-[var(--on-surface-variant)] mt-0.5">{cmd.description}</p>
								<p class="text-xs font-mono text-[var(--outline)] mt-0.5">{cmd.usage}</p>
							</button>
						{/each}
					</div>
				{/if}

				{#if completionOpen}
					<div
						role="listbox"
						aria-label="Completions"
						data-testid="completion-popover"
						class="absolute bottom-full left-0 right-0 mb-2 bg-[var(--surface-container)] border border-[var(--ghost-border)] rounded-xl shadow-lg max-h-64 overflow-y-auto z-10"
					>
						{#each completionCandidates as cand, i}
							<button
								type="button"
								role="option"
								aria-selected={i === completionSelectedIndex}
								onclick={() => applyCompletionCandidate(cand)}
								class="w-full text-left px-4 py-3 text-sm cursor-pointer transition-colors {i === completionSelectedIndex
									? 'bg-[var(--primary)]/15 text-[var(--primary)]'
									: 'text-[var(--on-surface)] hover:bg-[var(--surface-container-low)]'}"
							>
								<div class="flex items-center gap-2">
									<span class="font-mono font-semibold">{cand.label}</span>
									<span class="text-xs text-[var(--on-surface-variant)] bg-[var(--surface-container-low)] px-1.5 py-0.5 rounded">{cand.kind}</span>
								</div>
								{#if cand.description}
									<p class="text-xs text-[var(--on-surface-variant)] mt-0.5">{cand.description}</p>
								{/if}
							</button>
						{/each}
					</div>
				{/if}

				<div class="px-4 pt-3 flex items-center gap-2" data-testid="mode-switcher">
					<button
						type="button"
						data-testid="mode-btn-build"
						class="px-3 py-1.5 rounded-full text-xs font-medium transition-colors cursor-pointer {activeUiMode === 'build'
							? 'bg-[var(--primary)] text-white'
							: 'bg-[var(--surface-container)] text-[var(--on-surface-variant)] hover:bg-[var(--surface-container-high)]'}"
						onclick={() => handleModeChange('build')}
					>
						Build
					</button>
					<button
						type="button"
						data-testid="mode-btn-plan"
						class="px-3 py-1.5 rounded-full text-xs font-medium transition-colors cursor-pointer {activeUiMode === 'plan'
							? 'bg-[var(--primary)] text-white'
							: 'bg-[var(--surface-container)] text-[var(--on-surface-variant)] hover:bg-[var(--surface-container-high)]'}"
						onclick={() => handleModeChange('plan')}
					>
						Plan
					</button>
					<button
						type="button"
						data-testid="mode-btn-chat"
						class="px-3 py-1.5 rounded-full text-xs font-medium transition-colors cursor-pointer {activeUiMode === 'chat'
							? 'bg-[var(--primary)] text-white'
							: 'bg-[var(--surface-container)] text-[var(--on-surface-variant)] hover:bg-[var(--surface-container-high)]'}"
						onclick={() => handleModeChange('chat')}
					>
						Chat
					</button>
					<span
						data-testid="active-mode-badge"
						class="text-xs text-[var(--on-surface-variant)] ml-2"
					>
						Mode: {activeUiMode}
					</span>
					<span class="text-xs text-[var(--outline)] ml-auto">
						<kbd class="px-1 py-0.5 rounded bg-[var(--surface-container)] text-[10px] font-mono">Shift+Tab</kbd>
						cycle
					</span>
				</div>
				<form
					onsubmit={sendPrompt}
					class="p-4 border-t border-[var(--ghost-border)] bg-[var(--surface-container-lowest)] flex gap-2 items-end"
				>
				<textarea
					bind:this={composerEl}
					bind:value={promptText}
					rows="2"
					placeholder="Describe a task for HyperCode..."
					disabled={streaming}
					onclick={() => handleComposerCursorChange()}
					onkeyup={(e) => {
						if (e.key === 'ArrowLeft' || e.key === 'ArrowRight' || e.key === 'Home' || e.key === 'End' || e.key === 'PageUp' || e.key === 'PageDown' || ((!completionOpen && !paletteOpen) && (e.key === 'ArrowUp' || e.key === 'ArrowDown'))) {
							handleComposerCursorChange();
						}
					}}
					oninput={() => {
						paletteDismissed = false;
						paletteSelectedIndex = 0;
						completionDismissed = false;
						scheduleCompletions(promptText);
					}}
					onkeydown={(e) => {
						if (paletteOpen) {
							if (e.key === 'ArrowDown') {
								e.preventDefault();
								paletteSelectedIndex = (paletteSelectedIndex + 1) % filteredCommands.length;
							} else if (e.key === 'ArrowUp') {
								e.preventDefault();
								paletteSelectedIndex = (paletteSelectedIndex - 1 + filteredCommands.length) % filteredCommands.length;
							} else if (e.key === 'Tab') {
								e.preventDefault();
								applyPaletteSelection(filteredCommands[paletteSelectedIndex], false);
							} else if (e.key === 'Escape') {
								e.preventDefault();
								paletteDismissed = true;
							} else if (e.key === 'Enter' && !e.shiftKey) {
								e.preventDefault();
								const typed = promptText.trim().slice(1).toLowerCase();
								const isExact = filteredCommands.some(
									(c) => c.name === typed || c.aliases.includes(typed)
								);
								if (isExact) {
									sendPrompt();
								} else {
									applyPaletteSelection(filteredCommands[paletteSelectedIndex], true);
								}
							}
						} else if (completionOpen) {
							if (e.key === 'ArrowDown') {
								e.preventDefault();
								completionSelectedIndex = (completionSelectedIndex + 1) % completionCandidates.length;
							} else if (e.key === 'ArrowUp') {
								e.preventDefault();
								completionSelectedIndex = (completionSelectedIndex - 1 + completionCandidates.length) % completionCandidates.length;
							} else if (e.key === 'Tab') {
								e.preventDefault();
								applyCompletionCandidate(completionCandidates[completionSelectedIndex]);
							} else if (e.key === 'Escape') {
								e.preventDefault();
								completionDismissed = true;
							} else if (e.key === 'Enter' && !e.shiftKey) {
								e.preventDefault();
								const cand = completionCandidates[completionSelectedIndex];
								const chars = Array.from(promptText);
								const currentToken = chars.slice(cand.replace_start, cand.replace_end).join('');
								if (promptText.trimStart().startsWith('/') && currentToken === cand.value) {
									completionCandidates = [];
									sendPrompt();
								} else {
									applyCompletionCandidate(cand);
								}
							}
						} else {
							if (e.key === 'Tab' && e.shiftKey) {
								e.preventDefault();
								if (!streaming) {
									const modes: AgentUiMode[] = ['build', 'plan', 'chat'];
									const idx = modes.indexOf(activeUiMode);
									const next = modes[(idx + 1) % 3];
									handleModeChange(next);
								}
							} else if (e.key === 'Tab' && !e.shiftKey && !commandPaletteOpen && promptText.trim() === '' && !streaming) {
								e.preventDefault();
								const modes: AgentUiMode[] = ['build', 'plan', 'chat'];
								const idx = modes.indexOf(activeUiMode);
								const next = modes[(idx + 1) % 3];
								handleModeChange(next);
							} else if (e.key === 'Enter' && !e.shiftKey) {
								e.preventDefault();
								sendPrompt();
							}
						}
					}}
					class="flex-1 px-4 py-2.5 bg-[var(--surface-container-low)] text-[var(--on-surface)] placeholder:text-[var(--outline)] rounded-lg border-b-2 border-b-[var(--outline-variant)] focus:border-b-[var(--primary)] outline-none text-sm resize-none"
				></textarea>
					{#if streaming}
						<Button variant="secondary" onclick={cancelTurn}>Cancel</Button>
					{:else}
						<Button type="submit" disabled={!promptText.trim()}>Send</Button>
					{/if}
				</form>
			</div>
		</main>

		<!-- Right Inspector Drawer: Live Diffs, Command Output, Subagents -->
		<aside class="w-96 shrink-0 flex flex-col border-l border-[var(--ghost-border)] bg-[var(--surface-container-low)]">
			<div class="flex border-b border-[var(--ghost-border)] text-xs font-medium">
				<button
					type="button"
					onclick={() => {
						rightTab = 'diffs';
						refreshGitDiff();
					}}
					class="flex-1 py-3 text-center cursor-pointer border-b-2 transition-colors {rightTab === 'diffs'
						? 'border-[var(--primary)] text-[var(--primary)]'
						: 'border-transparent text-[var(--on-surface-variant)]'}"
				>
					Live Diffs ({gitDiff.files.length})
				</button>
				<button
					type="button"
					onclick={() => (rightTab = 'output')}
					class="flex-1 py-3 text-center cursor-pointer border-b-2 transition-colors {rightTab === 'output'
						? 'border-[var(--primary)] text-[var(--primary)]'
						: 'border-transparent text-[var(--on-surface-variant)]'}"
				>
					Output ({commandLogs.length})
				</button>
				<button
					type="button"
					onclick={() => (rightTab = 'subagents')}
					class="flex-1 py-3 text-center cursor-pointer border-b-2 transition-colors {rightTab === 'subagents'
						? 'border-[var(--primary)] text-[var(--primary)]'
						: 'border-transparent text-[var(--on-surface-variant)]'}"
				>
					Subagents ({subagents.length})
				</button>
				<button
					type="button"
					onclick={() => {
						rightTab = 'mcp';
						refreshMcp();
					}}
					class="flex-1 py-3 text-center cursor-pointer border-b-2 transition-colors {rightTab === 'mcp'
						? 'border-[var(--primary)] text-[var(--primary)]'
						: 'border-transparent text-[var(--on-surface-variant)]'}"
				>
					MCP ({mcpServers.length})
				</button>
			</div>

			<div class="flex-1 overflow-y-auto p-3 space-y-3">
				{#if rightTab === 'diffs'}
					<div class="flex items-center justify-between">
						<span class="text-xs font-medium text-[var(--on-surface-variant)]">
							Workspace Changes
						</span>
						<Button variant="ghost" size="sm" onclick={refreshGitDiff}>Refresh</Button>
					</div>

					<div class="flex gap-1 border-b border-[var(--ghost-border)]" data-testid="diff-scope-tabs">
						<button
							type="button"
							data-testid="diff-scope-uncommitted"
							class="flex-1 py-2 text-xs font-medium text-center cursor-pointer border-b-2 transition-colors {diffScope === 'uncommitted'
								? 'border-[var(--primary)] text-[var(--primary)]'
								: 'border-transparent text-[var(--on-surface-variant)]'}"
							onclick={() => {
								diffScope = 'uncommitted';
								refreshGitDiff();
							}}
						>
							Uncommitted
						</button>
						<button
							type="button"
							data-testid="diff-scope-last_turn"
							class="flex-1 py-2 text-xs font-medium text-center cursor-pointer border-b-2 transition-colors {diffScope === 'last_turn'
								? 'border-[var(--primary)] text-[var(--primary)]'
								: 'border-transparent text-[var(--on-surface-variant)]'}"
							onclick={() => {
								diffScope = 'last_turn';
								refreshGitDiff();
							}}
						>
							Last Turn
						</button>
						<button
							type="button"
							data-testid="diff-scope-branch"
							class="flex-1 py-2 text-xs font-medium text-center cursor-pointer border-b-2 transition-colors {diffScope === 'branch'
								? 'border-[var(--primary)] text-[var(--primary)]'
								: 'border-transparent text-[var(--on-surface-variant)]'}"
							onclick={() => {
								diffScope = 'branch';
								refreshGitDiff();
							}}
						>
							Branch
						</button>
					</div>

					<div class="text-xs text-[var(--on-surface-variant)] py-2">
						<span class="text-[var(--success)]">+{scopedDiff.total_additions}</span>
						<span class="mx-1">/</span>
						<span class="text-[var(--error)]">-{scopedDiff.total_deletions}</span>
						<span class="mx-1">·</span>
						<span>{scopedDiff.files.length} file(s)</span>
					</div>

					{#if scopedDiff.files.length === 0}
						<p class="text-xs text-[var(--on-surface-variant)] py-6 text-center">
							No changes in this scope.
						</p>
					{:else}
						<div class="space-y-1 mb-3" data-testid="diff-file-tree">
							{#each scopedDiff.files as f}
								<button
									type="button"
									data-testid="diff-file-item"
									class="w-full flex items-center justify-between px-2.5 py-1.5 rounded bg-[var(--surface-container-lowest)] text-xs font-mono text-left cursor-pointer hover:bg-[var(--surface-container)] transition-colors"
									onclick={() => {
										selectedDiffFile = f.path;
										const el = document.getElementById(`diff-file-${scopedDiff.files.indexOf(f)}`);
										if (el) el.scrollIntoView({ behavior: 'smooth', block: 'start' });
									}}
								>
									<span class="truncate text-[var(--on-surface)]">{f.path}</span>
									<div class="flex items-center gap-1 shrink-0">
										<span class="text-[var(--success)]">+{f.additions}</span>
										<span class="text-[var(--error)]">-{f.deletions}</span>
										<Badge variant="neutral" label={f.status} />
									</div>
								</button>
							{/each}
						</div>
						<div class="space-y-3">
							{#each scopedDiff.files as f, i}
								<div
									id={`diff-file-${i}`}
									data-testid="diff-file-section"
									data-file-path={f.path}
									class="rounded-lg bg-[var(--surface-container-lowest)] p-2 overflow-x-auto font-mono text-[11px] leading-5"
								>
									<div class="px-1 py-1 font-semibold text-[var(--on-surface)] border-b border-[var(--ghost-border)] mb-1">
										{f.path}
									</div>
									{#each f.diff.split('\n') as line}
										<div class="px-1 whitespace-pre {diffLineClass(line)}">{line}</div>
									{/each}
								</div>
							{/each}
						</div>
					{/if}
				{:else if rightTab === 'output'}
					{#if commandLogs.length === 0}
						<p class="text-xs text-[var(--on-surface-variant)] py-6 text-center">
							No tool executions yet.
						</p>
					{:else}
						{#each commandLogs as log}
							<Card variant="outlined" padding="sm">
								<div class="space-y-1.5">
									<div class="flex items-center justify-between gap-2">
										<span class="font-mono text-xs font-semibold text-[var(--on-surface)]">
											{log.tool_name}
										</span>
										<Badge
											variant={log.is_error ? 'error' : 'success'}
											label={log.is_error ? 'error' : 'ok'}
										/>
									</div>
									<pre class="text-[11px] font-mono text-[var(--on-surface-variant)] bg-[var(--surface-container-low)] p-2 rounded overflow-x-auto whitespace-pre-wrap">{log.output}</pre>
								</div>
							</Card>
						{/each}
					{/if}
				{:else if rightTab === 'subagents'}
					{#if subagents.length === 0}
						<p class="text-xs text-[var(--on-surface-variant)] py-6 text-center">
							No subagents spawned in this session.
						</p>
					{:else}
						{#each subagents as sa}
							<Card variant="outlined" padding="sm">
								<div class="space-y-1">
									<div class="flex items-center justify-between">
										<span class="text-xs font-semibold text-[var(--on-surface)]">{sa.role}</span>
										<Badge variant="info" label={sa.status} />
									</div>
									<p class="text-xs text-[var(--on-surface-variant)]">{sa.summary}</p>
								</div>
							</Card>
						{/each}
					{/if}
				{:else if rightTab === 'mcp'}
					<McpPanel
						servers={mcpServers}
						tools={mcpTools}
						catalogMode={mcpCatalogMode}
						loadedSkills={mcpLoadedSkills}
						onrefresh={refreshMcp}
					/>
				{/if}
			</div>
		</aside>
	</div>

	<CommandPalette
		bind:open={commandPaletteOpen}
		sessions={sessions}
		activeSessionId={activeSessionId}
		models={models}
		activeModel={activeModel}
		mcpServers={mcpServers}
		slashCommands={slashCommands}
		activeMode={activeUiMode}
		onSelectSession={selectSession}
		onNewSession={createNewSession}
		onSelectModel={handleModelSelect}
		onToggleMcpServer={handleToggleMcpServer}
		onOpenSettings={() => {
			settingsOpen = true;
		}}
		onOpenGateway={() => {
			gatewayModalOpen = true;
		}}
		onRunSlashCommand={handleRunSlashCommand}
		onSwitchMode={handleModeChange}
	/>

	<SettingsModal
		bind:open={settingsOpen}
		onSaved={async () => {
			info = await webApi.getInfo();
			await handleRefreshModels();
			refreshGatewayStatus();
		}}
	/>
	<GatewayModal
		bind:open={gatewayModalOpen}
		status={gatewayStatus}
		onConnected={async (next) => {
			gatewayStatus = next;
			info = await webApi.getInfo();
			await handleRefreshModels();
		}}
	/>
{/if}
