import type {
	AgentUiMode,
	CheckpointsResponse,
	CommandsResponse,
	CompletionsResponse,
	ConnectGatewayRequest,
	DiffScope,
	FileAttachmentInput,
	FilesListResponse,
	GatewayStatus,
	GitDiffResponse,
	ImageAttachmentInput,
	McpServerActionResponse,
	McpServerConfigInput,
	McpServersResponse,
	McpServerView,
	McpToolInfo,
	McpToolsResponse,
	OnboardingProbeResponse,
	RedactedConfigView,
	RenderWorkflowResponse,
	RewindResponse,
	ScopedDiffResponse,
	SetModeResponse,
	SessionDetail,
	SessionSummary,
	SubagentEntry,
	SubagentSummary,
	SwitchModelResponse,
	UpdateConfigRequest,
	VerifySessionResponse,
	WebInfo,
	WebModelsResponse,
	WebStreamEvent,
	WorkflowsResponse
} from './types';

async function fetchJson<T>(path: string, init?: RequestInit): Promise<T> {
	const res = await fetch(path, {
		...init,
		credentials: 'include',
		headers: {
			'Content-Type': 'application/json',
			...(init?.headers ?? {})
		}
	});
	if (!res.ok) {
		const text = await res.text().catch(() => res.statusText);
		throw new Error(`${res.status}: ${text}`);
	}
	return (await res.json()) as T;
}

