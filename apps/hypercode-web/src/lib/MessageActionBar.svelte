<script lang="ts">
	let {
		role,
		content,
		branchIndex,
		branchCount,
		disabled = false,
		onEdit,
		onRegenerate,
		onFork,
		onSwitchBranch
	}: {
		role: string;
		content: string;
		branchIndex?: number;
		branchCount?: number;
		disabled?: boolean;
		onEdit?: () => void;
		onRegenerate?: () => void;
		onFork?: () => void;
		onSwitchBranch?: (branchIndex: number) => void;
	} = $props();

	let copied = $state(false);

	async function handleCopy() {
		try {
			await navigator.clipboard?.writeText(content);
			copied = true;
			setTimeout(() => {
				copied = false;
			}, 1500);
		} catch {
			// Clipboard not available
		}
	}
</script>

<div
	data-testid="message-action-bar"
	class="flex items-center gap-1 mt-1.5 text-[11px] opacity-70 group-hover:opacity-100 focus-within:opacity-100 transition-opacity"
>
	{#if (branchCount ?? 0) > 1 && branchIndex !== undefined}
		<div data-testid="branch-switcher" class="flex items-center gap-0.5 mr-1">
			<button
				data-testid="branch-prev"
				aria-label="Previous branch"
				class="px-1 py-0.5 rounded hover:bg-[var(--surface-container)] cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
				disabled={disabled || (branchIndex ?? 0) <= 1}
				onclick={() => onSwitchBranch?.((branchIndex ?? 1) - 1)}
			>
				<span class="material-symbols-outlined" style="font-size: 14px">chevron_left</span>
			</button>
			<span data-testid="branch-counter" class="px-1 font-mono">
				{branchIndex} / {branchCount}
			</span>
			<button
				data-testid="branch-next"
				aria-label="Next branch"
				class="px-1 py-0.5 rounded hover:bg-[var(--surface-container)] cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
				disabled={disabled || (branchIndex ?? 0) >= (branchCount ?? 0)}
				onclick={() => onSwitchBranch?.((branchIndex ?? 0) + 1)}
			>
				<span class="material-symbols-outlined" style="font-size: 14px">chevron_right</span>
			</button>
		</div>
	{/if}

	<button
		data-testid="action-copy"
		aria-label="Copy message"
		class="px-1.5 py-0.5 rounded hover:bg-[var(--surface-container)] cursor-pointer"
		onclick={handleCopy}
	>
		{copied ? 'Copied' : 'Copy'}
	</button>

	{#if role === 'user'}
		<button
			data-testid="action-edit"
			aria-label="Edit and resend"
			class="px-1.5 py-0.5 rounded hover:bg-[var(--surface-container)] cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
			disabled={disabled}
			onclick={() => onEdit?.()}
		>
			Edit
		</button>
	{/if}

	{#if role === 'assistant'}
		<button
			data-testid="action-regenerate"
			aria-label="Regenerate response"
			class="px-1.5 py-0.5 rounded hover:bg-[var(--surface-container)] cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
			disabled={disabled}
			onclick={() => onRegenerate?.()}
		>
			Regenerate
		</button>
	{/if}

	<button
		data-testid="action-fork"
		aria-label="Fork session from here"
		class="px-1.5 py-0.5 rounded hover:bg-[var(--surface-container)] cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
		disabled={disabled}
		onclick={() => onFork?.()}
	>
		Fork
	</button>
</div>
