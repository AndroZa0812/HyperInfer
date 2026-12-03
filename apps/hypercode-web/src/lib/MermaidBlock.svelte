<script module lang="ts">
	let mermaidSeq = 0;
</script>

<script lang="ts">
	import { sanitizeSvg } from '#lib/markdown';

	let { code, complete = true, theme = 'dark' }: { code: string; complete?: boolean; theme?: 'light' | 'dark' } = $props();

	let svgHtml = $state('');
	let renderError = $state<string | null>(null);
	let showSource = $state(false);

	$effect(() => {
		if (!complete || !code.trim()) {
			svgHtml = '';
			renderError = null;
			return;
		}

		let cancelled = false;

		(async () => {
			try {
				const mermaid = (await import('mermaid')).default;
				mermaid.initialize({
					startOnLoad: false,
					securityLevel: 'strict',
					theme: theme === 'dark' ? 'dark' : 'default'
				});

				const id = 'mermaid-diagram-' + (++mermaidSeq);
				const { svg } = await mermaid.render(id, code.trim());
				const sanitized = sanitizeSvg(svg);

				if (!cancelled) {
					svgHtml = sanitized;
					renderError = null;
				}
			} catch (err) {
				if (!cancelled) {
					svgHtml = '';
					renderError = err instanceof Error ? err.message : 'Invalid Mermaid syntax';
				}
			}
		})();

		return () => {
			cancelled = true;
		};
	});
</script>

<div data-testid="mermaid-block" class="my-2 rounded-lg border border-[var(--ghost-border)] bg-[var(--surface-container-low)] overflow-hidden">
	<div class="flex items-center justify-between px-3 py-1.5 border-b border-[var(--ghost-border)] bg-[var(--surface-container)]">
		<span class="text-xs font-medium text-[var(--on-surface-variant)]">Mermaid Diagram</span>
		{#if svgHtml}
			<button
				type="button"
				class="text-xs text-[var(--primary)] hover:text-[var(--primary-hover)] font-medium"
				onclick={() => { showSource = !showSource; }}
			>
				{showSource ? 'Diagram' : 'Source'}
			</button>
		{/if}
	</div>

	{#if svgHtml && !showSource}
		<div class="p-3 overflow-x-auto flex justify-center" data-testid="mermaid-svg">
			{@html svgHtml}
		</div>
	{:else}
		<div class="p-3">
			<div class="flex items-center gap-2 mb-2">
				<span class="text-xs font-medium text-[var(--on-surface-variant)]">
					{#if !complete}
						Streaming diagram...
					{:else if renderError}
						Diagram preview fallback
					{:else}
						Mermaid source
					{/if}
				</span>
				{#if renderError}
					<span class="text-xs text-[var(--error)]" data-testid="mermaid-error">{renderError}</span>
				{/if}
			</div>
			<pre class="p-3 text-xs font-mono overflow-x-auto text-[var(--on-surface)] bg-[var(--surface-container)] rounded"><code>{code}</code></pre>
		</div>
	{/if}
</div>