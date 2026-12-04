<script lang="ts">
	import { webApi } from './api';
	import type { OnboardingProbeResponse } from './types';
	import Button from '@hyperinfer/ui/Button.svelte';

	let {
		open = $bindable(false),
		probe,
		onComplete,
		onOpenSettings,
		onOpenGateway
	}: {
		open?: boolean;
		probe: OnboardingProbeResponse | null;
		onComplete: () => Promise<void> | void;
		onOpenSettings: () => void;
		onOpenGateway: () => void;
	} = $props();

	let connecting = $state(false);
	let connectError = $state('');

	const reachableRuntimes = $derived((probe?.runtimes ?? []).filter((r) => r.reachable));

	function dismiss() {
		if (typeof localStorage !== 'undefined') {
			localStorage.setItem('hypercode_onboarding_dismissed', '1');
		}
		open = false;
	}

	async function connectLocal(rt: { base_url: string; models: string[] }) {
		connecting = true;
		connectError = '';
		try {
			await webApi.updateConfig({
				local_url: rt.base_url,
				default_model: rt.models[0]
			});
			await onComplete();
			open = false;
		} catch (e) {
			connectError = e instanceof Error ? e.message : 'Failed to connect';
		} finally {
			connecting = false;
		}
	}

	function handleKeydown(e: KeyboardEvent) {
		if (e.key === 'Escape' && open) {
			dismiss();
		}
	}
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
	<div
		data-testid="onboarding-modal"
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/50"
	>
		<div class="bg-[var(--surface)] rounded-xl shadow-xl w-full max-w-lg mx-4 p-6 space-y-4">
			<div class="flex items-center justify-between">
				<h2 class="text-lg font-semibold text-[var(--on-surface)]">
					Welcome to HyperCode
				</h2>
				<button
					data-testid="onboarding-dismiss"
					type="button"
					onclick={dismiss}
					class="text-[var(--on-surface-variant)] hover:text-[var(--on-surface)]"
				>
					✕
				</button>
			</div>

			<p class="text-sm text-[var(--on-surface-variant)]">
				Choose how you want to connect to an AI provider.
			</p>

			<!-- Choice 1: Local Server -->
			<div
				data-testid="onboarding-choice-local"
				class="p-4 rounded-lg border border-[var(--ghost-border)] bg-[var(--surface-container)] space-y-3"
			>
				<h3 class="font-medium text-[var(--on-surface)]">Local Server</h3>
				{#if reachableRuntimes.length > 0}
					<p class="text-xs text-[var(--on-surface-variant)]">
						We detected local runtimes:
					</p>
					{#each reachableRuntimes as rt}
						<div class="flex items-center justify-between gap-2">
							<div class="text-xs">
								<span class="font-mono">{rt.name}</span>
								<span class="text-[var(--on-surface-variant)]"> ({rt.base_url})</span>
								{#if rt.models.length > 0}
									<span class="text-[var(--on-surface-variant)]"> — {rt.models.join(', ')}</span>
								{/if}
							</div>
							<Button
								size="sm"
								variant="primary"
								disabled={connecting}
								onclick={() => connectLocal(rt)}
							>
								Connect
							</Button>
						</div>
					{/each}
				{:else}
					<p class="text-xs text-[var(--on-surface-variant)]">
						No local runtimes detected. Start llama-server or Ollama, then retry.
					</p>
				{/if}
				{#if connectError}
					<p class="text-xs text-red-500">{connectError}</p>
				{/if}
			</div>

			<!-- Choice 2: Cloud API Key -->
			<div
				data-testid="onboarding-choice-cloud"
				class="p-4 rounded-lg border border-[var(--ghost-border)] bg-[var(--surface-container)]"
			>
				<h3 class="font-medium text-[var(--on-surface)]">Cloud API Key</h3>
				<p class="text-xs text-[var(--on-surface-variant)] mt-1">
					Enter an API key for OpenAI, Anthropic, Gemini, or another provider.
				</p>
				<Button
					size="sm"
					variant="secondary"
					class="mt-2"
					onclick={() => { open = false; onOpenSettings(); }}
				>
					Open Settings
				</Button>
			</div>

			<!-- Choice 3: HyperInfer Gateway -->
			<div
				data-testid="onboarding-choice-gateway"
				class="p-4 rounded-lg border border-[var(--ghost-border)] bg-[var(--surface-container)]"
			>
				<h3 class="font-medium text-[var(--on-surface)]">HyperInfer Gateway</h3>
				<p class="text-xs text-[var(--on-surface-variant)] mt-1">
					Connect to a HyperInfer gateway for managed inference.
				</p>
				<Button
					size="sm"
					variant="secondary"
					class="mt-2"
					onclick={() => { open = false; onOpenGateway(); }}
				>
					Connect Gateway
				</Button>
			</div>
		</div>
	</div>
{/if}