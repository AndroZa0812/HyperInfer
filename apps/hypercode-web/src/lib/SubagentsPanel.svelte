<script lang="ts">
	import { webApi } from './api';
	import type { SubagentSummary, SubagentEntry, SubagentTranscriptItem } from './types';
	import Badge from '@hyperinfer/ui/Badge.svelte';
	import Button from '@hyperinfer/ui/Button.svelte';
	import Card from '@hyperinfer/ui/Card.svelte';

	interface Props {
		sessionId: string;
		open: boolean;
		onClose: () => void;
	}

	let { sessionId, open, onClose }: Props = $props();

	let summaries: SubagentSummary[] = $state([]);
	let selectedId: string | null = $state(null);
	let selectedEntry: SubagentEntry | null = $state(null);
	let loading = $state(false);
	let listError: string | null = $state(null);
	let detailError: string | null = $state(null);
	let dialogEl: HTMLDialogElement | null = $state(null);
	let pollInterval: ReturnType<typeof setInterval> | null = null;
	let summaryRequestSeq = 0;
	let summaryInFlight = false;
	let detailRequestSeq = 0;

	function formatEntryStatus(status: SubagentEntry['status']): string {
		if (status.type === 'completed') {
			return `${status.is_error ? 'completed_with_error' : 'completed'}(${status.steps})`;
		}
		return status.type;
	}

	function statusBadgeVariant(status: string): 'success' | 'error' | 'info' | 'neutral' {
		if (status.startsWith('running')) return 'info';
		if (status.startsWith('completed(')) return 'success';
		if (status.startsWith('completed_with_error')) return 'error';
		if (status.startsWith('cancelled')) return 'neutral';
		return 'neutral';
	}

	function formatElapsed(startMs: number, endMs: number | null): string {
		const end = endMs ?? Date.now();
		const elapsedMs = end - startMs;
		const seconds = Math.floor(elapsedMs / 1000);
		if (seconds >= 60) {
			const m = Math.floor(seconds / 60);
			const s = seconds % 60;
			return `${m}m ${s}s`;
		}
		return `${seconds}s`;
	}

	async function loadSummaries() {
		const reqSeq = ++summaryRequestSeq;
		const reqSessionId = sessionId;
		summaryInFlight = true;
		try {
			const result = await webApi.listSessionSubagents(reqSessionId);
			if (reqSeq !== summaryRequestSeq || reqSessionId !== sessionId || !open) return;
			summaries = result;
			listError = null;
		} catch (e) {
			if (reqSeq !== summaryRequestSeq || reqSessionId !== sessionId || !open) return;
			listError = e instanceof Error ? e.message : String(e);
		} finally {
			if (reqSeq === summaryRequestSeq) {
				summaryInFlight = false;
			}
		}
	}

	async function loadDetail(id: string) {
		const reqSeq = ++detailRequestSeq;
		const reqSessionId = sessionId;
		selectedId = id;
		loading = true;
		try {
			const entry = await webApi.getSessionSubagent(reqSessionId, id);
			if (reqSeq !== detailRequestSeq || reqSessionId !== sessionId || !open) return;
			selectedEntry = entry;
			detailError = null;
		} catch (e) {
			if (reqSeq !== detailRequestSeq || reqSessionId !== sessionId || !open) return;
			detailError = e instanceof Error ? e.message : String(e);
		} finally {
			if (reqSeq === detailRequestSeq) {
				loading = false;
			}
		}
	}

	function startPolling() {
		stopPolling();
		pollInterval = setInterval(async () => {
			if (!open) return;
			if (!summaryInFlight) {
				await loadSummaries();
			}
			if (selectedId && selectedEntry && !loading) {
				const isRunning = selectedEntry.status.type === 'running';
				if (isRunning) {
					await loadDetail(selectedId);
				}
			}
		}, 2000);
	}

	function stopPolling() {
		if (pollInterval) {
			clearInterval(pollInterval);
			pollInterval = null;
		}
	}

	$effect(() => {
		const _sid = sessionId;
		if (open) {
			summaryRequestSeq++;
			detailRequestSeq++;
			summaries = [];
			selectedId = null;
			selectedEntry = null;
			listError = null;
			detailError = null;
			if (dialogEl && !dialogEl.open) {
				dialogEl.showModal();
			}
			loadSummaries();
			startPolling();
		} else {
			summaryRequestSeq++;
			detailRequestSeq++;
			stopPolling();
			summaries = [];
			selectedId = null;
			selectedEntry = null;
			listError = null;
			detailError = null;
			if (dialogEl?.open) {
				dialogEl.close();
			}
		}
		return () => {
			summaryRequestSeq++;
			detailRequestSeq++;
			stopPolling();
		};
	});
</script>