export const webApi = {
	authenticate: (token: string) =>
		fetchJson<{ authenticated: boolean }>('/api/auth', {
			method: 'POST',
			body: JSON.stringify({ token })
		}),

	listModels: (refresh = false) =>
		fetchJson<WebModelsResponse>(refresh ? '/api/models?refresh=true' : '/api/models'),

	switchSessionModel: (sessionId: string, model: string) =>
		fetchJson<SwitchModelResponse>(`/api/sessions/${encodeURIComponent(sessionId)}/model`, {
			method: 'PUT',
			body: JSON.stringify({ model })
		}),

	setSessionMode: (sessionId: string, mode: AgentUiMode) =>
		fetchJson<SetModeResponse>(`/api/sessions/${encodeURIComponent(sessionId)}/mode`, {
			method: 'PUT',
			body: JSON.stringify({ mode })
		}),

	getSessionDiff: (sessionId: string, scope: DiffScope = 'uncommitted') =>
		fetchJson<ScopedDiffResponse>(
			`/api/sessions/${encodeURIComponent(sessionId)}/diff?scope=${encodeURIComponent(scope)}`
		),

	getInfo: () => fetchJson<WebInfo>('/api/info'),

	getCommands: () => fetchJson<CommandsResponse>('/api/commands'),

	getCompletions: (q: string, cursor?: number, sessionId?: string) => {
		const params = new URLSearchParams({ q });
		if (cursor !== undefined) params.set('cursor', String(cursor));
		if (sessionId) params.set('session_id', sessionId);
		return fetchJson<CompletionsResponse>(`/api/completions?${params.toString()}`);
	},

	listSessions: () => fetchJson<SessionSummary[]>('/api/sessions'),

	createSession: (
		titleOrOpts?:
			| string
			| { title?: string; worktree?: boolean; worktree_name?: string; max_cost_usd?: number }
	) =>
		fetchJson<SessionSummary>('/api/sessions', {
			method: 'POST',
			body: JSON.stringify(
				typeof titleOrOpts === 'string' ? { title: titleOrOpts } : (titleOrOpts ?? {})
			)
		}),

	getSession: (id: string) =>
		fetchJson<SessionDetail>(`/api/sessions/${encodeURIComponent(id)}`),

	cancelSession: (id: string) =>
		fetchJson<{ cancelled: boolean }>(`/api/sessions/${encodeURIComponent(id)}/cancel`, {
			method: 'POST'
		}),

	resolveApproval: (approvalId: string, approved: boolean) =>
		fetchJson<{ resolved: boolean; approved: boolean }>(
			`/api/approvals/${encodeURIComponent(approvalId)}`,
			{
				method: 'POST',
				body: JSON.stringify({ approved })
			}
		),

	getGitDiff: () => fetchJson<GitDiffResponse>('/api/git/diff'),
	getConfig: () => fetchJson<RedactedConfigView>('/api/config'),
	updateConfig: (payload: UpdateConfigRequest) =>
		fetchJson<RedactedConfigView>('/api/config', {
			method: 'PUT',
			body: JSON.stringify(payload)
		}),
	getGatewayStatus: () => fetchJson<GatewayStatus>('/api/gateway/status'),
	connectGateway: (payload: ConnectGatewayRequest) =>
		fetchJson<GatewayStatus>('/api/gateway/connect', {
			method: 'POST',
			body: JSON.stringify(payload)
		}),

	// MCP management
	listMcpServers: () => fetchJson<McpServersResponse>('/api/mcp/servers'),
	addMcpServer: (config: McpServerConfigInput) =>
		fetchJson<McpServerView>('/api/mcp/servers', {
			method: 'POST',
			body: JSON.stringify(config)
		}),
	removeMcpServer: (name: string) =>
		fetchJson<{ removed: boolean }>(`/api/mcp/servers/${encodeURIComponent(name)}`, {
			method: 'DELETE'
		}),
	loadMcpServer: (name: string) =>
		fetchJson<McpServerActionResponse>(
			`/api/mcp/servers/${encodeURIComponent(name)}/load`,
			{ method: 'POST' }
		),
	unloadMcpServer: (name: string) =>
		fetchJson<McpServerActionResponse>(
			`/api/mcp/servers/${encodeURIComponent(name)}/unload`,
			{ method: 'POST' }
		),
	reloadMcpServer: (name: string) =>
		fetchJson<McpServerActionResponse>(
			`/api/mcp/servers/${encodeURIComponent(name)}/reload`,
			{ method: 'POST' }
		),
	setMcpCatalogMode: (enabled: boolean) =>
		fetchJson<{ catalog_mode: boolean }>('/api/mcp/catalog-mode', {
			method: 'POST',
			body: JSON.stringify({ enabled })
		}),
	listMcpTools: (server?: string) =>
		fetchJson<McpToolsResponse>(
			server
				? `/api/mcp/tools?server=${encodeURIComponent(server)}`
				: '/api/mcp/tools'
		),

	listFiles: (q?: string, limit?: number) => {
		const params = new URLSearchParams();
		if (q) params.set('q', q);
		if (limit !== undefined) params.set('limit', String(limit));
		const qs = params.toString();
		return fetchJson<FilesListResponse>(qs ? `/api/files?${qs}` : '/api/files');
	},

	probeOnboarding: () => fetchJson<OnboardingProbeResponse>('/api/onboarding/probe'),

	listCheckpoints: (sessionId: string) =>
		fetchJson<CheckpointsResponse>(
			`/api/sessions/${encodeURIComponent(sessionId)}/checkpoints`
		),

	rewindSession: (
		sessionId: string,
		payload?: { turn?: number; scope?: 'both' | 'files' | 'conversation' }
	) =>
		fetchJson<RewindResponse>(
			`/api/sessions/${encodeURIComponent(sessionId)}/rewind`,
			{
				method: 'POST',
				body: JSON.stringify(payload ?? {})
			}
		),

	forkSession: (
		sessionId: string,
		payload?: { message_index?: number; turn?: number }
	) =>
		fetchJson<SessionSummary>(
			`/api/sessions/${encodeURIComponent(sessionId)}/fork`,
			{
				method: 'POST',
				body: JSON.stringify(payload ?? {})
			}
		),

	switchBranch: (
		sessionId: string,
		messageIndex: number,
		branchIndex: number
	) =>
		fetchJson<SessionDetail>(
			`/api/sessions/${encodeURIComponent(sessionId)}/branches/switch`,
			{
				method: 'POST',
				body: JSON.stringify({
					message_index: messageIndex,
					branch_index: branchIndex
				})
			}
		),

	async streamMessage(
		sessionId: string,
		prompt: string,
		onEvent: (ev: WebStreamEvent) => void,
		options?: {
			attachments?: FileAttachmentInput[];
			images?: ImageAttachmentInput[];
			edit_message_index?: number;
			regenerate_message_index?: number;
			expected_plan_revision?: number;
		}
	): Promise<void> {
		const body: Record<string, unknown> = {
			prompt,
			attachments: options?.attachments ?? [],
			images: (options?.images ?? []).map(({ name, mime_type, data_url }) => ({
				name,
				mime_type,
				data_url
			}))
		};
		if (options?.edit_message_index !== undefined) {
			body.edit_message_index = options.edit_message_index;
		}
		if (options?.regenerate_message_index !== undefined) {
			body.regenerate_message_index = options.regenerate_message_index;
		}
		if (options?.expected_plan_revision !== undefined) {
			body.expected_plan_revision = options.expected_plan_revision;
		}
		const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}/messages`, {
			method: 'POST',
			credentials: 'include',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify(body)
		});
		if (!res.ok || !res.body) {
			const text = await res.text().catch(() => res.statusText);
			throw new Error(`${res.status}: ${text}`);
		}

		const reader = res.body.getReader();
		const decoder = new TextDecoder();
		let buffer = '';
		let finished = false;

		while (!finished) {
			const { value, done } = await reader.read();
			if (done) break;
			buffer += decoder.decode(value, { stream: true });

			let sepIdx: number;
			while ((sepIdx = buffer.indexOf('\n\n')) !== -1) {
				const frame = buffer.slice(0, sepIdx);
				buffer = buffer.slice(sepIdx + 2);
				for (const line of frame.split('\n')) {
					if (line.startsWith('data:')) {
						const payload = line.slice(5).trim();
						if (!payload) continue;
						try {
							const ev = JSON.parse(payload) as WebStreamEvent;
							onEvent(ev);
							if (ev.type === 'turn_completed' || ev.type === 'error') {
								finished = true;
								break;
							}
						} catch {
							// Ignore non-JSON keepalive frames
						}
					}
				}
				if (finished) break;
			}
		}
		if (finished) {
			await reader.cancel().catch(() => {});
		}
	},

	acceptWorktree: (sessionId: string) =>
		fetchJson<{ merged: boolean; branch: string; output: string }>(
			`/api/sessions/${encodeURIComponent(sessionId)}/worktree/accept`,
			{ method: 'POST' }
		),

	discardWorktree: (sessionId: string) =>
		fetchJson<{ discarded: boolean; branch: string }>(
			`/api/sessions/${encodeURIComponent(sessionId)}/worktree/discard`,
			{ method: 'POST' }
		),

	verifySession: (sessionId: string) =>
		fetchJson<VerifySessionResponse>(
			`/api/sessions/${encodeURIComponent(sessionId)}/verify`,
			{ method: 'POST', body: JSON.stringify({}) }
		),

	setSessionCostLimit: (sessionId: string, maxCostUsd: number | null) =>
		fetchJson<{ session_id: string; max_cost_usd: number | null }>(
			`/api/sessions/${encodeURIComponent(sessionId)}/cost-limit`,
			{ method: 'PUT', body: JSON.stringify({ max_cost_usd: maxCostUsd }) }
		),

	listWorkflows: () => fetchJson<WorkflowsResponse>('/api/workflows'),

	renderWorkflow: (name: string, params: Record<string, string>) =>
		fetchJson<RenderWorkflowResponse>(
			`/api/workflows/${encodeURIComponent(name)}/render`,
			{ method: 'POST', body: JSON.stringify({ params }) }
		),

	// HYP-151 Part 3: Subagent visibility
	listSessionSubagents: (sessionId: string) =>
		fetchJson<SubagentSummary[]>(
			`/api/sessions/${encodeURIComponent(sessionId)}/subagents`
		),
	getSessionSubagent: (sessionId: string, subagentId: string) =>
		fetchJson<SubagentEntry>(
			`/api/sessions/${encodeURIComponent(sessionId)}/subagents/${encodeURIComponent(subagentId)}`
		)
};
