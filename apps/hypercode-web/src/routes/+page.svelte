<script lang="ts">
	import { onMount, onDestroy } from 'svelte';
	import { webApi } from '#lib/api';
	import type {
		AgentUiMode,
		DiscoveredModelInfo,
		DiffScope,
		GateResult,
		GitDiffResponse,
		ImageAttachmentInput,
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
		WebToolExecution,
		WorktreeInfo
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
	import ToolCallCard from '#lib/ToolCallCard.svelte';
	import Composer from '#lib/Composer.svelte';
	import SessionSidebar from '#lib/SessionSidebar.svelte';
	import OnboardingModal from '#lib/OnboardingModal.svelte';
	import MessageActionBar from '#lib/MessageActionBar.svelte';
	import WorkflowsPanel from '#lib/WorkflowsPanel.svelte';
	import SubagentsPanel from '#lib/SubagentsPanel.svelte';
	import PlanBar from '#lib/PlanBar.svelte';
	import type {
		GatewayStatus,
		OnboardingProbeResponse,
		AcpMappedEvent,
		WebStreamEvent
	} from '#lib/types';
	import { AcpClient } from '#lib/acp';

	let theme = $state<'light' | 'dark'>('dark');
	let authenticated = $state(false);
	let checkingAuth = $state(true);
	let tokenInput = $state('');
	let authError = $state('');
	let authenticating = $state(false);

	let info = $state<WebInfo | null>(null);
	let sessions = $state<SessionSummary[]>([]);
	let activeSessionId = $state<string | null>(null);
	let createInWorktree = $state(false);
	let activeWorktree = $state<WorktreeInfo | null>(null);
	let worktreeBusy = $state(false);
	let worktreeNotice = $state<string | null>(null);
	let gateResults = $state<GateResult[]>([]);
	let activePlan = $state<import('#lib/types').PlanState | null>(null);
	let repairPrompt = $state<string | null>(null);
	let verifying = $state(false);
	let workflowsOpen = $state(false);
	let subagentsOpen = $state(false);
	let models = $state<DiscoveredModelInfo[]>([]);
	let activeModel = $state('');
	let modelsLoading = $state(false);
	let modelSwitching = $state(false);
	let messages = $state<WebChatMessage[]>([]);
	let commandLogs = $state<WebToolExecution[]>([]);
	let subagents = $state<SubagentStatusEntry[]>([]);
	let pendingApprovals = $state<PendingApprovalInfo[]>([]);
	/// Permission options per JSON-RPC request id (the reply must use one).
	let acpPermissionOptions = new Map<number, Array<{ optionId: string; kind?: string }>>();

	// ACP transport state
	let acp = $state<AcpClient | null>(null);
	let acpReconnecting = $state(false);

	let streaming = $state(false);
	let streamingDelta = $state('');
	let editingIndex = $state<number | null>(null);
	let editingContent = $state('');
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

	// Live session settings (updated by /model, /approval, /compact commands)
	let activeApprovalMode = $state<string | null>(null);
	let lastCompacted = $state<{ before: number; after: number } | null>(null);

	// Tool execution tracking
	let activeToolEvents = $state<WebToolExecution[]>([]);

	// Transcript scroll management
	let transcriptEl = $state<HTMLDivElement | null>(null);
	let autoScrollLocked = $state(true);
	let showJumpToLatest = $state(false);

	function handleTranscriptScroll() {
		if (!transcriptEl) return;
		const distanceFromBottom =
			transcriptEl.scrollHeight - transcriptEl.scrollTop - transcriptEl.clientHeight;
		const nearBottom = distanceFromBottom <= 48;
		autoScrollLocked = nearBottom;
		showJumpToLatest = !nearBottom;
	}

	function jumpToLatest() {
		autoScrollLocked = true;
		showJumpToLatest = false;
		transcriptEl?.scrollTo({ top: transcriptEl.scrollHeight, behavior: 'smooth' });
	}

	$effect(() => {
		// Subscribe to transcript updates
		const _len = messages.length;
		const _delta = streamingDelta;
		const _tools = activeToolEvents.length;
		const _approvals = pendingApprovals.length;
		void _len;
		void _delta;
		void _tools;
		void _approvals;
		if (autoScrollLocked && transcriptEl) {
			transcriptEl.scrollTop = transcriptEl.scrollHeight;
		}
	});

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

	// Onboarding state
	let onboardingOpen = $state(false);
	let onboardingProbe = $state<OnboardingProbeResponse | null>(null);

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
			// A handshake that stalls must not keep the workspace from loading.
			await Promise.all([bootstrapWorkspace(), connectAcp()]);
		}
	});

	let destroyed = false;
	let connecting = false;

	onDestroy(() => {
		destroyed = true;
		acp?.close();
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
			await Promise.all([bootstrapWorkspace(), connectAcp()]);
		} catch {
			authError = 'Invalid auth token.';
		} finally {
			authenticating = false;
		}
	}

	async function connectAcp() {
		if (acp || connecting) return;
		connecting = true;
		const client = new AcpClient();
		try {
			await client.connect({
				onUpdate: (event) => {
					handleAcpEvent(event);
				},
				onPermission: (req) => {
					// Same rule as other ACP events: a background session's
					// request must not surface in the active view.
					if (req.sessionId !== activeSessionId) return;
					acpPermissionOptions.set(req.requestId, req.options);
					pendingApprovals = [
						...pendingApprovals,
						{
							// The acp- prefix carries the JSON-RPC request id for
							// decideApproval to answer over the socket.
							approval_id: `acp-${req.requestId}`,
							// The server-side resolution event carries the
							// tool-call id, not the JSON-RPC request id.
							tool_call_id: req.toolCall.toolCallId,
							session_id: req.sessionId,
							tool_name: req.toolCall.title,
							preview: req.toolCall.title,
							reason: 'ACP permission request'
						}
					];
				},
				onClose: () => {
					const wasConnected = acp === client;
					// A late close of a superseded socket must not disable
					// the live one.
					if (acp === client) acp = null;
					if (wasConnected && !destroyed && activeSessionId) {
						acpReconnecting = true;
						resyncSession(activeSessionId);
					}
				}
			});
			await client.initialize();
			acp = client;
			acpReconnecting = false;
		} catch {
			// No ACP transport available: the REST path stays in charge.
			client.close();
		} finally {
			connecting = false;
		}
	}

	async function resyncSession(sid: string) {
		// A turn owns the transcript while it streams; a resync would
		// truncate the visible reply.
		if (streaming) return;
		try {
			const session = await webApi.getSession(sid);
			if (destroyed || activeSessionId !== sid || streaming) return;
			messages = session.messages;
			commandLogs = session.command_logs;
			activeToolEvents = [];
			streamingDelta = '';
		} catch {
			// Keep the current transcript when the resync fails.
		}
	}

	function handleAcpEvent(event: AcpMappedEvent) {
		// Only the active session may touch the shared chat state; a
		// background or switched session must not bleed in.
		if (event.sessionId !== activeSessionId) return;
		switch (event.type) {
			case 'assistant_delta':
				streamingDelta = (streamingDelta || '') + event.text;
				break;
			case 'user_message':
				// Replay of user message during resync - ignore
				break;
			case 'hypercode_event':
				applyStreamEvent(event.event, event.sessionId);
				break;
			case 'tool_started':
				activeToolRun = {
					tool_name: event.toolName,
					target: event.target
				};
				activePhase = 'running_tool';
				activePhaseLabel = event.target
					? `Running ${event.toolName} (${event.target})...`
					: `Running ${event.toolName}...`;
				phaseStartedAt = Date.now();
				break;
			case 'tool_executed':
				const exec: WebToolExecution = {
					tool_name: event.toolName,
					arguments: '',
					output: event.output,
					is_error: event.isError,
					exit_code: event.isError ? 1 : 0,
					timestamp: new Date().toISOString()
				};
				activeToolEvents = [...activeToolEvents, exec];
				commandLogs = [...commandLogs, exec];
				activeToolRun = null;
				refreshGitDiff();
				break;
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

			// Probe onboarding
			onboardingProbe = await webApi.probeOnboarding().catch(() => null);
			if (
				onboardingProbe &&
				!onboardingProbe.any_provider_configured &&
				typeof localStorage !== 'undefined' &&
				!localStorage.getItem('hypercode_onboarding_dismissed')
			) {
				onboardingOpen = true;
			}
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
			} else if (!activeSessionId) {
				// Auto-select only when the user (or a send) has not already
				// chosen a session while the bootstrap requests were in flight.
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

	let creatingSession: Promise<void> | null = null;

	async function createNewSession() {
		// A send can race the New Session click: share the in-flight creation
		// instead of creating a second session and switching under the turn.
		if (creatingSession) return creatingSession;
		creatingSession = (async () => {
			const created = await webApi.createSession({ worktree: createInWorktree });
			sessions = [created, ...sessions];
			activeWorktree = created.worktree ?? null;
			await selectSession(created.id);
		})();
		try {
			await creatingSession;
		} finally {
			creatingSession = null;
		}
	}

	let selectSeq = 0;

	async function selectSession(id: string) {
		// Overlapping selects (bootstrap, new session, send) must not clobber
		// each other's chat state with out-of-order responses.
		const seq = ++selectSeq;
		activeSessionId = id;
		streamError = '';
		acpPermissionOptions.clear();
		try {
			const detail: SessionDetail = await webApi.getSession(id);
			if (seq !== selectSeq) return;
			messages = detail.messages;
			commandLogs = detail.command_logs;
			subagents = detail.subagents;
			pendingApprovals = detail.pending_approvals;
			activeWorktree = detail.worktree ?? null;
			gateResults = detail.gate_results ?? [];
			activePlan = detail.plan ?? null;
			repairPrompt = null;
			worktreeNotice = null;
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

	async function handleAcceptWorktree() {
		if (!activeSessionId) return;
		worktreeBusy = true;
		try {
			await webApi.acceptWorktree(activeSessionId);
			activeWorktree = null;
			worktreeNotice = 'Merged worktree changes into base branch.';
			await webApi.listSessions().then((list) => { sessions = list; });
			refreshGitDiff();
		} catch (e) {
			console.error('Failed to accept worktree', e);
		} finally {
			worktreeBusy = false;
		}
	}

	async function handleDiscardWorktree() {
		if (!activeSessionId) return;
		worktreeBusy = true;
		try {
			await webApi.discardWorktree(activeSessionId);
			activeWorktree = null;
			worktreeNotice = 'Discarded worktree.';
			await webApi.listSessions().then((list) => { sessions = list; });
			refreshGitDiff();
		} catch (e) {
			console.error('Failed to discard worktree', e);
		} finally {
			worktreeBusy = false;
		}
	}

	async function handleRunVerify() {
		if (!activeSessionId) return;
		verifying = true;
		try {
			const res = await webApi.verifySession(activeSessionId);
			gateResults = res.results;
			repairPrompt = res.repair_prompt ?? null;
		} catch (e) {
			console.error('Failed to run verification', e);
		} finally {
			verifying = false;
		}
	}

	async function handleLaunchRepairTurn() {
		if (!activeSessionId) return;
		let prompt = repairPrompt;
		if (!prompt) {
			const failing = gateResults.filter((g) => !g.passed);
			if (failing.length > 0) {
				prompt = 'Fix these failing verification gates:\n' +
					failing.map((g) => `- ${g.name}: ${g.command}\n  stdout: ${g.stdout}\n  stderr: ${g.stderr}`).join('\n');
			}
		}
		if (prompt) {
			await handleComposerSend({ prompt, files: [], images: [] });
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
		await handleComposerSend({ prompt: '/' + cmd.name, files: [], images: [] });
	}

	async function handleExecutePlan(expectedPlanRevision?: number) {
		await handleComposerSend({
			prompt: '/execute',
			files: [],
			images: [],
			expected_plan_revision: expectedPlanRevision
		});
	}

	async function refreshGatewayStatus() {
		try {
			gatewayStatus = await webApi.getGatewayStatus();
		} catch {
			// ignore errors so offline mode works cleanly
		}
	}

	function applyStreamEvent(ev: WebStreamEvent, sessionId: string): void {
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
						session_id: sessionId,
						tool_name: ev.tool_name,
						preview: ev.preview,
						reason: ev.reason,
						arguments: ev.arguments,
						diff: ev.diff,
						file_path: ev.file_path
					}
				];
				activePhase = 'awaiting_approval';
				activePhaseLabel = 'Awaiting approval...';
				phaseStartedAt = Date.now();
				elapsedSeconds = 0;
				break;
			case 'tool_approval_resolved':
				pendingApprovals = pendingApprovals.filter(
					(p) =>
						p.approval_id !== ev.approval_id &&
						!(p.approval_id.startsWith('acp-') && p.tool_call_id === ev.approval_id)
				);
				break;
			case 'tool_executed': {
				const exec: WebToolExecution = {
					tool_name: ev.tool_name,
					arguments: ev.arguments,
					output: ev.output,
					is_error: ev.is_error,
					exit_code: ev.exit_code,
					diff: ev.diff,
					file_path: ev.file_path,
					timestamp: new Date().toISOString()
				};
				activeToolEvents = [...activeToolEvents, exec];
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
			case 'plan_updated':
				activePlan = {
					explanation: ev.explanation ?? null,
					steps: ev.steps,
					plan_revision: ev.plan_revision ?? 0
				};
				break;
			case 'context_compacted':
				lastCompacted = { before: ev.tokens_before, after: ev.tokens_after };
				break;
			case 'verification_gates_completed':
				gateResults = ev.results;
				repairPrompt = ev.repair_prompt ?? null;
				break;
			case 'cost_limit_exceeded':
				streamError = `Cost limit reached ($${ev.current_cost_usd.toFixed(4)} / $${ev.max_cost_usd.toFixed(4)})`;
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
						tool_events: [...activeToolEvents],
						timestamp: new Date().toISOString()
					}
				];
				activeToolEvents = [];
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
}

	async function handleComposerSend(payload: {
		prompt: string;
		files: string[];
		images: ImageAttachmentInput[];
		expected_plan_revision?: number;
	}) {
		const text = payload.prompt.trim();
		if ((!text && payload.files.length === 0 && payload.images.length === 0) || streaming) return;

		if (creatingSession) {
			// A New Session click is still in flight: send into the session it
			// creates, not the previously active one.
			await creatingSession;
		}
		if (!activeSessionId) {
			await createNewSession();
		}
		// Another submit may have started a turn while we waited.
		if (streaming) return;
		const sid = activeSessionId!;

		streamError = '';
		streaming = true;
		streamingDelta = '';
		currentStep = 0;
		activePhase = 'waiting_for_model';
		activePhaseLabel = 'Waiting for model...';
		phaseStartedAt = Date.now();
		elapsedSeconds = 0;
		activeToolRun = null;
		activeToolEvents = [];

		messages = [
			...messages,
			{
				id: `local-${Date.now()}`,
				role: 'user',
				content: text,
				attachments: payload.files,
				image_names: payload.images.map((i) => i.name),
				timestamp: new Date().toISOString()
			}
		];

		// ACP carries the plain chat loop only: attachments and slash commands
		// stay on REST, which owns them (the ACP server accepts neither).
		const acpClient = acp;
		const overAcp =
			!!text &&
			!text.startsWith('/') &&
			payload.files.length === 0 &&
			payload.images.length === 0 &&
			acpClient?.isConnected === true;

		try {
			if (overAcp && acpClient) {
				const blocks = [{ type: 'text', text }];
				await acpClient.prompt(sid, blocks);
				// Turn completed via ACP - finalize UI state
				streaming = false;
				activePhase = 'idle';
				activePhaseLabel = '';
				phaseStartedAt = 0;
				elapsedSeconds = 0;
				activeToolRun = null;
				// The user may have switched sessions mid-turn: never append
				// this turn's partial reply into another session's transcript.
				if (streamingDelta && activeSessionId === sid) {
					messages = [
						...messages,
						{
							id: `asst-${Date.now()}`,
							role: 'assistant',
							content: streamingDelta,
							tool_events: [...activeToolEvents],
							timestamp: new Date().toISOString()
						}
					];
				}
				activeToolEvents = [];
				streamingDelta = '';
				refreshGitDiff();
				refreshGatewayStatus();
				webApi.listSessions().then((list) => {
					sessions = list;
				});
			} else {
				// Empty prompt (regenerate/branch) or no ACP: use REST
				await webApi.streamMessage(sid, text, (ev) => applyStreamEvent(ev, sid), {
					attachments: payload.files.map((path) => ({ path })),
					images: payload.images,
					expected_plan_revision: payload.expected_plan_revision
				});
			}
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
			acpPermissionOptions.clear();
			// The socket died mid-turn: onClose's resync was skipped while the
			// turn was streaming, so recover the server transcript now.
			if (overAcp && !acp?.isConnected && sid) {
				await resyncSession(sid);
			}
		}
	}

	async function handleEditResend(index: number, newPrompt: string) {
		const sid = activeSessionId;
		if (!sid) return;
		const trimmed = newPrompt.trim();
		if (!trimmed) return;
		editingIndex = null;
		editingContent = '';
		streaming = true;
		try {
			await webApi.streamMessage(sid, trimmed, (ev) => {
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
								reason: ev.reason,
								arguments: ev.arguments,
								diff: ev.diff,
								file_path: ev.file_path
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
							exit_code: ev.exit_code,
							diff: ev.diff,
							file_path: ev.file_path,
							timestamp: new Date().toISOString()
						};
						activeToolEvents = [...activeToolEvents, exec];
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
					case 'plan_updated':
						activePlan = {
							explanation: ev.explanation ?? null,
							steps: ev.steps,
							plan_revision: ev.plan_revision ?? 0
						};
						break;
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
								tool_events: [...activeToolEvents],
								timestamp: new Date().toISOString()
							}
						];
						activeToolEvents = [];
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
			}, { edit_message_index: index });
			await selectSession(sid);
		} catch (err) {
			streamError = err instanceof Error ? err.message : 'Edit & resend failed';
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

	async function handleRegenerate(index: number) {
		const sid = activeSessionId;
		if (!sid) return;
		streaming = true;
		try {
			await webApi.streamMessage(sid, '', (ev) => {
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
								reason: ev.reason,
								arguments: ev.arguments,
								diff: ev.diff,
								file_path: ev.file_path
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
							exit_code: ev.exit_code,
							diff: ev.diff,
							file_path: ev.file_path,
							timestamp: new Date().toISOString()
						};
						activeToolEvents = [...activeToolEvents, exec];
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
					case 'plan_updated':
						activePlan = {
							explanation: ev.explanation ?? null,
							steps: ev.steps,
							plan_revision: ev.plan_revision ?? 0
						};
						break;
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
								tool_events: [...activeToolEvents],
								timestamp: new Date().toISOString()
							}
						];
						activeToolEvents = [];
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
			}, { regenerate_message_index: index });
			await selectSession(sid);
		} catch (err) {
			streamError = err instanceof Error ? err.message : 'Regenerate failed';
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

	async function handleFork(index: number) {
		const sid = activeSessionId;
		if (!sid) return;
		try {
			const forked = await webApi.forkSession(sid, { message_index: index });
			sessions = await webApi.listSessions();
			await selectSession(forked.id);
		} catch (err) {
			streamError = err instanceof Error ? err.message : 'Fork failed';
		}
	}

	async function handleSwitchBranch(messageIndex: number, targetBranch: number) {
		const sid = activeSessionId;
		if (!sid) return;
		try {
			const detail = await webApi.switchBranch(sid, messageIndex, targetBranch);
			messages = detail.messages;
		} catch (err) {
			streamError = err instanceof Error ? err.message : 'Branch switch failed';
		}
	}

	async function decideApproval(approvalId: string, approved: boolean) {
		try {
			if (approvalId.startsWith('acp-')) {
				const requestId = Number(approvalId.slice(4));
				// Answer with an option the request actually offered, preferring
				// the one-shot kind over an always-allow/always-reject.
				const options = acpPermissionOptions.get(requestId) ?? [];
				const wanted = approved ? 'allow' : 'reject';
				// Never pick an arbitrary option: for a rejection that could
				// be an allow option, turning Deny into an approval. An
				// unoffered plain id fails closed on the server.
				const optionId =
					options.find((o) => o.kind === `${wanted}_once`)?.optionId ??
					options.find((o) => o.kind?.startsWith(wanted))?.optionId ??
					options.find((o) => o.optionId.includes(wanted))?.optionId ??
					wanted;
				// Keep the card (and its options) when the socket is gone:
				// nothing was answered, so a retry can still use them.
				const sent = acp?.respondPermission(requestId, optionId);
				if (!sent) return;
				acpPermissionOptions.delete(requestId);
			} else {
				await webApi.resolveApproval(approvalId, approved);
			}
			pendingApprovals = pendingApprovals.filter((p) => p.approval_id !== approvalId);
		} catch (e) {
			console.error('Failed to resolve approval', e);
		}
	}

	async function cancelTurn() {
		if (!activeSessionId) return;
		try {
			if (acp?.isConnected && activeSessionId && acp.cancel(activeSessionId)) {
				// Sent over ACP.
			} else {
				await webApi.cancelSession(activeSessionId);
			}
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
				<label class="mt-2 flex items-center gap-2 text-xs text-zinc-400 cursor-pointer select-none">
					<input type="checkbox" data-testid="worktree-toggle" bind:checked={createInWorktree} class="rounded border-zinc-700 bg-zinc-900" />
					<span>Run in Git Worktree</span>
				</label>
			</div>

			<SessionSidebar {sessions} {activeSessionId} onSelectSession={selectSession} />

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
		<main class="flex-1 flex flex-col min-w-0 min-h-0">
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
						data-testid="workflows-btn"
						class="flex items-center gap-2 px-3 py-1.5 rounded-full bg-[var(--surface-container)] text-[var(--on-surface-variant)] text-xs font-medium hover:bg-[var(--surface-container-high)] transition-colors cursor-pointer"
						onclick={() => { workflowsOpen = true; }}
					>
						<span class="material-symbols-outlined" style="font-size: 16px">workflow</span>
						<span>Workflows</span>
					</button>
					<button
						type="button"
						data-testid="subagents-btn"
						class="flex items-center gap-2 px-3 py-1.5 rounded-full bg-[var(--surface-container)] text-[var(--on-surface-variant)] text-xs font-medium hover:bg-[var(--surface-container-high)] transition-colors cursor-pointer"
						onclick={() => { subagentsOpen = true; }}
					>
						<span class="material-symbols-outlined" style="font-size: 16px">groups</span>
						<span>Subagents</span>
					</button>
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

			<div class="relative flex-1 min-h-0 flex flex-col">
				<div
					bind:this={transcriptEl}
					data-testid="chat-transcript"
					onscroll={handleTranscriptScroll}
					class="flex-1 overflow-y-auto p-6 space-y-4"
				>
					{#if messages.length === 0 && !streaming}
						<div class="h-full flex items-center justify-center">
							<p class="text-sm text-[var(--on-surface-variant)]">
								Ask HyperCode to inspect, edit, or test files in your local workspace.
							</p>
						</div>
					{/if}

					{#each messages as msg, msgIndex (msg.id)}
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
							<div
								data-testid="chat-message"
								data-role={msg.role}
								data-index={msgIndex}
								class="group flex {msg.role === 'user' ? 'justify-end' : 'justify-start'}"
							>
								<div
									class="max-w-2xl rounded-xl px-4 py-3 text-sm {msg.role === 'user'
										? 'bg-[var(--primary)]/15 text-[var(--on-surface)]'
										: 'bg-[var(--surface-container-lowest)] border border-[var(--ghost-border)] text-[var(--on-surface)]'}"
								>
									<p class="text-[10px] uppercase tracking-wider text-[var(--on-surface-variant)] mb-1">
										{msg.role}
									</p>
									{#if editingIndex === msgIndex && msg.role === 'user'}
										<div class="space-y-2">
											<textarea
												data-testid="edit-message-input"
												bind:value={editingContent}
												class="w-full min-h-[60px] rounded-lg border border-[var(--outline)] bg-[var(--surface)] px-3 py-2 text-sm text-[var(--on-surface)] focus:outline-none focus:ring-2 focus:ring-[var(--primary)]"
												placeholder="Edit your message..."
											></textarea>
											<div class="flex gap-2">
												<button
													data-testid="edit-message-submit"
													class="px-3 py-1.5 rounded-lg bg-[var(--primary)] text-[var(--on-primary)] text-xs font-medium hover:bg-[var(--primary)]/90 cursor-pointer"
													onclick={() => handleEditResend(msgIndex, editingContent)}
												>
													Save & Resend
												</button>
												<button
													data-testid="edit-message-cancel"
													class="px-3 py-1.5 rounded-lg bg-[var(--surface-container)] text-[var(--on-surface-variant)] text-xs font-medium hover:bg-[var(--surface-container)]/80 cursor-pointer"
													onclick={() => { editingIndex = null; editingContent = ''; }}
												>
													Cancel
												</button>
											</div>
										</div>
									{:else}
										{#if msg.role === 'user' && (msg.attachments?.length || msg.image_names?.length)}
										<div class="flex flex-wrap gap-1.5 mb-2">
											{#each msg.attachments ?? [] as path}
												<span class="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-[var(--surface-container)] text-[10px] font-mono text-[var(--on-surface-variant)]">
													<span class="material-symbols-outlined" style="font-size: 12px">attach_file</span>
													<span class="truncate max-w-[120px]">{path}</span>
												</span>
											{/each}
											{#each msg.image_names ?? [] as name}
												<span class="inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-[var(--surface-container)] text-[10px] font-mono text-[var(--on-surface-variant)]">
													<span class="material-symbols-outlined" style="font-size: 12px">image</span>
													<span class="truncate max-w-[120px]">{name}</span>
												</span>
											{/each}
										</div>
									{/if}
									{#if msg.role === 'assistant' && msg.tool_events?.length}
										<div class="space-y-2 mb-2">
											{#each msg.tool_events as ev}
												<ToolCallCard
													toolName={ev.tool_name}
													argumentsJson={ev.arguments}
													output={ev.output}
													isError={ev.is_error}
													exitCode={ev.exit_code}
													diff={ev.diff}
													filePath={ev.file_path}
												/>
											{/each}
										</div>
									{/if}
									{#if msg.role === 'assistant'}
										<RichMarkdown content={msg.content} {theme} />
									{:else}
										<div class="whitespace-pre-wrap break-words font-sans">{msg.content}</div>
									{/if}
								{/if}
							</div>
						</div>
						<div class="flex {msg.role === 'user' ? 'justify-end' : 'justify-start'}">
							<MessageActionBar
								role={msg.role}
								content={msg.content}
								branchIndex={msg.branch_index}
								branchCount={msg.branch_count}
								disabled={streaming}
								onEdit={() => {
									editingIndex = msgIndex;
									editingContent = msg.content;
								}}
								onRegenerate={() => handleRegenerate(msgIndex)}
								onFork={() => handleFork(msgIndex)}
								onSwitchBranch={(branchIdx) => handleSwitchBranch(msgIndex, branchIdx)}
							/>
						</div>
					{/if}
				{/each}

					{#if activeToolEvents.length > 0}
						<div class="space-y-2 max-w-2xl">
							{#each activeToolEvents as ev}
								<ToolCallCard
									toolName={ev.tool_name}
									argumentsJson={ev.arguments}
									output={ev.output}
									isError={ev.is_error}
									exitCode={ev.exit_code}
									diff={ev.diff}
									filePath={ev.file_path}
								/>
							{/each}
						</div>
					{/if}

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
						<ToolCallCard
							toolName={req.tool_name}
							argumentsJson={req.arguments ?? ''}
							diff={req.diff}
							filePath={req.file_path}
							approval={{ approval_id: req.approval_id, reason: req.reason, preview: req.preview }}
							onApprove={(id) => decideApproval(id, true)}
							onDeny={(id) => decideApproval(id, false)}
						/>
					{/each}

					{#if streamError}
						<div class="p-3 rounded-lg bg-[var(--error-container)]/30 text-xs text-[var(--error)]">
							{streamError}
						</div>
					{/if}
				</div>

				{#if showJumpToLatest}
					<button
						type="button"
						data-testid="jump-to-latest"
						onclick={jumpToLatest}
						class="absolute bottom-4 left-1/2 -translate-x-1/2 z-20 px-3.5 py-1.5 rounded-full bg-[var(--primary)] text-white text-xs font-medium shadow-lg hover:opacity-90 transition-opacity cursor-pointer flex items-center gap-1.5"
					>
						<span>Jump to latest ↓</span>
					</button>
				{/if}
			</div>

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

			{#if acpReconnecting}
				<div
					data-testid="acp-reconnecting"
					class="mx-4 mb-2 px-3 py-2 rounded-lg bg-[var(--surface-container)] text-xs text-[var(--on-surface-variant)] flex items-center gap-2"
				>
					<span>ACP connection lost - replies continue over REST.</span>
					<button
						type="button"
						class="underline cursor-pointer"
						onclick={() => connectAcp()}
					>
						Reconnect
					</button>
				</div>
			{/if}

			<PlanBar
				plan={activePlan}
				showExecute={activeUiMode === 'plan'}
				onExecute={(rev?: number) => handleExecutePlan(rev)}
			/>

			<Composer
				{streaming}
				{slashCommands}
				{activeSessionId}
				{activeUiMode}
				{commandPaletteOpen}
				onModeChange={handleModeChange}
				onSend={handleComposerSend}
				onCancel={cancelTurn}
			/>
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
					{#if activeWorktree}
						<div data-testid="worktree-bar" class="mb-3 p-3 rounded-lg bg-[var(--primary)]/10 border border-[var(--primary)]/30">
							<div class="flex items-center justify-between mb-2">
								<span class="text-xs font-medium text-[var(--primary)]">Worktree: {activeWorktree.branch}</span>
							</div>
							<div class="flex gap-2">
								<button
									data-testid="worktree-accept-btn"
									type="button"
									class="px-3 py-1.5 rounded-full bg-[var(--primary)] text-white text-xs font-medium hover:bg-[var(--primary)]/90 transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
									disabled={worktreeBusy}
									onclick={handleAcceptWorktree}
								>
									Accept / Merge
								</button>
								<button
									data-testid="worktree-discard-btn"
									type="button"
									class="px-3 py-1.5 rounded-full bg-[var(--surface-container)] text-[var(--on-surface-variant)] text-xs font-medium hover:bg-[var(--surface-container-high)] transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
									disabled={worktreeBusy}
									onclick={handleDiscardWorktree}
								>
									Discard Worktree
								</button>
							</div>
						</div>
					{/if}
					{#if worktreeNotice}
						<div data-testid="worktree-notice" class="mb-3 p-2 rounded bg-[var(--success)]/10 border border-[var(--success)]/30 text-xs text-[var(--success)]">
							{worktreeNotice}
						</div>
					{/if}
					<div data-testid="verification-gates-section" class="mb-3">
						<div class="flex items-center justify-between mb-2">
							<span class="text-xs font-medium text-[var(--on-surface-variant)]">Verification Gates</span>
							<button
								data-testid="run-verify-btn"
								type="button"
								class="px-3 py-1.5 rounded-full bg-[var(--surface-container)] text-[var(--on-surface-variant)] text-xs font-medium hover:bg-[var(--surface-container-high)] transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
								disabled={verifying}
								onclick={handleRunVerify}
							>
								{verifying ? 'Verifying...' : 'Verify'}
							</button>
						</div>
						{#if gateResults.length > 0}
							<div class="flex flex-wrap gap-1 mb-2">
								{#each gateResults as gate}
									<span
										data-testid="gate-badge"
										class="inline-flex items-center gap-1 px-2 py-1 rounded-full text-[10px] font-medium {gate.passed
											? 'bg-[var(--success)]/15 text-[var(--success)]'
											: 'bg-[var(--error)]/15 text-[var(--error)]'}"
									>
										{gate.name} {gate.passed ? 'PASS' : 'FAIL'} {gate.duration_ms}ms
									</span>
								{/each}
							</div>
						{/if}
						{#if gateResults.some((g) => !g.passed)}
							<button
								data-testid="launch-repair-btn"
								type="button"
								class="px-3 py-1.5 rounded-full bg-[var(--primary)] text-white text-xs font-medium hover:bg-[var(--primary)]/90 transition-colors cursor-pointer"
								onclick={handleLaunchRepairTurn}
							>
								Launch Repair Turn
							</button>
						{/if}
					</div>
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
							<ToolCallCard
								toolName={log.tool_name}
								argumentsJson={log.arguments}
								output={log.output}
								isError={log.is_error}
								exitCode={log.exit_code}
								diff={log.diff}
								filePath={log.file_path}
							/>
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
	<WorkflowsPanel
		open={workflowsOpen}
		onClose={() => { workflowsOpen = false; }}
		onRunPrompt={(prompt) => handleComposerSend({ prompt, files: [], images: [] })}
	/>
	<SubagentsPanel
		sessionId={activeSessionId ?? ''}
		open={subagentsOpen}
		onClose={() => { subagentsOpen = false; }}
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
	<OnboardingModal
		bind:open={onboardingOpen}
		probe={onboardingProbe}
		onComplete={async () => {
			info = await webApi.getInfo();
			await handleRefreshModels();
		}}
		onOpenSettings={() => {
			onboardingOpen = false;
			settingsOpen = true;
		}}
		onOpenGateway={() => {
			onboardingOpen = false;
			gatewayModalOpen = true;
		}}
	/>
{/if}
