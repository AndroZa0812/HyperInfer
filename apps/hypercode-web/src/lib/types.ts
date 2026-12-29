export interface WebInfo {
	workspace: string;
	git_branch: string | null;
	model: string;
	approval_mode: string;
	sandbox: string;
	version: string;
}

export interface WebToolExecution {
	tool_name: string;
	arguments: string;
	output: string;
	is_error: boolean;
	timestamp: string;
	exit_code?: number;
	diff?: string;
	file_path?: string;
}

export interface WebChatMessage {
	id: string;
	role: string;
	content: string;
	timestamp: string;
	tool_events?: WebToolExecution[];
	command?: string;
	is_error?: boolean;
	attachments?: string[];
	image_names?: string[];
	branch_index?: number;
	branch_count?: number;
}

export interface SubagentStatusEntry {
	id: string;
	role: string;
	status: string;
	summary: string;
	updated_at: string;
}

export type PlanStepStatus = 'pending' | 'in_progress' | 'completed' | 'skipped' | 'failed';
export type PlanPriority = 'high' | 'medium' | 'low';

export interface PlanStep {
	content: string;
	status: PlanStepStatus;
	priority?: PlanPriority;
}

export interface PlanState {
	explanation?: string | null;
	steps: PlanStep[];
	plan_revision?: number;
}

// HYP-151 Part 3: Subagent visibility types (match crates/hypercode/src/subagent_registry.rs)
export type SubagentStatus =
	| { type: 'running' }
	| { type: 'completed'; steps: number; is_error: boolean }
	| { type: 'cancelled' };

export type SubagentTranscriptItem =
	| { type: 'prompt'; text: string }
	| { type: 'assistant_text'; text: string }
	| {
			type: 'tool_call';
			tool_call_id: string;
			name: string;
			target: string;
			output: string | null;
			is_error: boolean;
			done: boolean;
	  }
	| { type: 'error'; message: string };

export interface SubagentEntry {
	id: string;
	role: string;
	profile: string;
	model: string;
	isolation: string;
	status: SubagentStatus;
	current_tool: string | null;
	started_at_ms: number;
	completed_at_ms: number | null;
	transcript: SubagentTranscriptItem[];
}

export interface SubagentSummary {
	id: string;
	role: string;
	profile: string;
	model: string;
	isolation: string;
	status: string;
	current_tool: string | null;
	started_at_ms: number;
	completed_at_ms: number | null;
	transcript_len: number;
}

export interface PendingApprovalInfo {
	approval_id: string;
	/// ACP cards only: the tool-call id, used to clear cards resolved
	/// server-side (the JSON-RPC request id is in `approval_id`).
	tool_call_id?: string;
	session_id: string;
	tool_name: string;
	preview: string;
	reason: string;
	arguments?: string;
	diff?: string;
	file_path?: string;
}

export interface SessionSummary {
	id: string;
	title: string;
	created_at: string;
	message_count: number;
	running: boolean;
	model?: string;
	worktree?: WorktreeInfo | null;
	max_cost_usd?: number | null;
}

export interface SessionDetail {
	id: string;
	title: string;
	created_at: string;
	running: boolean;
	messages: WebChatMessage[];
	command_logs: WebToolExecution[];
	subagents: SubagentStatusEntry[];
	pending_approvals: PendingApprovalInfo[];
	model?: string;
	approval_mode?: string;
	branches?: BranchInfo[];
	worktree?: WorktreeInfo | null;
	max_cost_usd?: number | null;
	gate_results?: GateResult[];
	plan?: PlanState | null;
}

export interface BranchInfo {
	message_index: number;
	active_branch: number;
	total_branches: number;
}

export interface TurnCheckpoint {
	turn_index: number;
	timestamp: string;
	tree_sha?: string | null;
	backup_dir?: string | null;
	history_len: number;
	modified_files: string[];
	prompt_preview?: string | null;
}

