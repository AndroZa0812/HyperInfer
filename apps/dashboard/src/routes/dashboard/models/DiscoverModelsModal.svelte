<script lang="ts">
    import { api } from '#lib/api';
    import type { ProviderInstance, ProviderPreset, EnrichedDiscoveredModel } from '#lib/types';
    import Modal from '@hyperinfer/ui/Modal.svelte';
    import Button from '@hyperinfer/ui/Button.svelte';
    import Input from '@hyperinfer/ui/Input.svelte';
    import Select from '@hyperinfer/ui/Select.svelte';

    interface Props {
        open: boolean;
        providers: ProviderPreset[];
        allowLocalhostUpstreams: boolean;
        onClose: () => void;
        onImported: () => Promise<void> | void;
        providerInstance?: ProviderInstance | null;
    }

    let { open, providers, allowLocalhostUpstreams, onClose, onImported, providerInstance = null }: Props = $props();

    let provider = $state('');
    let baseUrl = $state('');
    let apiKeyRef = $state('');
    let discovering = $state(false);
    let importing = $state(false);
    let discovered = $state<EnrichedDiscoveredModel[]>([]);
    let selected = $state<Set<string>>(new Set());
    let error = $state('');
    let success = $state('');

    const providerOptions = $derived.by(() => {
        const base =
            providers.length > 0
                ? providers.map((p) => ({ value: p.id, label: p.label }))
                : [
                      { value: 'openai', label: 'OpenAI' },
                      { value: 'anthropic', label: 'Anthropic' },
                      { value: 'gemini', label: 'Gemini' },
                      { value: 'ollama', label: 'Ollama (local)' },
                  ];
        // A preset-less instance's name is not a preset option; surface it
        // explicitly so the (disabled) Select does not render blank.
        if (providerInstance && provider && !base.some((o) => o.value === provider)) {
            return [{ value: provider, label: providerInstance.name }, ...base];
        }
        return base;
    });

    const selectedPreset = $derived(providers.find((p) => p.id === provider) ?? null);

    $effect(() => {
        if (open) {
            provider = providerInstance?.preset_id ?? providerInstance?.name ?? '';
            baseUrl = providerInstance?.base_url ?? '';
            apiKeyRef = '';
            discovered = [];
            selected = new Set();
            error = '';
            success = '';
        }
    });

    $effect(() => {
        if (selectedPreset && !providerInstance) {
            baseUrl = selectedPreset.default_base_url;
        }
    });

    async function discover() {
        if (!provider) { error = 'Select a provider'; return; }
        discovering = true;
        error = '';
        success = '';
        discovered = [];
        selected = new Set();
        try {
            const results = await api.discoverProviderModels({
                provider,
                base_url: providerInstance ? providerInstance.base_url : baseUrl || undefined,
                api_key_ref: providerInstance ? undefined : apiKeyRef || undefined,
                provider_instance_id: providerInstance?.id,
            });
            discovered = results;
            selected = new Set(results.map((m) => m.id));
            if (results.length === 0) { success = 'No models discovered'; }
        } catch (e) {
            error = e instanceof Error ? e.message : 'Failed to discover models';
        } finally {
            discovering = false;
        }
    }

    function toggleSelect(id: string) {
        const next = new Set(selected);
        if (next.has(id)) { next.delete(id); } else { next.add(id); }
        selected = next;
    }

    function selectAll() {
        selected = new Set(discovered.map((m) => m.id));
    }

    async function importSelected() {
        if (selected.size === 0) return;
        importing = true;
        error = '';
        success = '';
        try {
            for (const m of discovered) {
                if (!selected.has(m.id)) continue;
                const isLocal = Boolean(
                    m.is_local || providerInstance?.kind === 'local' || selectedPreset?.is_local
                );
                const dep = await api.createDeployment({
                    // Instance-scoped name: two instances of the same preset
                    // (nim-prod / nim-dev) must not collide on "nim/<model>".
                    name: `${providerInstance?.name ?? provider}/${m.id}`,
                    provider,
                    model: m.id,
                    base_url: providerInstance?.base_url ?? baseUrl,
                    api_key_ref: providerInstance
                        ? `provider-instance:${providerInstance.id}`
                        : apiKeyRef || undefined,
                    provider_instance_id: providerInstance?.id,
                    is_active: true,
                    weight: 1,
                    priority: 0,
                    cost_per_1k_input_tokens: isLocal ? 0 : undefined,
                    cost_per_1k_output_tokens: isLocal ? 0 : undefined,
                    metadata: {
                        source: m.source ?? `discovered:${provider}`,
                        tokenizer: {
                            kind: m.tokenizer_source ?? 'openai',
                            enabled: Boolean(m.tokenizer_supported),
                            endpoint: m.tokenizer_endpoint ?? undefined,
                        },
                    },
                });
                await api.createAdminModel({
                    name: m.id,
                    target_model: m.id,
                    provider,
                    visibility: 'public',
                    is_active: true,
                    deployment_ids: [dep.id],
                    aliases: [],
                    grants: [],
                });
            }
            success = `Imported ${selected.size} model(s)`;
            await onImported();
        } catch (e) {
            error = e instanceof Error ? e.message : 'Failed to import models';
        } finally {
            importing = false;
        }
    }
