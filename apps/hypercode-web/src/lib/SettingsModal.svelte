<script lang="ts">
	import { webApi } from '#lib/api';
	import type { RedactedConfigView, UpdateConfigRequest } from '#lib/types';
	import Modal from '@hyperinfer/ui/Modal.svelte';
	import Button from '@hyperinfer/ui/Button.svelte';
	import Input from '@hyperinfer/ui/Input.svelte';
	import Select from '@hyperinfer/ui/Select.svelte';
	import Badge from '@hyperinfer/ui/Badge.svelte';

	let { open = $bindable(false), onSaved }: { open?: boolean; onSaved?: (cfg: RedactedConfigView) => void } = $props();

	let config = $state<RedactedConfigView | null>(null);
	let loading = $state(false);
	let saving = $state(false);
	let error = $state('');
	let saved = $state(false);

	// Form state
	let defaultModel = $state('');
	let editorModel = $state('');
	let compactionModel = $state('');
	let approvalMode = $state('smart');
	let localUrl = $state('');
	let gatewayUrl = $state('');
	let customBaseUrl = $state('');

	// API key inputs (password fields, never echo existing keys)
	let openaiKey = $state('');
	let anthropicKey = $state('');
	let geminiKey = $state('');
	let antigravityKey = $state('');
	let localKey = $state('');
	let gatewayKey = $state('');
	let customKey = $state('');

	// Track which keys were cleared
	let clearedKeys = $state<Set<string>>(new Set());

	$effect(() => {
		if (open) {
			saved = false;
			error = '';
			loadConfig();
		}
	});

	async function loadConfig() {
		loading = true;
		error = '';
		try {
			config = await webApi.getConfig();
			defaultModel = config.default_model || '';
			editorModel = config.editor_model || '';
			compactionModel = config.compaction_model || '';
			approvalMode = config.approval_mode || 'smart';
			localUrl = config.local_url || '';
			gatewayUrl = config.gateway_url || '';
			customBaseUrl = config.custom_base_url || '';
		} catch (e) {
			error = `Failed to load config: ${e}`;
		} finally {
			loading = false;
		}
	}

	function clearKey(provider: string) {
		clearedKeys = new Set(clearedKeys).add(provider);
	}

	async function saveConfig() {
		saving = true;
		error = '';
		saved = false;

		const payload: UpdateConfigRequest = {
			default_model: defaultModel,
			editor_model: editorModel,
			compaction_model: compactionModel,
			approval_mode: approvalMode,
			local_url: localUrl,
			gateway_url: gatewayUrl,
			custom_base_url: customBaseUrl
		};

		// Only send API keys if user typed something or cleared them
		if (openaiKey || clearedKeys.has('openai')) payload.openai_api_key = openaiKey;
		if (anthropicKey || clearedKeys.has('anthropic')) payload.anthropic_api_key = anthropicKey;
		if (geminiKey || clearedKeys.has('gemini')) payload.gemini_api_key = geminiKey;
		if (antigravityKey || clearedKeys.has('antigravity')) payload.antigravity_api_key = antigravityKey;
		if (localKey || clearedKeys.has('local')) payload.local_api_key = localKey;
		if (gatewayKey || clearedKeys.has('gateway')) payload.gateway_api_key = gatewayKey;
		if (customKey || clearedKeys.has('custom')) payload.custom_api_key = customKey;

		try {
			config = await webApi.updateConfig(payload);
			saved = true;
			// Clear password inputs after save
			openaiKey = '';
			anthropicKey = '';
			geminiKey = '';
			antigravityKey = '';
			localKey = '';
			gatewayKey = '';
			customKey = '';
			clearedKeys = new Set();
			onSaved?.(config);
		} catch (e) {
			error = `Failed to save config: ${e}`;
		} finally {
			saving = false;
		}
	}

	function providerStatus(provider: string) {
		if (!config) return null;
		return config.providers[provider as keyof typeof config.providers];
	}

	function statusBadge(status: ReturnType<typeof providerStatus>) {
		if (!status) return 'Not configured';
		if (status.configured) {
			if (status.source === 'env') return 'Configured (env)';
			if (status.source === 'file') return 'Configured (file)';
			return 'Configured';
		}
		return 'Not configured';
	}
</script>