export interface CheckpointsResponse {
	checkpoints: TurnCheckpoint[];
	is_git_repo: boolean;
}

export interface RewindResult {
	target_turn: number;
	scope: 'both' | 'files' | 'conversation';
	restored_files: string[];
	removed_files: string[];
	truncated_messages: number;
	new_history_len: number;
}

export interface RewindResponse {
	result: RewindResult;
	message_count: number;
}

export interface GitFileStatus {
	path: string;
	status: string;
}

export interface GitDiffResponse {
	branch: string | null;
	files: GitFileStatus[];
	diff: string;
}

export interface ProviderSecretStatus {
	configured: boolean;
	source: 'env' | 'file' | 'none' | string;
	masked_key: string | null;
}

export interface RedactedProviders {
	openai: ProviderSecretStatus;
	anthropic: ProviderSecretStatus;
	gemini: ProviderSecretStatus;
	antigravity: ProviderSecretStatus;
	local: ProviderSecretStatus;
	gateway: ProviderSecretStatus;
	custom: ProviderSecretStatus;
}

export interface RedactedConfigView {
	default_model: string | null;
	editor_model: string | null;
	compaction_model: string | null;
	approval_mode: string;
	local_url: string | null;
	gateway_url: string | null;
	custom_base_url: string | null;
	providers: RedactedProviders;
}

export interface UpdateConfigRequest {
	default_model?: string;
	editor_model?: string;
	compaction_model?: string;
	approval_mode?: string;
	local_url?: string;
	gateway_url?: string;
	custom_base_url?: string;
	openai_api_key?: string;
	anthropic_api_key?: string;
	gemini_api_key?: string;
	antigravity_api_key?: string;
	local_api_key?: string;
	gateway_api_key?: string;
	custom_api_key?: string;
}

export interface DiscoveredModelInfo {
	id: string;
	provider: string;
	display_name?: string | null;
	context_window?: number | null;
	max_output_tokens?: number | null;
	source: string;
}

export interface WebModelsResponse {
	models: DiscoveredModelInfo[];
	warnings: string[];
	cached: boolean;
	active_model: string;
}

export interface SwitchModelResponse {
	session_id: string;
	model: string;
}

export interface SlashCommandInfo {
	name: string;
	aliases: string[];
	description: string;
	usage: string;
}

export interface CommandsResponse {
	commands: SlashCommandInfo[];
}

export interface GatewayModelEntry {
	id: string;
	provider?: string;
	context_window?: number;
	input_cost_per_1m?: number;
	output_cost_per_1m?: number;
}

export interface RolePreset {
	id: string;
	name: string;
	description: string;
	architect_model: string;
	editor_model: string;
	compaction_model: string;
}

export interface GatewayStatus {
	connected: boolean;
	configured: boolean;
	gateway_url?: string;
	masked_key?: string;
	mode?: string;
	pii_redaction_active: boolean;
	budget_remaining_cents?: number;
	budget_limit_cents?: number;
	total_cost_cents?: number;
	rpm_remaining?: number;
	tpm_remaining?: number;
	fleet_dashboard_url?: string;
	models: GatewayModelEntry[];
	presets: RolePreset[];
	error?: string;
}

export interface ConnectGatewayRequest {
	gateway_url: string;
	api_key: string;
	default_model?: string;
	editor_model?: string;
	compaction_model?: string;
}

