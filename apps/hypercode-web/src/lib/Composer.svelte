<script lang="ts">
	import { webApi } from '#lib/api';
	import type {
		AgentUiMode,
		CompletionCandidate,
		ImageAttachmentInput,
		SlashCommandInfo
	} from '#lib/types';
	import Button from '@hyperinfer/ui/Button.svelte';

	let {
		streaming = false,
		slashCommands = [],
		activeSessionId = null,
		activeUiMode = 'build',
		commandPaletteOpen = false,
		onModeChange,
		onSend,
		onCancel
	}: {
		streaming?: boolean;
		slashCommands?: SlashCommandInfo[];
		activeSessionId?: string | null;
		activeUiMode?: AgentUiMode;
		commandPaletteOpen?: boolean;
		onModeChange?: (mode: AgentUiMode) => void;
		onSend?: (payload: { prompt: string; files: string[]; images: ImageAttachmentInput[] }) => void;
		onCancel?: () => void;
	} = $props();

	let promptText = $state('');
	let attachedFiles = $state<string[]>([]);
	let attachedImages = $state<ImageAttachmentInput[]>([]);
	let slashOpen = $state(false);
	let slashIndex = $state(0);
	let attachmentError = $state('');
	let dragOver = $state(false);
	let imageInputEl: HTMLInputElement | null = null;
	let composerEl = $state<HTMLTextAreaElement | null>(null);

	// Server-backed completions (slash command args, @file refs)
	let completionCandidates = $state<CompletionCandidate[]>([]);
	let completionSelectedIndex = $state(0);
	let completionDismissed = $state(false);
	let completionReqId = 0;
	let completionTimer: ReturnType<typeof setTimeout> | null = null;
	let completionSourceText = '';
	let completionSourceCursor: number | null = null;

	const MAX_IMAGES = 4;
	const MAX_FILES = 10;
	const MAX_IMAGE_SIZE = 5 * 1024 * 1024;
	const ALLOWED_MIMES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif'];

	const slashMatches = $derived(
		promptText.startsWith('/') && !/\s/.test(promptText)
			? slashCommands.filter((c: SlashCommandInfo) => {
					const typed = promptText.slice(1).toLowerCase();
					return (
						c.name.toLowerCase().startsWith(typed) ||
						c.aliases.some((a) => a.toLowerCase().startsWith(typed))
					);
			  })
			: []
	);

	const completionOpen = $derived(
		!(slashOpen && slashMatches.length > 0) &&
			!completionDismissed &&
			completionCandidates.length > 0 &&
			!streaming
	);

	const isAtFileCompletion = $derived(
		completionCandidates.some(
			(c) => (c.kind === 'file' || c.kind === 'directory') && c.value.startsWith('@')
		)
	);

	const canSend = $derived(
		promptText.trim() || attachedFiles.length > 0 || attachedImages.length > 0
	);

	function clearError() {
		attachmentError = '';
	}

	function clearCompletions() {
		completionCandidates = [];
		completionReqId++;
		if (completionTimer !== null) {
			clearTimeout(completionTimer);
			completionTimer = null;
		}
		completionSourceText = '';
		completionSourceCursor = null;
	}

	function shouldFetchCompletions(text: string, cursorUtf16: number): boolean {
		const before = text.slice(0, cursorUtf16);
		if (/(?:^|\s)@[^\s]*$/.test(before)) {
			return true;
		}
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
		if (
			pos !== completionSourceCursor &&
			(completionCandidates.length > 0 || completionTimer !== null)
		) {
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

	function attachFileFromCompletion(cand: CompletionCandidate) {
		const path = cand.value.startsWith('@') ? cand.value.slice(1) : cand.value;
		const chars = Array.from(promptText);
		const start = Math.min(Math.max(cand.replace_start, 0), chars.length);
		const end = Math.min(Math.max(cand.replace_end, start), chars.length);
		const before = chars.slice(0, start).join('');
		const after = chars.slice(end).join('');
		promptText = (before.trimEnd() + (before.trimEnd() && after.trimStart() ? ' ' : '') + after.trimStart()).trimStart();
		if (!attachedFiles.includes(path) && attachedFiles.length < MAX_FILES) {
			attachedFiles = [...attachedFiles, path];
		}
		clearCompletions();
		completionDismissed = true;
		requestAnimationFrame(() => {
			composerEl?.focus();
		});
	}

	function removeFile(path: string) {
		attachedFiles = attachedFiles.filter((f) => f !== path);
	}

	async function handleFiles(files: FileList | null) {
		if (!files) return;
		clearError();
		const newImages: ImageAttachmentInput[] = [];
		for (const file of Array.from(files)) {
			if (attachedImages.length + newImages.length >= MAX_IMAGES) {
				attachmentError = `Maximum ${MAX_IMAGES} images allowed`;
				break;
			}
			if (!ALLOWED_MIMES.includes(file.type)) {
				attachmentError = `${file.name}: unsupported type ${file.type}`;
				break;
			}
			if (file.size > MAX_IMAGE_SIZE) {
				attachmentError = `${file.name}: exceeds 5MB limit`;
				break;
			}
			const data_url = await new Promise<string>((resolve, reject) => {
				const reader = new FileReader();
				reader.onload = () => resolve(reader.result as string);
				reader.onerror = () => reject(new Error('Failed to read file'));
				reader.readAsDataURL(file);
			});
			newImages.push({ name: file.name, mime_type: file.type, data_url, size: file.size });
		}
		if (newImages.length > 0) {
			attachedImages = [...attachedImages, ...newImages];
		}
	}

	function removeImage(name: string) {
		attachedImages = attachedImages.filter((img) => img.name !== name);
	}

	function cycleMode() {
		const modes: AgentUiMode[] = ['build', 'plan', 'chat'];
		const idx = modes.indexOf(activeUiMode);
		const next = modes[(idx + 1) % modes.length];
		onModeChange?.(next);
	}

	function handleInput() {
		completionDismissed = false;
		if (slashMatches.length > 0) {
			slashOpen = true;
			slashIndex = 0;
			clearCompletions();
			return;
		}
		slashOpen = false;
		if (streaming) return;
		scheduleCompletions(promptText);
	}

	function handleKeyDown(e: KeyboardEvent) {
		if (slashOpen && slashMatches.length > 0) {
			if (e.key === 'ArrowDown') {
				e.preventDefault();
				slashIndex = (slashIndex + 1) % slashMatches.length;
			} else if (e.key === 'ArrowUp') {
				e.preventDefault();
				slashIndex = (slashIndex - 1 + slashMatches.length) % slashMatches.length;
			} else if (e.key === 'Tab') {
				e.preventDefault();
				const cmd = slashMatches[slashIndex];
				const takesArgs = cmd.usage.includes('[');
				promptText = `/${cmd.name}${takesArgs ? ' ' : ''}`;
				slashOpen = false;
				if (takesArgs) {
					scheduleCompletions(promptText, promptText.length, true);
				}
			} else if (e.key === 'Enter' && !e.shiftKey) {
				e.preventDefault();
				const cmd = slashMatches[slashIndex];
				const typed = promptText.trim().slice(1).toLowerCase();
				if (slashMatches.some((c) => c.name === typed || c.aliases.includes(typed))) {
					submit();
				} else if (!cmd.usage.includes('[')) {
					promptText = `/${cmd.name}`;
					submit();
				} else {
					promptText = `/${cmd.name} `;
					slashOpen = false;
					scheduleCompletions(promptText, promptText.length, true);
				}
			} else if (e.key === 'Escape') {
				e.preventDefault();
				slashOpen = false;
			}
			return;
		}
		if (completionOpen) {
			if (e.key === 'ArrowDown') {
				e.preventDefault();
				completionSelectedIndex =
					(completionSelectedIndex + 1) % completionCandidates.length;
			} else if (e.key === 'ArrowUp') {
				e.preventDefault();
				completionSelectedIndex =
					(completionSelectedIndex - 1 + completionCandidates.length) %
					completionCandidates.length;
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
					submit();
				} else {
					applyCompletionCandidate(cand);
				}
			}
			return;
		}
		if (e.key === 'Tab' && e.shiftKey) {
			e.preventDefault();
			if (!streaming) {
				cycleMode();
			}
		} else if (
			e.key === 'Tab' &&
			!e.shiftKey &&
			!commandPaletteOpen &&
			promptText.trim() === '' &&
			!streaming
		) {
			e.preventDefault();
			cycleMode();
		} else if (e.key === 'Enter' && !e.shiftKey) {
			e.preventDefault();
			submit();
		}
	}

	function handlePaste(e: ClipboardEvent) {
		const items = e.clipboardData?.items;
		if (!items) return;
		const imageFiles: File[] = [];
		for (const item of Array.from(items)) {
			if (item.type.startsWith('image/')) {
				const file = item.getAsFile();
				if (file) imageFiles.push(file);
			}
		}
		if (imageFiles.length > 0) {
			e.preventDefault();
			handleFiles(imageFiles as unknown as FileList);
		}
	}

	function handleDrop(e: DragEvent) {
		e.preventDefault();
		dragOver = false;
		const dt = e.dataTransfer;
		if (dt && dt.files.length > 0) {
			handleFiles(dt.files);
		}
	}

	function submit() {
		if (!canSend || streaming) return;
		onSend?.({
			prompt: promptText,
			files: attachedFiles,
			images: attachedImages
		});
		promptText = '';
		attachedFiles = [];
		attachedImages = [];
		slashOpen = false;
		clearCompletions();
	}
</script>

<form
	class="relative p-4 border-t border-[var(--ghost-border)] bg-[var(--surface-container-lowest)]"
	onsubmit={(e) => {
		e.preventDefault();
		submit();
	}}
	ondragover={(e) => {
		e.preventDefault();
		dragOver = true;
	}}
	ondragleave={() => {
		dragOver = false;
	}}
	ondrop={handleDrop}
>
	{#if dragOver}
		<div class="absolute inset-0 bg-[var(--primary)]/10 border-2 border-dashed border-[var(--primary)] rounded-lg z-10 flex items-center justify-center">
			<span class="text-[var(--primary)] font-medium">Drop images here</span>
		</div>
	{/if}

	{#if attachmentError}
		<div data-testid="attachment-error" class="text-red-600 text-sm mb-2">{attachmentError}</div>
	{/if}

	{#if attachedFiles.length > 0}
		<div class="flex flex-wrap gap-2 mb-2">
			{#each attachedFiles as path}
				<span data-testid="file-chip" class="inline-flex items-center gap-1 bg-[var(--surface-container-low)] text-[var(--on-surface)] text-sm px-2 py-1 rounded-full">
					@{path}
					<button
						type="button"
						aria-label={`Remove ${path}`}
						class="text-[var(--on-surface-variant)] hover:text-[var(--on-surface)]"
						onclick={() => removeFile(path)}
					>
						×
					</button>
				</span>
			{/each}
		</div>
	{/if}

	{#if attachedImages.length > 0}
		<div class="flex flex-wrap gap-2 mb-2">
			{#each attachedImages as img}
				<div data-testid="image-chip" class="inline-flex items-center gap-2 bg-[var(--surface-container-low)] text-[var(--on-surface)] text-sm px-2 py-1 rounded-full">
					<img src={img.data_url} alt={img.name} class="w-8 h-8 rounded object-cover" />
					<span>{img.name}</span>
					{#if img.size !== undefined}
						<span class="text-[var(--on-surface-variant)]">({Math.round(img.size / 1024)}KB)</span>
					{/if}
					<button
						type="button"
						aria-label={`Remove ${img.name}`}
						class="text-[var(--on-surface-variant)] hover:text-[var(--on-surface)]"
						onclick={() => removeImage(img.name)}
					>
						×
					</button>
				</div>
			{/each}
		</div>
	{/if}

	<div class="relative">
		<textarea
			bind:this={composerEl}
			bind:value={promptText}
			placeholder="Describe a task for HyperCode..."
			class="w-full min-h-[80px] max-h-[200px] p-3 border border-[var(--ghost-border)] rounded-lg resize-y focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent bg-[var(--surface-container-low)] text-[var(--on-surface)]"
			onclick={() => handleComposerCursorChange()}
			onkeyup={(e) => {
				if (
					e.key === 'ArrowLeft' ||
					e.key === 'ArrowRight' ||
					e.key === 'Home' ||
					e.key === 'End' ||
					e.key === 'PageUp' ||
					e.key === 'PageDown' ||
					(!completionOpen && !slashOpen && (e.key === 'ArrowUp' || e.key === 'ArrowDown'))
				) {
					handleComposerCursorChange();
				}
			}}
			oninput={handleInput}
			onkeydown={handleKeyDown}
			onpaste={handlePaste}
			rows="3"
		></textarea>

		{#if slashOpen && slashMatches.length > 0}
			<div
				role="listbox"
				aria-label="Slash commands"
				data-testid="slash-command-palette"
				class="absolute bottom-full left-0 mb-1 w-full bg-[var(--surface-container)] border border-[var(--outline-variant)] rounded-lg shadow-lg max-h-64 overflow-y-auto z-20"
			>
				{#each slashMatches as cmd, i}
					<button
						type="button"
						role="option"
						aria-selected={i === slashIndex}
						class={`w-full text-left px-3 py-2 text-sm hover:bg-[var(--primary)]/10 ${i === slashIndex ? 'bg-[var(--primary)]/15' : ''}`}
						onclick={() => {
							const takesArgs = cmd.usage.includes('[');
							promptText = `/${cmd.name}${takesArgs ? ' ' : ''}`;
							slashOpen = false;
							if (takesArgs) {
								scheduleCompletions(promptText, promptText.length, true);
							}
						}}
					>
						<span class="font-medium text-[var(--on-surface)]">/{cmd.name}</span>
						{#if cmd.aliases.length > 0}
							<span class="text-xs text-[var(--on-surface-variant)] ml-1">({cmd.aliases.join(', ')})</span>
						{/if}
						<span class="text-[var(--on-surface-variant)] ml-2">{cmd.description}</span>
						{#if cmd.usage && cmd.usage !== '/' + cmd.name}
							<span class="block text-xs text-[var(--on-surface-variant)] mt-0.5">{cmd.usage.replace('/' + cmd.name, '').trim()}</span>
						{/if}
					</button>
				{/each}
			</div>
		{/if}

		{#if completionOpen}
			<div
				role="listbox"
				aria-label="Completions"
				data-testid="completion-popover"
				class="absolute bottom-full left-0 mb-1 w-full bg-[var(--surface-container)] border border-[var(--outline-variant)] rounded-lg shadow-lg max-h-64 overflow-y-auto z-20"
			>
				{#if isAtFileCompletion}
					<div data-testid="file-mention-palette">
						{#each completionCandidates as cand, i}
							<button
								type="button"
								role="option"
								aria-selected={i === completionSelectedIndex}
								class={`w-full text-left px-3 py-2 text-sm text-[var(--on-surface)] hover:bg-[var(--primary)]/10 ${i === completionSelectedIndex ? 'bg-[var(--primary)]/15 text-[var(--primary)]' : ''}`}
								onclick={() => {
									if (cand.kind === 'file' && cand.value.startsWith('@')) {
										attachFileFromCompletion(cand);
									} else {
										applyCompletionCandidate(cand);
									}
								}}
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
				{:else}
					{#each completionCandidates as cand, i}
						<button
							type="button"
							role="option"
							aria-selected={i === completionSelectedIndex}
							class={`w-full text-left px-3 py-2 text-sm text-[var(--on-surface)] hover:bg-[var(--primary)]/10 ${i === completionSelectedIndex ? 'bg-[var(--primary)]/15 text-[var(--primary)]' : ''}`}
							onclick={() => applyCompletionCandidate(cand)}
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
				{/if}
			</div>
		{/if}
	</div>

	<div class="flex items-center justify-between mt-2">
		<div class="flex items-center gap-2">
			<input
				type="file"
				accept="image/png,image/jpeg,image/webp,image/gif"
				multiple
				class="hidden"
				bind:this={imageInputEl}
				onchange={(e) => {
					handleFiles((e.target as HTMLInputElement).files);
					(e.target as HTMLInputElement).value = '';
				}}
			/>
			<span aria-label="Attach image">
				<Button
					type="button"
					variant="ghost"
					size="sm"
					onclick={() => imageInputEl?.click()}
				>
					📎
				</Button>
			</span>
		</div>

		{#if streaming}
			<Button
				type="button"
				variant="secondary"
				size="sm"
				onclick={() => onCancel?.()}
			>
				Cancel
			</Button>
		{:else}
			<Button
				type="submit"
				variant="primary"
				size="sm"
				disabled={!canSend}
			>
				Send
			</Button>
		{/if}
	</div>
</form>
