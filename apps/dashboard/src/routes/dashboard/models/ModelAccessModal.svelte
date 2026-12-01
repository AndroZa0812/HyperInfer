<script lang="ts">
    import { api } from '#lib/api';
    import type {
        GatewayModelWithGrants,
        Team,
        User,
        ApiKey,
        Deployment,
        ModelSpec,
        GrantInput,
        ProviderPreset,
    } from '#lib/types';
    import Modal from '@hyperinfer/ui/Modal.svelte';
    import Button from '@hyperinfer/ui/Button.svelte';
    import Input from '@hyperinfer/ui/Input.svelte';
    import Select from '@hyperinfer/ui/Select.svelte';
    import AccessScopeSection from './AccessScopeSection.svelte';

    interface Props {
        open: boolean;
        editing: GatewayModelWithGrants | null;
        teams: Team[];
        users: User[];
        apiKeys: ApiKey[];
        deployments: Deployment[];
        catalogModels: ModelSpec[];
        providers?: ProviderPreset[];
        onClose: () => void;
        onSaved: (saved: GatewayModelWithGrants) => void;
    }

    let { open, editing, teams, users, apiKeys, deployments, catalogModels, providers, onClose, onSaved }: Props = $props();

    let name = $state('');
    let targetModel = $state('');
    let provider = $state('openai');
    let aliases = $state('');
    let description = $state('');
    let isActive = $state(true);
    let visibility = $state<'public' | 'restricted'>('public');
    let selectedTeams = $state<string[]>([]);
    let selectedUsers = $state<string[]>([]);
    let selectedKeys = $state<string[]>([]);
    let selectedDeployments = $state<string[]>([]);
    let error = $state('');
    let saving = $state(false);
    let discovering = $state(false);
    let discoveredModels = $state<string[]>([]);
    let baseUrl = $state('');
    let apiKeyRef = $state('');

    const providerOptions = $derived(
        (providers ?? []).length > 0
            ? providers!.map((p) => ({ value: p.id, label: p.label }))
            : [
                { value: 'openai', label: 'OpenAI' },
                { value: 'anthropic', label: 'Anthropic' },
                { value: 'gemini', label: 'Gemini' },
                { value: 'other', label: 'Other' },
            ]
    );

    const selectedPreset = $derived(
        (providers ?? []).find((p) => p.id === provider) ?? null
    );

    const visibilityOptions = [
        { value: 'public', label: 'Public (All Teams & Users)' },
        { value: 'restricted', label: 'Restricted (Selected Principals)' },
    ];

    let catalogSuggestions = $derived(
        catalogModels
            .filter((m) => m.provider === provider)
            .map((m) => m.id)
    );

    let allSuggestions = $derived(
        [...new Set([...catalogSuggestions, ...discoveredModels])]
    );

    let discoveredWithSource = $derived(
        discoveredModels.map((id) => ({ id, source: `discovered:${provider}` }))
    );

    $effect(() => {
        if (open) {
            if (editing) {
                name = editing.name;
                targetModel = editing.target_model;
                provider = editing.provider;
                aliases = editing.aliases.join(', ');
                description = editing.description ?? '';
                isActive = editing.is_active;
                visibility = editing.visibility;
                selectedTeams = editing.grants
                    .filter((g) => g.principal_type === 'team')
                    .map((g) => g.principal_id);
                selectedUsers = editing.grants
                    .filter((g) => g.principal_type === 'user')
                    .map((g) => g.principal_id);
                selectedKeys = editing.grants
                    .filter((g) => g.principal_type === 'api_key')
                    .map((g) => g.principal_id);
                selectedDeployments = editing.deployment_ids;
            } else {
                name = '';
                targetModel = '';
                provider = 'openai';
                aliases = '';
                description = '';
                isActive = true;
                visibility = 'public';
                selectedTeams = [];
                selectedUsers = [];
                selectedKeys = [];
                selectedDeployments = [];
            }
            error = '';
            discoveredModels = [];
            baseUrl = '';
            apiKeyRef = '';
        }
    });

    $effect(() => {
        if (selectedPreset) {
            baseUrl = selectedPreset.default_base_url;
        }
    });

    async function discoverModels() {
        discovering = true;
        error = '';
        try {
            const results = await api.discoverProviderModels({
                provider,
                base_url: baseUrl || undefined,
                api_key_ref: apiKeyRef || undefined,
            });
            discoveredModels = results.map((r) => r.id);
        } catch (e) {
            error = e instanceof Error ? e.message : 'Failed to discover models';
        } finally {
            discovering = false;
        }
    }

    function buildGrants(): GrantInput[] {
        if (visibility === 'public') return [];
        const grants: GrantInput[] = [];
        for (const tid of selectedTeams) {
            grants.push({ principal_type: 'team', principal_id: tid });
        }
        for (const uid of selectedUsers) {
            grants.push({ principal_type: 'user', principal_id: uid });
        }
        for (const kid of selectedKeys) {
            grants.push({ principal_type: 'api_key', principal_id: kid });
        }
        return grants;
    }

    async function save() {
        if (!name.trim() || !targetModel.trim()) {
            error = 'Name and target model are required';
            return;
        }
        saving = true;
        error = '';
        try {
            const aliasList = aliases
                .split(',')
                .map((a) => a.trim())
                .filter((a) => a.length > 0);

            if (editing) {
                const updated = await api.updateAdminModel(editing.id, {
                    name: name.trim(),
                    target_model: targetModel.trim(),
                    provider,
                    aliases: aliasList,
                    description: description.trim() || null,
                    is_active: isActive,
                    visibility,
                    deployment_ids: selectedDeployments,
                    grants: buildGrants(),
                });
                onSaved(updated);
            } else {
                const created = await api.createAdminModel({
                    name: name.trim(),
                    target_model: targetModel.trim(),
                    provider,
                    aliases: aliasList,
                    description: description.trim() || null,
                    is_active: isActive,
                    visibility,
                    deployment_ids: selectedDeployments,
                    grants: buildGrants(),
                });
                onSaved(created);
            }
        } catch (e) {
            error = 'Failed to save model';
        } finally {
            saving = false;
        }
    }