{#if open}
	<dialog
		bind:this={dialogEl}
		class="m-auto w-full max-w-3xl max-h-[80vh] rounded-lg bg-white p-6 shadow-xl dark:bg-gray-800 overflow-y-auto backdrop:bg-black/50"
		data-testid="subagents-modal"
		aria-labelledby="subagents-modal-title"
		oncancel={(e) => {
			e.preventDefault();
			onClose();
		}}
		onclick={(e) => {
			if (e.target === dialogEl) onClose();
		}}
	>
		<div>
			<div class="mb-4 flex items-center justify-between">
				<h2 id="subagents-modal-title" class="text-lg font-semibold">Subagents</h2>
				<button class="rounded p-1 hover:bg-gray-200 dark:hover:bg-gray-700" aria-label="Close subagents panel" onclick={onClose}>✕</button>
			</div>

			{#if (selectedEntry ? detailError : listError)}
				<div class="mb-4 p-3 bg-[var(--error)]/10 border border-[var(--error)] rounded-lg text-sm text-[var(--error)]">
					{selectedEntry ? detailError : listError}
				</div>
			{/if}

			{#if selectedEntry}
				<!-- Detail view -->
				<div>
					<div class="mb-4">
						<Button variant="secondary" size="sm" onclick={() => { detailRequestSeq++; detailError = null; selectedId = null; selectedEntry = null; }}>
							← Back to list
						</Button>
					</div>
					<Card>
						<div class="p-4">
							<div class="flex items-center gap-2 mb-2">
								<span class="font-medium">{selectedEntry.role}</span>
								<Badge variant={statusBadgeVariant(formatEntryStatus(selectedEntry.status))} label={formatEntryStatus(selectedEntry.status)} />
								<span class="text-xs text-[var(--on-surface-variant)]">
									{formatElapsed(selectedEntry.started_at_ms, selectedEntry.completed_at_ms)}
								</span>
							</div>
							<div class="text-xs text-[var(--on-surface-variant)] mb-3">
								Profile: {selectedEntry.profile} · Model: {selectedEntry.model} · Isolation: {selectedEntry.isolation}
							</div>
							{#if selectedEntry.current_tool}
								<div class="mb-3">
									<span class="text-xs font-semibold text-[var(--on-surface-variant)]">CURRENT TOOL</span>
									<span class="font-mono text-sm ml-2">{selectedEntry.current_tool}</span>
								</div>
							{/if}
						</div>
					</Card>

					<div class="mt-4">
						<h3 class="text-sm font-semibold mb-2">Transcript</h3>
						{#if selectedEntry.transcript.length === 0}
							<p class="text-sm text-[var(--on-surface-variant)]">No transcript yet.</p>
						{:else}
							{#each selectedEntry.transcript as item}
								{#if item.type === 'prompt'}
									<div class="mb-3">
										<span class="text-xs font-semibold text-[var(--on-surface-variant)]">PROMPT</span>
										<p class="mt-1 text-sm">{item.text}</p>
									</div>
								{:else if item.type === 'assistant_text'}
									<div class="mb-3">
										<span class="text-xs font-semibold text-[var(--on-surface-variant)]">ASSISTANT</span>
										<p class="mt-1 text-sm whitespace-pre-wrap">{item.text}</p>
									</div>
								{:else if item.type === 'tool_call'}
									<div class="mb-3 border border-[var(--ghost-border)] rounded-lg p-3">
										<div class="flex items-center gap-2">
											<span class="text-xs font-semibold text-[var(--on-surface-variant)]">TOOL</span>
											<span class="font-mono text-sm">{item.name}</span>
											{#if item.done && item.is_error}
												<Badge variant="error" label="error" />
											{:else if item.done && !item.is_error}
												<Badge variant="success" label="done" />
											{:else}
												<Badge variant="info" label="running" />
											{/if}
										</div>
										<p class="text-xs text-[var(--on-surface-variant)] mt-1">{item.target}</p>
										{#if item.output !== null}
											<pre class="mt-2 text-xs bg-[var(--surface-container)] p-2 rounded overflow-auto max-h-48">
{item.output}</pre>
										{/if}
									</div>
								{:else if item.type === 'error'}
									<div class="mb-3 border border-[var(--error)] rounded-lg p-3">
										<span class="text-xs font-semibold text-[var(--error)]">ERROR</span>
										<p class="mt-1 text-sm">{item.message}</p>
									</div>
								{/if}
							{/each}
						{/if}
					</div>
				</div>
			{:else}
				<!-- List view -->
				{#if loading && summaries.length === 0}
					<p class="text-sm text-[var(--on-surface-variant)]">Loading subagents...</p>
				{:else if summaries.length === 0}
					<p class="text-sm text-[var(--on-surface-variant)]">No subagents in this session.</p>
				{:else}
					{#each summaries as sub}
						<Card>
							<div class="p-4">
								<div class="flex items-center justify-between">
									<div class="flex items-center gap-2">
										<span class="font-medium">{sub.role}</span>
										<Badge variant={statusBadgeVariant(sub.status)} label={sub.status} />
										<span class="text-xs text-[var(--on-surface-variant)]">
											{formatElapsed(sub.started_at_ms, sub.completed_at_ms)}
										</span>
									</div>
									<Button variant="secondary" size="sm" onclick={() => loadDetail(sub.id)}>
										View transcript
									</Button>
								</div>
								<div class="text-xs text-[var(--on-surface-variant)] mt-1">
									Profile: {sub.profile} · Model: {sub.model} · {sub.transcript_len} transcript items
								</div>
								{#if sub.current_tool}
									<div class="mt-1">
										<span class="text-xs font-semibold text-[var(--on-surface-variant)]">Running:</span>
										<span class="font-mono text-xs ml-1">{sub.current_tool}</span>
									</div>
								{/if}
							</div>
						</Card>
					{/each}
				{/if}
			{/if}
		</div>
	</dialog>
{/if}
