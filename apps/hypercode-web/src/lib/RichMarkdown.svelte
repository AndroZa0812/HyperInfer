<script lang="ts">
	import { parseRichBlocks } from '#lib/markdown';
	import MermaidBlock from './MermaidBlock.svelte';

	let { content, streaming = false, theme = 'dark' }: { content: string; streaming?: boolean; theme?: 'light' | 'dark' } = $props();

	let blocks = $derived(parseRichBlocks(content));
	let copiedIndex = $state<number | null>(null);

	async function copyCode(code: string, idx: number) {
		try {
			await navigator.clipboard.writeText(code);
			copiedIndex = idx;
			setTimeout(() => {
				if (copiedIndex === idx) {
					copiedIndex = null;
				}
			}, 1800);
		} catch {
			// Clipboard API not available
		}
	}
</script>

<div class="space-y-2 text-sm leading-relaxed" data-testid="rich-markdown">
	{#each blocks as block, idx}
		{#if block.type === 'thinking'}
			<details
				data-testid="thinking-block"
				open={!block.complete}
				class="rounded-lg border border-[var(--ghost-border)] bg-[var(--surface-container-low)]/70 px-3 py-2 text-xs"
			>
				<summary class="cursor-pointer select-none font-medium text-[var(--on-surface-variant)]">
					{block.complete ? 'Reasoning' : 'Thinking...'}
				</summary>
				<div class="mt-2 whitespace-pre-wrap text-[var(--on-surface-variant)] font-mono text-[11px]">
					{block.content}
				</div>
			</details>
		{:else if block.type === 'mermaid'}
			<MermaidBlock code={block.code} complete={block.complete && !streaming} {theme} />
		{:else if block.type === 'code'}
			<div data-testid="code-block" class="my-2 rounded-lg border border-[var(--ghost-border)] bg-[var(--surface-container-low)] overflow-hidden">
				<div class="flex items-center justify-between px-3 py-1.5 border-b border-[var(--ghost-border)] bg-[var(--surface-container)]">
					<span class="text-xs font-medium text-[var(--on-surface-variant)]">{block.lang}</span>
					<button
						type="button"
						data-testid="code-copy-btn"
						class="text-xs text-[var(--primary)] hover:text-[var(--primary-hover)] font-medium"
						onclick={() => copyCode(block.code, idx)}
					>
						{copiedIndex === idx ? 'Copied!' : 'Copy'}
					</button>
				</div>
				<pre class="p-3 overflow-x-auto text-xs font-mono leading-relaxed">
					<code class="hljs">{@html block.highlightedHtml}</code>
				</pre>
			</div>
		{:else}
			<div class="rich-markdown-prose break-words">
				{@html block.html}
			</div>
		{/if}
	{/each}
</div>