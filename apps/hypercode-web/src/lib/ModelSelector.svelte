<script lang="ts">
	import type { DiscoveredModelInfo } from '#lib/types';
	import Badge from '@hyperinfer/ui/Badge.svelte';

	let {
		models = $bindable([]),
		activeModel = $bindable(''),
		loading = false,
		switching = false,
		disabled = false,
		onSelect,
		onRefresh
	}: {
		models?: DiscoveredModelInfo[];
		activeModel?: string;
		loading?: boolean;
		switching?: boolean;
		disabled?: boolean;
		onSelect?: (modelId: string) => void | Promise<void>;
		onRefresh?: () => void | Promise<void>;
	} = $props();

	let open = $state(false);
	let query = $state('');
	let rootEl = $state<HTMLElement | null>(null);

	const filtered = $derived(
		models.filter((m) =>
			`${m.id} ${m.display_name || ''}`.toLowerCase().includes(query.toLowerCase())
		)
	);

	function getGrouped() {
		const groups: Record<string, DiscoveredModelInfo[]> = {};
		for (const m of filtered) {
			const key = m.provider.toUpperCase();
			if (!groups[key]) groups[key] = [];
			groups[key].push(m);
		}
		return groups;
	}

	async function handleSelect(modelId: string) {
		open = false;
		query = '';
		if (onSelect) await onSelect(modelId);
	}

	async function handleRefresh() {
		if (onRefresh) await onRefresh();
	}

	function handleKeydown(e: KeyboardEvent) {
		if (e.key === 'Enter' && query.trim()) {
			handleSelect(query.trim());
		}
	}

	$effect(() => {
		if (!open) return;

		function onPointerDown(e: PointerEvent) {
			if (rootEl && !rootEl.contains(e.target as Node)) {
				open = false;
			}
		}

		function onEscape(e: KeyboardEvent) {
			if (e.key === 'Escape') {
				open = false;
			}
		}

		document.addEventListener('pointerdown', onPointerDown);
		document.addEventListener('keydown', onEscape);

		return () => {
			document.removeEventListener('pointerdown', onPointerDown);
			document.removeEventListener('keydown', onEscape);
		};
	});
</script>

<div class="relative inline-block" bind:this={rootEl}>
	<button
		class="inline-flex items-center gap-1 px-3 py-1.5 text-sm rounded-md border border-[var(--outline)] bg-[var(--surface)] text-[var(--on-surface)] hover:bg-[var(--surface-container)] disabled:opacity-50"
		disabled={disabled || switching}
		aria-label="Select model"
		aria-haspopup="listbox"
		aria-expanded={open}
		onclick={() => { open = !open; }}
	>
		<span class="truncate max-w-[120px]" title={activeModel}>{activeModel || 'Select model'}</span>
		<span class="text-xs">{open ? '▲' : '▼'}</span>
	</button>
	<button
		class="ml-1 inline-flex items-center justify-center w-8 h-8 text-sm rounded-md border border-[var(--outline)] bg-[var(--surface)] text-[var(--on-surface)] hover:bg-[var(--surface-container)] disabled:opacity-50"
		aria-label="Refresh models"
		onclick={handleRefresh}
		disabled={loading}
	>
		{loading ? '⟳' : '↻'}
	</button>

	{#if open}
		<div
			class="absolute top-full right-0 mt-1 w-80 bg-[var(--surface)] border border-[var(--outline)] rounded-lg shadow-lg z-50"
			role="listbox"
		>
			<div class="p-2 border-b border-[var(--outline)]">
				<input
					class="w-full px-3 py-2 text-sm rounded-md border border-[var(--outline)] bg-[var(--surface-container-lowest)] text-[var(--on-surface)]"
					placeholder="Filter or type model ID..."
					value={query}
					oninput={(e) => { query = e.currentTarget.value; }}
					onkeydown={handleKeydown}
				/>
			</div>
			<div class="max-h-64 overflow-y-auto">
				{#each Object.entries(getGrouped()) as [provider, providerModels]}
					<div class="px-3 py-1 text-xs font-semibold text-[var(--on-surface-variant)] bg-[var(--surface-container)]">
						{provider}
					</div>
					{#each providerModels as m}
						<button
							class="w-full text-left px-3 py-2 hover:bg-[var(--surface-container)] flex items-center justify-between gap-2 text-sm text-[var(--on-surface)]"
							role="option"
							aria-selected={m.id === activeModel}
							onclick={() => handleSelect(m.id)}
						>
							<span class="truncate">{m.display_name || m.id}</span>
							<div class="flex gap-1 shrink-0">
								{#if m.context_window}
									<Badge variant="neutral" label={`${Math.round(m.context_window / 1000)}k ctx`} />
								{/if}
								<Badge variant="info" label={m.source} />
							</div>
						</button>
					{/each}
				{/each}
				{#if filtered.length === 0}
					<div class="px-3 py-2 text-sm text-[var(--on-surface-variant)]">No models found</div>
				{/if}
			</div>
		</div>
	{/if}
</div>