</script>

<Modal open={open} size="lg" onclose={onClose}>
    <div class="p-6">
        <h2 class="text-lg font-semibold text-[var(--on-surface)] mb-4">Discover & Import Models</h2>
        {#if error}
            <div class="mb-4 p-3 bg-[var(--error)]/10 border border-[var(--error)] rounded-lg text-sm text-[var(--error)]">{error}</div>
        {/if}
        {#if success}
            <div class="mb-4 p-3 bg-[var(--success)]/10 border border-[var(--success)] rounded-lg text-sm text-[var(--success)]">{success}</div>
        {/if}
        <div class="space-y-4">
            <Select label="Provider" options={providerOptions} value={provider} disabled={!!providerInstance} onchange={(v) => { provider = v; }} />
            {#if providerInstance}
                <div class="text-sm text-[var(--on-surface-variant)]">
                    Base URL: <span class="font-mono">{providerInstance.base_url}</span> (from the saved instance)
                </div>
            {:else}
                <Input label="Base URL" bind:value={baseUrl} placeholder="https://api.openai.com/v1" />
            {/if}
            {#if providerInstance}
                <div class="p-3 bg-[var(--surface-container)] border border-[var(--outline-variant)] rounded-lg text-sm text-[var(--on-surface-variant)]">
                    Using the saved credential + headers from provider instance <strong>{providerInstance.name}</strong> — resolved server-side.
                </div>
            {:else}
                <Input
                    label={selectedPreset?.api_key_required ? "API Key Ref" : "API Key Ref (optional for local providers)"}
                    bind:value={apiKeyRef}
                    placeholder="env:OPENAI_API_KEY"
                />
            {/if}
            {#if (selectedPreset?.is_local || providerInstance?.kind === 'local') && !allowLocalhostUpstreams}
                <div class="p-3 bg-[var(--warning)]/10 border border-[var(--warning)] rounded-lg text-sm text-[var(--warning)]">
                    Local provider detected. Set <code class="font-mono">ALLOW_LOCALHOST_UPSTREAMS=true</code> on the gateway for localhost discovery.
                </div>
            {/if}
            <Button variant="primary" onclick={discover} disabled={discovering || !provider}>
                {discovering ? 'Discovering...' : 'Discover Models'}
            </Button>
        </div>
        {#if discovered.length > 0}
            <div class="mt-6">
                <div class="flex items-center justify-between mb-3">
                    <h3 class="text-sm font-medium text-[var(--on-surface)]">Discovered {discovered.length} model(s)</h3>
                    <Button variant="ghost" size="sm" onclick={selectAll}>Select All</Button>
                </div>
                <div class="max-h-64 overflow-y-auto border border-[var(--outline-variant)] rounded-lg divide-y divide-[var(--ghost-border)]">
                    {#each discovered as m}
                        <label class="flex items-start gap-3 p-3 hover:bg-[var(--surface-container-low)]/50 cursor-pointer">
                            <input type="checkbox" checked={selected.has(m.id)} onchange={() => toggleSelect(m.id)} class="mt-0.5" />
                            <div class="flex-1 min-w-0">
                                <div class="flex items-center gap-2 flex-wrap">
                                    <span class="text-sm font-medium text-[var(--on-surface)]">{m.id}</span>
                                    {#if m.source}
                                        <span class="text-xs px-1.5 py-0.5 bg-[var(--surface-container)] text-[var(--on-surface-variant)] rounded-full">{m.source}</span>
                                    {/if}
                                    {#if m.is_local || (m.catalog_spec?.pricing?.input_per_1m_usd === 0 && m.catalog_spec?.pricing?.output_per_1m_usd === 0)}
                                        <span class="text-xs px-1.5 py-0.5 bg-[var(--success)]/10 text-[var(--success)] rounded-full">Free / $0.00 (local)</span>
                                    {/if}
                                    {#if m.tokenizer_supported}
                                        <span class="text-xs px-1.5 py-0.5 bg-[var(--primary)]/10 text-[var(--primary)] rounded-full">Tokenizer: provider</span>
                                    {:else}
                                        <span class="text-xs px-1.5 py-0.5 bg-[var(--surface-container)] text-[var(--on-surface-variant)] rounded-full">Tokenizer: openai</span>
                                    {/if}
                                </div>
                                {#if m.catalog_spec?.context_window}
                                    <span class="text-xs text-[var(--on-surface-variant)]">{m.catalog_spec.context_window.toLocaleString()} ctx</span>
                                {/if}
                            </div>
                        </label>
                    {/each}
                </div>
                <div class="flex justify-end gap-2 mt-4">
                    <Button variant="secondary" onclick={() => importSelected()} disabled={importing || selected.size === 0}>
                        {importing ? 'Importing...' : `Add Selected (${selected.size})`}
                    </Button>
                    <Button variant="primary" onclick={() => { selectAll(); importSelected(); }} disabled={importing}>
                        {importing ? 'Importing...' : `Add All (${discovered.length})`}
                    </Button>
                </div>
            </div>
        {/if}
    </div>
</Modal>