export type WebStreamEvent =
	| { type: 'turn_started'; session_id: string; prompt: string }
	| { type: 'step_started'; step: number }
	| { type: 'assistant_delta'; text: string }
	| { type: 'phase_changed'; phase: string; label: string; detail?: string }
	| { type: 'tool_started'; tool_name: string; target: string; arguments: string }
	| {
			type: 'tool_approval_required';
			approval_id: string;
			tool_name: string;
			preview: string;
			reason: string;
			arguments?: string;
			diff?: string;
			file_path?: string;
	  }
	| {
			type: 'tool_approval_resolved';
			approval_id: string;
			tool_name: string;
			approved: boolean;
			reason: string;
	  }
	| {
			type: 'tool_executed';
			tool_name: string;
			arguments: string;
			output: string;
			is_error: boolean;
			exit_code?: number;
			diff?: string;
			file_path?: string;
	  }
	| {
			type: 'subagent_update';
			id: string;
			role: string;
			status: string;
			summary: string;
	  }
	| {
			type: 'plan_updated';
			explanation?: string | null;
			steps: PlanStep[];
			plan_revision?: number;
	  }
	| { type: 'context_compacted'; tokens_before: number; tokens_after: number }
	| {
			type: 'command_result';
			command: string;
			output: string;
			is_error: boolean;
			cleared: boolean;
			model?: string;
			approval_mode?: string;
			tokens_before?: number;
			tokens_after?: number;
	  }
	| {
			type: 'turn_completed';
			final_response: string;
			steps_taken: number;
			input_tokens: number;
			output_tokens: number;
	  }
	| {
			type: 'verification_gates_completed';
			results: GateResult[];
			all_passed: boolean;
			repair_prompt?: string | null;
	  }
	| {
			type: 'cost_limit_exceeded';
			current_cost_usd: number;
			max_cost_usd: number;
	  }
	| { type: 'error'; message: string };

// MCP types (match crates/hypercode/src/web_mcp.rs & mcp/config.rs)
export type McpConnectionStatus =
	| { state: 'connected' }
	| { state: 'disconnected' }
	| { state: 'error'; message: string };

export interface McpServerView {
	name: string;
	transport_type: 'stdio' | 'streamable_http' | 'sse' | 'gateway';
	command?: string | null;
	args: string[];
	url?: string | null;
	env_masked: Record<string, string>;
	headers_masked: Record<string, string>;
	enabled: boolean;
	auto_load: boolean;
	status: McpConnectionStatus;
	tool_count: number;
}

export interface McpToolInfo {
	server: string;
	name: string;
	namespaced_name: string;
	description: string;
	input_schema: Record<string, unknown>;
}

export type McpTransportConfig =
	| { type: 'stdio'; command: string; args?: string[]; env?: Record<string, string> }
	| {
			type: 'streamable_http' | 'sse' | 'gateway';
			url: string;
			headers?: Record<string, string>;
	  };

export interface McpServerConfigInput {
	name: string;
	transport: McpTransportConfig;
	enabled?: boolean;
	auto_load?: boolean;
}

export interface McpServersResponse {
	servers: McpServerView[];
	catalog_mode: boolean;
	loaded_skills: string[];
}

export interface McpServerActionResponse {
	server: McpServerView;
	tools: McpToolInfo[];
}

export interface McpToolsResponse {
	tools: McpToolInfo[];
	catalog_mode: boolean;
	loaded_skills: string[];
}

export type CompletionKind = 'command' | 'argument' | 'model' | 'file' | 'directory';

export interface CompletionCandidate {
	value: string;
	label: string;
	description: string;
	kind: CompletionKind;
	replace_start: number;
	replace_end: number;
}

export interface CompletionsResponse {
	candidates: CompletionCandidate[];
}

export type AgentUiMode = 'build' | 'plan' | 'chat';

export type DiffScope = 'uncommitted' | 'last_turn' | 'branch';

export interface SetModeResponse {
	session_id: string;
	mode: string;
	approval_mode: string;
}

export interface ScopedDiffFile {
	path: string;
	status: string;
	additions: number;
	deletions: number;
	diff: string;
}

export interface ScopedDiffResponse {
	scope: DiffScope | string;
	files: ScopedDiffFile[];
	total_additions: number;
	total_deletions: number;
}

export interface FileAttachmentInput {
	path: string;
}

export interface ImageAttachmentInput {
	name: string;
	mime_type: string;
	data_url: string;
	size?: number;
}

export interface FilesListResponse {
	files: string[];
}

