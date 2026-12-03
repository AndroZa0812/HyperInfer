<script lang="ts">
	import Badge from '@hyperinfer/ui/Badge.svelte';
	import Button from '@hyperinfer/ui/Button.svelte';
	import Card from '@hyperinfer/ui/Card.svelte';

	let {
		toolName,
		argumentsJson = '',
		output = '',
		isError = false,
		exitCode,
		diff,
		filePath,
		approval,
		onApprove,
		onDeny
	}: {
		toolName: string;
		argumentsJson?: string;
		output?: string;
		isError?: boolean;
		exitCode?: number;
		diff?: string;
		filePath?: string;
		approval?: { approval_id: string; reason: string; preview: string };
		onApprove?: (approvalId: string) => void;
		onDeny?: (approvalId: string) => void;
	} = $props();

	let expanded = $state(false);
	let copied = $state(false);

	let parsedArgs = $derived(
		(() => {
			try {
				return JSON.parse(argumentsJson);
			} catch {
				return {};
			}
		})()
	);

	let isDiffTool = $derived(toolName === 'write_file' || toolName === 'edit_file');
	let isContextTool = $derived(
		toolName === 'read_file' || toolName === 'grep' || toolName === 'list_files'
	);
	let isTerminalTool = $derived(toolName === 'bash' || toolName === 'run_command');

	let diffText = $derived(
		(() => {
			if (diff) return diff;
			if (toolName === 'edit_file' && parsedArgs.target && parsedArgs.replacement) {
				return `--- a/${parsedArgs.path || 'file'}\n+++ b/${parsedArgs.path || 'file'}\n@@ -1,1 +1,1 @@\n-${parsedArgs.target}\n+${parsedArgs.replacement}`;
			}
			if (toolName === 'write_file' && parsedArgs.content) {
				return `--- /dev/null\n+++ b/${parsedArgs.path || 'file'}\n@@ -0,0 +1 @@\n+${parsedArgs.content}`;
			}
			if (approval?.preview) return approval.preview;
			return output;
		})()
	);

	let diffLines = $derived(diffText.split('\n'));

	let command = $derived(
		parsedArgs.command || approval?.preview || ''
	);

	let resolvedExitCode = $derived(
		(() => {
			if (exitCode !== undefined) return exitCode;
			const match = output.match(/Exit code:\s*(\d+)/);
			if (match) return parseInt(match[1], 10);
			if (!approval) return isError ? 1 : 0;
			return undefined;
		})()
	);

	function copyCommand() {
		if (navigator.clipboard?.writeText) {
			navigator.clipboard.writeText(command).catch(() => {});
		}
		copied = true;
		setTimeout(() => {
			copied = false;
		}, 1500);
	}

	function getDiffLineClass(line: string): string {
		if (line.startsWith('+++') || line.startsWith('---')) {
			return 'font-bold text-[var(--on-surface-variant)]';
		}
		if (line.startsWith('@@')) {
			return 'text-[var(--primary)] bg-[var(--primary)]/10';
		}
		if (line.startsWith('+')) {
			return 'text-[var(--success)] bg-[var(--success)]/10';
		}
		if (line.startsWith('-')) {
			return 'text-[var(--error)] bg-[var(--error)]/10';
		}
		return '';
	}

	function getContextIcon(): string {
		if (toolName === 'read_file') return 'description';
		if (toolName === 'grep') return 'search';
		return 'folder_open';
	}

	function getContextTarget(): string {
		if (toolName === 'read_file') {
			return parsedArgs.path || '';
		}
		if (toolName === 'grep') {
			const pattern = parsedArgs.pattern || '';
			const path = parsedArgs.path ? ` in ${parsedArgs.path}` : '';
			return `${pattern}${path}`;
		}
		return parsedArgs.path || '.';
	}
</script>

