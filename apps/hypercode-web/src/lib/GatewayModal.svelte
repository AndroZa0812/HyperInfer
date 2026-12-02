<script lang="ts">
	import { webApi } from '#lib/api';
	import type { GatewayStatus, RolePreset } from '#lib/types';
	import Modal from '@hyperinfer/ui/Modal.svelte';
	import Button from '@hyperinfer/ui/Button.svelte';
	import Input from '@hyperinfer/ui/Input.svelte';
	import Badge from '@hyperinfer/ui/Badge.svelte';

	let { open = $bindable(false), status, onConnected }: {
		open?: boolean;
		status: GatewayStatus | null;
		onConnected?: (next: GatewayStatus) => void;
	} = $props();

	let gatewayUrl = $state('');
	let apiKey = $state('');
	let selectedPreset = $state<RolePreset | null>(null);
	let loading = $state(false);
	let error = $state('');
	let success = $state('');

	$effect(() => {
		if (open) {
			gatewayUrl = status?.gateway_url ?? '';
			apiKey = '';
			selectedPreset = null;
			error = '';
			success = '';
		}
	});

	async function connect() {
		loading = true;
		error = '';
		success = '';
		try {
			const res = await webApi.connectGateway({
				gateway_url: gatewayUrl,
				api_key: apiKey,
				default_model: selectedPreset?.architect_model,
				editor_model: selectedPreset?.editor_model,
				compaction_model: selectedPreset?.compaction_model
			});
			apiKey = '';
			if (res.connected) {
				success = 'Connected to gateway successfully.';
			} else {
				error = res.error ? `Saved configuration, but gateway is unreachable: ${res.error}` : 'Saved configuration, but gateway is unreachable.';
			}
			onConnected?.(res);
		} catch (e) {
			error = `Failed to connect: ${e}`;
		} finally {
			loading = false;
		}
	}

	async function applyPreset() {
		if (!selectedPreset) return;
		loading = true;
		error = '';
		success = '';
		try {
			await webApi.updateConfig({
				default_model: selectedPreset.architect_model,
				editor_model: selectedPreset.editor_model,
				compaction_model: selectedPreset.compaction_model
			});
			success = `Applied preset: ${selectedPreset.name}`;
		} catch (e) {
			error = `Failed to apply preset: ${e}`;
		} finally {
			loading = false;
		}
	}

	let cliCommand = $derived(`hypercode login --gateway ${gatewayUrl || '<url>'} --key <your-virtual-key>`);
</script>

<Modal bind:open size="lg">
	<div class="p-6">
		<h2 class="text-lg font-semibold mb-4">Connect to HyperInfer Gateway</h2>

		{#if status?.connected}
			<div class="mb-4 p-3 bg-[var(--success)]/10 text-[var(--success)] text-sm rounded">
				Connected to {status.gateway_url}
				{#if status.masked_key}<span class="ml-2">({status.masked_key})</span>{/if}
			</div>
		{/if}

		<div class="space-y-4">
			<Input bind:value={gatewayUrl} label="Gateway URL" placeholder="http://127.0.0.1:8000" />
			<Input bind:value={apiKey} type="password" label="Virtual API Key" placeholder="Enter your virtual API key" />
		</div>

		{#if status?.presets && status.presets.length > 0}
			<div class="mt-6">
				<h3 class="text-sm font-semibold mb-3 text-[var(--on-surface-variant)]">Role Presets</h3>
				<div class="grid grid-cols-1 gap-3">
					{#each status.presets as preset}
						<button
							class="p-3 border rounded text-left hover:bg-[var(--surface-container)] transition-colors"
							class:ring-2={selectedPreset?.id === preset.id}
							class:ring-[var(--primary)]={selectedPreset?.id === preset.id}
							onclick={() => { selectedPreset = preset; }}
						>
							<div class="flex items-center justify-between">
								<span class="font-medium">{preset.name}</span>
								{#if selectedPreset?.id === preset.id}
									<Badge variant="info" label="Selected" />
								{/if}
							</div>
							<p class="text-xs text-[var(--on-surface-variant)] mt-1">{preset.description}</p>
							<p class="text-xs text-[var(--on-surface-variant)] mt-1">Architect: {preset.architect_model}</p>
						</button>
					{/each}
				</div>
				{#if status.connected && selectedPreset}
					<Button variant="secondary" size="sm" class="mt-3" onclick={applyPreset} disabled={loading}>Apply Preset</Button>
				{/if}
			</div>
		{/if}

		<div class="mt-6">
			<h3 class="text-sm font-semibold mb-2 text-[var(--on-surface-variant)]">CLI Setup</h3>
			<div class="p-3 bg-[var(--surface-container)] rounded text-xs font-mono break-all">{cliCommand}</div>
		</div>

		{#if error}
			<div class="mt-4 p-3 bg-[var(--error)]/10 text-[var(--error)] text-sm rounded">{error}</div>
		{/if}
		{#if success}
			<div class="mt-4 p-3 bg-[var(--success)]/10 text-[var(--success)] text-sm rounded">{success}</div>
		{/if}

		<div class="flex justify-end gap-2 mt-4 pt-4 border-t border-[var(--surface-container)]">
			<Button variant="ghost" onclick={() => { open = false; }}>Cancel</Button>
			<Button variant="primary" onclick={connect} disabled={loading || !gatewayUrl || !apiKey}>
				{loading ? 'Connecting...' : 'Connect'}
			</Button>
		</div>
	</div>
</Modal>