export interface DetectedRuntime {
	name: string;
	kind: string;
	base_url: string;
	reachable: boolean;
	models: string[];
	latency_ms: number;
}

export interface OnboardingProbeResponse {
	runtimes: DetectedRuntime[];
	any_provider_configured: boolean;
}

export interface WorktreeInfo {
	name: string;
	branch: string;
	base_branch: string;
	base_commit: string;
	repo_root: string;
	worktree_path: string;
}

export interface GateResult {
	name: string;
	command: string;
	passed: boolean;
	exit_code: number | null;
	stdout: string;
	stderr: string;
	duration_ms: number;
	timed_out: boolean;
}

export interface VerifySessionResponse {
	all_passed: boolean;
	results: GateResult[];
	repair_prompt?: string | null;
}

export interface WorkflowParam {
	name: string;
	description: string;
	required: boolean;
	default?: string | null;
}

export interface WorkflowTemplate {
	name: string;
	description: string;
	params: WorkflowParam[];
	prompt: string;
}

export interface WorkflowsResponse {
	workflows: WorkflowTemplate[];
}

export interface RenderWorkflowResponse {
	name: string;
	prompt: string;
}

// ACP (Agent Client Protocol) wire types — JSON-RPC 2.0 envelopes and session/update shapes.
// See docs/superpowers/specs/2026-12-20-acp-server-mode-design.md §3-§5.

export interface JsonRpcRequest {
	jsonrpc: '2.0';
	id: number;
	method: string;
	params?: unknown;
}

export interface JsonRpcResponse {
	jsonrpc: '2.0';
	id: number;
	result?: unknown;
	error?: { code: number; message: string; data?: unknown };
}

export interface JsonRpcNotification {
	jsonrpc: '2.0';
	method: string;
	params?: unknown;
}

export type JsonRpcMessage = JsonRpcRequest | JsonRpcResponse | JsonRpcNotification;

// Prompt block types (ACP spec)
export type PromptBlock =
	| { type: 'text'; text: string }
	| { type: 'resource'; resource: { uri: string; text?: string } }
	| { type: 'resource_link'; uri: string; name?: string }
	| { type: string; [key: string]: unknown };

// session/update notification params
export interface SessionUpdateParams {
	sessionId: string;
	update: SessionUpdate;
}

export type SessionUpdate =
	| { sessionUpdate: 'agent_message_chunk'; content: { type: 'text'; text: string } }
	| { sessionUpdate: 'user_message_chunk'; content: { type: 'text'; text: string } }
	| {
			sessionUpdate: 'tool_call';
			toolCallId: string;
			title: string;
			status: 'in_progress';
	  }
	| {
			sessionUpdate: 'tool_call_update';
			toolCallId: string;
			status: 'completed' | 'failed';
			content: Array<{ type: 'content'; content: { type: 'text'; text: string } }>;
	  };

// session/request_permission request params
/// A permission request handed to the UI: the ACP params plus the JSON-RPC
/// id needed to answer it.
export interface PermissionRequest extends PermissionRequestParams {
	requestId: number;
}

export interface PermissionRequestParams {
	sessionId: string;
	toolCall: { toolCallId: string; title: string };
	options: Array<{ optionId: string; name: string; kind: string }>;
}

// Mapped event shapes the UI consumes (from ACP session/update)
// _hypercode/update extension notification params
export interface HypercodeUpdateParams {
	sessionId: string;
	event: WebStreamEvent;
}

export type AcpMappedEvent =
	| { type: 'assistant_delta'; sessionId: string; text: string }
	| { type: 'user_message'; sessionId: string; text: string }
	| { type: 'tool_started'; sessionId: string; toolCallId: string; toolName: string; target: string }
	| {
			type: 'tool_executed';
			sessionId: string;
			toolCallId: string;
			toolName: string;
			output: string;
			isError: boolean;
	  }
	| { type: 'hypercode_event'; sessionId: string; event: WebStreamEvent };