{#if isDiffTool}
	<!-- Variant 1: Inline Unified Diff Card -->
	<div data-testid="tool-diff-card">
		<Card>
			<div class="p-4">
			<div class="flex items-center gap-2 mb-3">
				<span class="material-symbols-outlined text-[var(--primary)]" style="font-size: 16px">edit_document</span>
				<span class="font-medium text-sm">{toolName}</span>
				<span class="text-xs text-[var(--on-surface-variant)] font-mono">
					{filePath || parsedArgs.path || ''}
				</span>
				{#if approval}
					<Badge variant="warning" label="Approval Required" />
				{:else if isError}
					<Badge variant="error" label="error" />
				{:else}
					<Badge variant="success" label="ok" />
				{/if}
			</div>
			<div class="bg-[var(--surface-container)] rounded-lg p-3 font-mono text-xs overflow-x-auto">
				{#each diffLines as line}
					<div class={getDiffLineClass(line)}>{line}</div>
				{/each}
			</div>
			{#if approval}
				<div class="flex gap-2 mt-3">
					<Button variant="secondary" size="sm" onclick={() => onDeny?.(approval.approval_id)}>
						Deny
					</Button>
					<Button variant="primary" size="sm" onclick={() => onApprove?.(approval.approval_id)}>
						Approve
					</Button>
				</div>
			{/if}
			{#if !approval && output}
				<div class="mt-2 text-xs text-[var(--on-surface-variant)]">{output}</div>
			{/if}
		</div>
		</Card>
	</div>
{:else if isContextTool && !approval}
	<!-- Variant 2: Collapsible Compact Context Chip -->
	<div>
		<button
			data-testid="tool-context-chip"
			aria-expanded={expanded}
			class="inline-flex items-center gap-2 px-3 py-1.5 text-sm rounded-full border border-[var(--outline)] bg-[var(--surface)] text-[var(--on-surface)] hover:bg-[var(--surface-container)] transition-colors"
			onclick={() => { expanded = !expanded; }}
		>
			<span class="material-symbols-outlined text-[var(--primary)]" style="font-size: 16px">{getContextIcon()}</span>
			<span class="font-medium text-xs uppercase">{toolName}</span>
			<span class="text-xs text-[var(--on-surface-variant)] font-mono truncate max-w-[200px]">
				{getContextTarget()}
			</span>
			<span class="material-symbols-outlined text-xs" style="font-size: 16px">{expanded ? 'expand_less' : 'expand_more'}</span>
		</button>
		{#if expanded}
			<div
				data-testid="tool-chip-preview"
				class="mt-2 bg-[var(--surface-container)] rounded-lg p-3 font-mono text-xs max-h-56 overflow-y-auto whitespace-pre-wrap"
			>
				{output}
			</div>
		{/if}
	</div>
{:else if isTerminalTool}
	<!-- Variant 3: Styled Terminal Output Card -->
	<div data-testid="tool-terminal-card">
		<Card>
			<div class="p-0">
			<div class="flex items-center justify-between px-4 py-2 bg-[var(--surface-container-high)] border-b border-[var(--outline)]">
				<span class="font-mono text-sm text-[var(--on-surface)] truncate max-w-[60%]">
					<span class="text-[var(--primary)]">$</span> {command}
				</span>
				<div class="flex items-center gap-2">
					{#if resolvedExitCode !== undefined}
						<span
							data-testid="exit-code-badge"
							class={`text-xs px-2 py-0.5 rounded-full font-medium ${
								resolvedExitCode === 0
									? 'bg-[var(--success)]/10 text-[var(--success)]'
									: 'bg-[var(--error)]/10 text-[var(--error)]'
							}`}
						>
							exit {resolvedExitCode}
						</span>
					{/if}
					<button
						data-testid="copy-command-btn"
						aria-label="Copy command"
						class="text-xs px-2 py-0.5 rounded border border-[var(--outline)] bg-[var(--surface)] text-[var(--on-surface-variant)] hover:bg-[var(--surface-container)] transition-colors"
						onclick={copyCommand}
					>
						{copied ? 'Copied' : 'Copy'}
					</button>
				</div>
			</div>
			<div class="p-4 bg-[var(--surface-container-lowest)] font-mono text-xs max-h-64 overflow-y-auto whitespace-pre-wrap">
				{approval ? approval.preview : output}
			</div>
			{#if approval}
				<div class="p-4 border-t border-[var(--outline)]">
					<p class="text-xs text-[var(--on-surface-variant)] mb-2">{approval.reason}</p>
					<div class="flex gap-2">
						<Button variant="secondary" size="sm" onclick={() => onDeny?.(approval.approval_id)}>
							Deny
						</Button>
						<Button variant="primary" size="sm" onclick={() => onApprove?.(approval.approval_id)}>
							Approve
						</Button>
					</div>
				</div>
			{/if}
		</div>
		</Card>
	</div>
{:else}
	<!-- Variant 4: Generic Fallback Card -->
	<Card>
		<div class="p-4">
			<div class="flex items-center gap-2 mb-2">
				<span class="font-medium text-sm">{toolName}</span>
				{#if approval}
					<Badge variant="warning" label="Approval Required" />
				{:else if isError}
					<Badge variant="error" label="error" />
				{:else}
					<Badge variant="success" label="ok" />
				{/if}
			</div>
			{#if approval}
				<p class="text-xs text-[var(--on-surface-variant)] mb-2">{approval.reason}</p>
				<div class="bg-[var(--surface-container)] rounded-lg p-3 font-mono text-xs mb-3 max-h-48 overflow-y-auto">
					{approval.preview}
				</div>
				<div class="flex gap-2">
					<Button variant="secondary" size="sm" onclick={() => onDeny?.(approval.approval_id)}>
						Deny
					</Button>
					<Button variant="primary" size="sm" onclick={() => onApprove?.(approval.approval_id)}>
						Approve
					</Button>
				</div>
			{:else}
				{#if output}
					<div class="bg-[var(--surface-container)] rounded-lg p-3 font-mono text-xs max-h-48 overflow-y-auto">
						{output}
					</div>
				{/if}
			{/if}
		</div>
	</Card>
{/if}