</script>

<Modal open={open} size="lg" onclose={onClose}>
    <div class="p-6">
        <h2 class="text-lg font-semibold text-[var(--on-surface)] mb-4">
            {editing ? 'Edit Model & Access' : 'Add Model'}
        </h2>

        {#if error}
            <div class="mb-4 p-3 bg-[var(--error)]/10 border border-[var(--error)] rounded-lg text-sm text-[var(--error)]">
                {error}
            </div>
        {/if}

        <div class="space-y-4">
            <Select
                label="Provider"
                options={providerOptions}
                value={provider}
                onchange={(v) => { provider = v; discoveredModels = []; }}
            />

            <Input
                label="Base URL (optional)"
                bind:value={baseUrl}
                placeholder="https://api.openai.com/v1"
            />
            <Input
                label={selectedPreset?.api_key_required ? "API Key Ref" : "API Key Ref (optional for local providers)"}
                bind:value={apiKeyRef}
                placeholder="env:OPENAI_API_KEY"
            />
            <div class="flex gap-2">
                <div class="flex-1">
                    <Input
                        label="Target Model"
                        bind:value={targetModel}
                        placeholder="gpt-4o-mini"
                    />
                </div>
                <Button
                    variant="secondary"
                    size="sm"
                    class="self-end h-10"
                    onclick={discoverModels}
                    disabled={discovering}
                >
                    {discovering ? 'Discovering...' : 'Discover Models'}
                </Button>
            </div>

            {#if allSuggestions.length > 0}
                <div class="flex flex-wrap gap-1">
                    {#each allSuggestions as suggestion}
                        {@const isDiscovered = discoveredWithSource.find((d) => d.id === suggestion)}
                        <button
                            type="button"
                            class="px-2 py-1 text-xs bg-[var(--surface-container)] text-[var(--on-surface-variant)] rounded-full hover:bg-[var(--primary)]/10 hover:text-[var(--primary)] transition-colors"
                            onclick={() => { targetModel = suggestion; }}
                        >
                            {suggestion}
                            {#if isDiscovered}
                                <span class="ml-1 text-[var(--primary)]">({isDiscovered.source})</span>
                            {/if}
                        </button>
                    {/each}
                </div>
            {/if}

            <Input
                label="Logical Model Name"
                bind:value={name}
                placeholder="fast, coding-default, gpt-4o-mini"
            />

            <Input
                label="Global Aliases (optional)"
                bind:value={aliases}
                placeholder="fast, cheap"
            />

            <Input
                label="Description (optional)"
                bind:value={description}
                placeholder="Fast model for simple tasks"
            />

            {#if deployments.length > 0}
                <div>
                    <div class="block text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)] mb-2">
                        Pinned Deployments (optional)
                    </div>
                    <div class="max-h-32 overflow-y-auto border border-[var(--outline-variant)] rounded-lg p-2 space-y-1">
                        {#each deployments as dep}
                            <label class="flex items-center gap-2 text-sm text-[var(--on-surface)]">
                                <input
                                    type="checkbox"
                                    checked={selectedDeployments.includes(dep.id)}
                                    onchange={(e) => {
                                        const target = e.target as HTMLInputElement;
                                        if (target.checked) {
                                            selectedDeployments = [...selectedDeployments, dep.id];
                                        } else {
                                            selectedDeployments = selectedDeployments.filter((id) => id !== dep.id);
                                        }
                                    }}
                                />
                                {dep.name} ({dep.provider}/{dep.model})
                            </label>
                        {/each}
                    </div>
                </div>
            {/if}

            <label class="flex items-center gap-2 text-sm text-[var(--on-surface)]">
                <input
                    type="checkbox"
                    checked={isActive}
                    onchange={(e) => { isActive = (e.target as HTMLInputElement).checked; }}
                />
                Active
            </label>

            <Select
                label="Access Scope"
                options={visibilityOptions}
                value={visibility}
                onchange={(v) => { visibility = v as 'public' | 'restricted'; }}
            />

            {#if visibility === 'restricted'}
                <AccessScopeSection
                    teams={teams}
                    users={users}
                    apiKeys={apiKeys}
                    selectedTeams={selectedTeams}
                    selectedUsers={selectedUsers}
                    selectedKeys={selectedKeys}
                    onTeamsChange={(ids) => { selectedTeams = ids; }}
                    onUsersChange={(ids) => { selectedUsers = ids; }}
                    onKeysChange={(ids) => { selectedKeys = ids; }}
                />
            {/if}
        </div>

        <div class="flex justify-end gap-2 mt-6">
            <Button variant="secondary" onclick={onClose}>Cancel</Button>
            <Button onclick={save} disabled={saving}>
                {saving ? 'Saving...' : editing ? 'Update' : 'Create'}
            </Button>
        </div>
    </div>
</Modal>