<Modal bind:open size="lg">
	<div class="p-6">
		<h2 class="text-lg font-semibold mb-4">Settings</h2>

		{#if loading}
			<div class="p-4 text-center text-sm text-[var(--on-surface-variant)]">Loading settings...</div>
		{:else if config}
			<div class="space-y-6 max-h-[60vh] overflow-y-auto">
				<!-- Models & Approval -->
				<section>
					<h3 class="text-sm font-semibold mb-3 text-[var(--on-surface-variant)]">Models & Approval</h3>
					<div class="space-y-3">
						<Input bind:value={defaultModel} label="Default Model" placeholder="gpt-4o" />
						<Input bind:value={editorModel} label="Editor Model" placeholder="gpt-4o-mini" />
						<Input bind:value={compactionModel} label="Compaction Model" placeholder="gpt-4o-mini" />
						<Select
							bind:value={approvalMode}
							label="Approval Mode"
							options={[
								{ value: 'smart', label: 'Smart (default)' },
								{ value: 'mutations', label: 'Mutations only' },
								{ value: 'all', label: 'All actions' },
								{ value: 'auto', label: 'Auto-approve' },
								{ value: 'chat', label: 'Chat only' }
							]}
						/>
					</div>
				</section>

				<!-- Provider API Keys -->
				<section>
					<h3 class="text-sm font-semibold mb-3 text-[var(--on-surface-variant)]">Provider API Keys</h3>
					<div class="space-y-4">
						<!-- OpenAI -->
						<div class="space-y-2">
							<div class="flex items-center gap-2">
								<span class="text-sm font-medium">OpenAI</span>
								{#if providerStatus('openai')?.configured}
									<Badge variant="success" label={statusBadge(providerStatus('openai'))} />
									{#if providerStatus('openai')?.masked_key}
										<span class="text-xs text-[var(--on-surface-variant)]">{providerStatus('openai')?.masked_key}</span>
									{/if}
								{:else}
									<Badge variant="neutral" label="Not configured" />
								{/if}
							</div>
							<div class="flex gap-2">
								<Input bind:value={openaiKey} type="password" placeholder="Enter API key" class="flex-1" />
								{#if providerStatus('openai')?.source === 'file'}
									<Button variant="ghost" size="sm" onclick={() => clearKey('openai')}>Clear</Button>
								{/if}
							</div>
						</div>
						<!-- Anthropic -->
						<div class="space-y-2">
							<div class="flex items-center gap-2">
								<span class="text-sm font-medium">Anthropic</span>
								{#if providerStatus('anthropic')?.configured}
									<Badge variant="success" label={statusBadge(providerStatus('anthropic'))} />
									{#if providerStatus('anthropic')?.masked_key}
										<span class="text-xs text-[var(--on-surface-variant)]">{providerStatus('anthropic')?.masked_key}</span>
									{/if}
								{:else}
									<Badge variant="neutral" label="Not configured" />
								{/if}
							</div>
							<div class="flex gap-2">
								<Input bind:value={anthropicKey} type="password" placeholder="Enter API key" class="flex-1" />
								{#if providerStatus('anthropic')?.source === 'file'}
									<Button variant="ghost" size="sm" onclick={() => clearKey('anthropic')}>Clear</Button>
								{/if}
							</div>
						</div>
						<!-- Gemini -->
						<div class="space-y-2">
							<div class="flex items-center gap-2">
								<span class="text-sm font-medium">Gemini</span>
								{#if providerStatus('gemini')?.configured}
									<Badge variant="success" label={statusBadge(providerStatus('gemini'))} />
									{#if providerStatus('gemini')?.masked_key}
										<span class="text-xs text-[var(--on-surface-variant)]">{providerStatus('gemini')?.masked_key}</span>
									{/if}
								{:else}
									<Badge variant="neutral" label="Not configured" />
								{/if}
							</div>
							<div class="flex gap-2">
								<Input bind:value={geminiKey} type="password" placeholder="Enter API key" class="flex-1" />
								{#if providerStatus('gemini')?.source === 'file'}
									<Button variant="ghost" size="sm" onclick={() => clearKey('gemini')}>Clear</Button>
								{/if}
							</div>
						</div>
						<!-- Antigravity -->
						<div class="space-y-2">
							<div class="flex items-center gap-2">
								<span class="text-sm font-medium">Antigravity</span>
								{#if providerStatus('antigravity')?.configured}
									<Badge variant="success" label={statusBadge(providerStatus('antigravity'))} />
									{#if providerStatus('antigravity')?.masked_key}
										<span class="text-xs text-[var(--on-surface-variant)]">{providerStatus('antigravity')?.masked_key}</span>
									{/if}
								{:else}
									<Badge variant="neutral" label="Not configured" />
								{/if}
							</div>
							<div class="flex gap-2">
								<Input bind:value={antigravityKey} type="password" placeholder="Enter API key" class="flex-1" />
								{#if providerStatus('antigravity')?.source === 'file'}
									<Button variant="ghost" size="sm" onclick={() => clearKey('antigravity')}>Clear</Button>
								{/if}
							</div>
						</div>
					</div>
				</section>

				<!-- Local & Gateway Endpoints -->
				<section>
					<h3 class="text-sm font-semibold mb-3 text-[var(--on-surface-variant)]">Local & Gateway Endpoints</h3>
					<div class="space-y-3">
						<div class="space-y-2">
							<Input bind:value={localUrl} label="Local URL" placeholder="http://localhost:8080" />
							<Input bind:value={localKey} type="password" label="Local API Key" placeholder="Enter key" />
						</div>
						<div class="space-y-2">
							<Input bind:value={gatewayUrl} label="HyperInfer Gateway URL" placeholder="https://gateway.hyperinfer.dev" />
							<Input bind:value={gatewayKey} type="password" label="Gateway Virtual Key" placeholder="Enter key" />
						</div>
						<div class="space-y-2">
							<Input bind:value={customBaseUrl} label="Custom OpenAI-Compatible Base URL" placeholder="https://api.example.com/v1" />
							<Input bind:value={customKey} type="password" label="Custom API Key" placeholder="Enter key" />
						</div>
					</div>
				</section>
			</div>

			{#if error}
				<div class="mt-4 p-3 bg-[var(--error)]/10 text-[var(--error)] text-sm rounded">{error}</div>
			{/if}
			{#if saved}
				<div class="mt-4 p-3 bg-[var(--success)]/10 text-[var(--success)] text-sm rounded">Settings saved successfully.</div>
			{/if}

			<div class="flex justify-end gap-2 mt-4 pt-4 border-t border-[var(--surface-container)]">
				<Button variant="ghost" onclick={() => { open = false; }}>Cancel</Button>
				<Button variant="primary" onclick={saveConfig} disabled={saving}>{saving ? 'Saving...' : 'Save'}</Button>
			</div>
		{:else}
			<div class="p-4 text-center text-sm text-[var(--on-surface-variant)]">Failed to load settings.</div>
		{/if}
	</div>
</Modal>