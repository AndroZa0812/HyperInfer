<script lang="ts">
    import { api } from '#lib/api';
    import type {
        GatewayModelWithGrants,
        Team,
        User,
        ApiKey,
        Deployment,
        ModelSpec,
        ProviderPreset,
    } from '#lib/types';
    import { onMount } from 'svelte';
    import Card from '@hyperinfer/ui/Card.svelte';
    import Button from '@hyperinfer/ui/Button.svelte';
    import Badge from '@hyperinfer/ui/Badge.svelte';
    import Input from '@hyperinfer/ui/Input.svelte';
    import Select from '@hyperinfer/ui/Select.svelte';
    import Modal from '@hyperinfer/ui/Modal.svelte';
    import ModelAccessModal from './ModelAccessModal.svelte';
    import DiscoverModelsModal from './DiscoverModelsModal.svelte';

    let models = $state<GatewayModelWithGrants[]>([]);
    let teams = $state<Team[]>([]);
    let users = $state<User[]>([]);
    let apiKeys = $state<ApiKey[]>([]);
    let deployments = $state<Deployment[]>([]);
    let catalogModels = $state<ModelSpec[]>([]);
    let providers = $state<ProviderPreset[]>([]);
    let allowLocalhostUpstreams = $state(false);
    let loading = $state(true);
    let search = $state('');
    let visibilityFilter = $state<'all' | 'public' | 'restricted'>('all');
    let modalOpen = $state(false);
    let editingModel = $state<GatewayModelWithGrants | null>(null);
    let deletingModel = $state<GatewayModelWithGrants | null>(null);
    let deleting = $state(false);
    let refreshing = $state(false);
    let showDiscoverModal = $state(false);

    let filteredModels = $derived(
        models.filter((m) => {
            const matchesSearch =
                search === '' ||
                m.name.toLowerCase().includes(search.toLowerCase()) ||
                m.aliases.some((a) => a.toLowerCase().includes(search.toLowerCase()));
            const matchesVisibility =
                visibilityFilter === 'all' || m.visibility === visibilityFilter;
            return matchesSearch && matchesVisibility;
        })
    );

    let publicCount = $derived(models.filter((m) => m.visibility === 'public').length);
    let restrictedCount = $derived(models.filter((m) => m.visibility === 'restricted').length);
    let activeDeploymentsCount = $derived(deployments.filter((d) => d.is_active).length);

    function getCatalogSpec(model: GatewayModelWithGrants): ModelSpec | null {
        return catalogModels.find(
            (spec) => spec.provider === model.provider && spec.id === model.target_model
        ) ?? null;
    }

    function formatContextWindow(windowSize?: number): string {
        if (!windowSize) return '—';
        if (windowSize >= 1000000) return `${windowSize / 1000000}M ctx`;
        return `${windowSize / 1000}k ctx`;
    }

    function formatPricing(spec: ModelSpec | null): string {
        if (!spec?.pricing) return '—';
        const input = spec.pricing.input_per_1m_usd;
        const output = spec.pricing.output_per_1m_usd;
        return `$${input.toFixed(2)} / $${output.toFixed(2)}`;
    }

    function getAccessLabel(model: GatewayModelWithGrants): string {
        if (model.visibility === 'public') return 'Public';
        const teamCount = model.grants.filter((g) => g.principal_type === 'team').length;
        const userCount = model.grants.filter((g) => g.principal_type === 'user').length;
        const keyCount = model.grants.filter((g) => g.principal_type === 'api_key').length;
        return `Restricted: ${teamCount} teams · ${userCount} users · ${keyCount} keys`;
    }

    async function loadAll() {
        loading = true;
        try {
            const [modelsRes, teamsRes, usersRes, keysRes, depsRes, catalogRes, presetsRes] =
                await Promise.allSettled([
                    api.getAdminModels(),
                    api.getTeams(),
                    api.getUsers(),
                    api.getKeys(),
                    api.getDeployments(''),
                    api.getCatalog(),
                    api.getProviderPresets(),
                ]);

            if (modelsRes.status === 'fulfilled') models = modelsRes.value;
            if (teamsRes.status === 'fulfilled') teams = teamsRes.value;
            if (usersRes.status === 'fulfilled') users = usersRes.value;
            if (keysRes.status === 'fulfilled') apiKeys = keysRes.value;
            if (depsRes.status === 'fulfilled') deployments = depsRes.value;
            if (catalogRes.status === 'fulfilled') catalogModels = catalogRes.value.models;
            if (presetsRes.status === 'fulfilled') {
                providers = presetsRes.value.providers;
                allowLocalhostUpstreams = presetsRes.value.allow_localhost_upstreams;
            }
        } finally {
            loading = false;
        }
    }

    async function refreshCatalog() {
        refreshing = true;
        try {
            await api.refreshCatalog();
            const res = await api.getCatalog();
            catalogModels = res.models;
        } finally {
            refreshing = false;
        }
    }

    async function toggleActive(model: GatewayModelWithGrants) {
        try {
            await api.updateAdminModel(model.id, { is_active: !model.is_active });
            await loadAll();
        } catch (e) {
            console.error('Failed to toggle active', e);
        }
    }

    async function deleteModel() {
        if (!deletingModel) return;
        deleting = true;
        try {
            await api.deleteAdminModel(deletingModel.id);
            await loadAll();
        } finally {
            deleting = false;
            deletingModel = null;
        }
    }

    function openEdit(model: GatewayModelWithGrants) {
        editingModel = model;
        modalOpen = true;
    }

    function openAdd() {
        editingModel = null;
        modalOpen = true;
    }

    onMount(loadAll);
</script>

<div class="space-y-6">
    <div class="flex items-start justify-between">
        <div>
            <h1 class="text-2xl font-semibold text-[var(--on-surface)]">Models & Access</h1>
            <p class="text-sm text-[var(--on-surface-variant)] mt-1">
                Centralized logical models, global aliases, deployment mapping, and visibility controls.
            </p>
        </div>
        <div class="flex gap-2">
            <Button variant="secondary" onclick={() => { showDiscoverModal = true; }}>
                Discover Local / Provider Models
            </Button>
            <Button onclick={openAdd}>Add Model</Button>
        </div>
    </div>

    <div class="grid grid-cols-4 gap-4">
        <Card>
            <div class="p-4">
                <p class="text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                    Total Models
                </p>
                <p class="text-2xl font-semibold text-[var(--on-surface)] mt-1">{models.length}</p>
            </div>
        </Card>
        <Card>
            <div class="p-4">
                <p class="text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                    Public
                </p>
                <p class="text-2xl font-semibold text-[var(--on-surface)] mt-1">{publicCount}</p>
            </div>
        </Card>
        <Card>
            <div class="p-4">
                <p class="text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                    Restricted
                </p>
                <p class="text-2xl font-semibold text-[var(--on-surface)] mt-1">{restrictedCount}</p>
            </div>
        </Card>
        <Card>
            <div class="p-4">
                <p class="text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                    Active Deployments
                </p>
                <p class="text-2xl font-semibold text-[var(--on-surface)] mt-1">{activeDeploymentsCount}</p>
            </div>
        </Card>
    </div>

    <div class="flex items-center gap-3">
        <Input
            placeholder="Search models or aliases..."
            bind:value={search}
            class="flex-1"
        />
        <Select
            options={[
                { value: 'all', label: 'All' },
                { value: 'public', label: 'Public' },
                { value: 'restricted', label: 'Restricted' },
            ]}
            value={visibilityFilter}
            onchange={(v) => { visibilityFilter = v as 'all' | 'public' | 'restricted'; }}
            class="w-40"
        />
        <Button variant="secondary" onclick={refreshCatalog} disabled={refreshing}>
            {refreshing ? 'Refreshing...' : 'Refresh Catalog'}
        </Button>
    </div>

    <Card>
        <div class="overflow-x-auto">
            <table class="w-full">
                <thead>
                    <tr class="border-b border-[var(--outline-variant)]">
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                            Model & Aliases
                        </th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                            Target & Provider
                        </th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                            Deployments
                        </th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                            Context & Pricing
                        </th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                            Access Visibility
                        </th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                            Status
                        </th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">
                            Actions
                        </th>
                    </tr>
                </thead>
                <tbody>
                    {#if loading}
                        <tr>
                            <td colspan="7" class="px-4 py-8 text-center text-[var(--on-surface-variant)]">
                                Loading...
                            </td>
                        </tr>
                    {:else if filteredModels.length === 0}
                        <tr>
                            <td colspan="7" class="px-4 py-8 text-center text-[var(--on-surface-variant)]">
                                {models.length === 0
                                    ? 'No models yet. Add your first model to get started.'
                                    : 'No models match your filters.'}
                            </td>
                        </tr>
                    {:else}
                        {#each filteredModels as model}
                            <tr class="border-b border-[var(--outline-variant)] hover:bg-[var(--surface-container)]/50 transition-colors">
                                <td class="px-4 py-3">
                                    <div class="font-medium text-[var(--on-surface)]">{model.name}</div>
                                    {#if model.display_name}
                                        <div class="text-xs text-[var(--on-surface-variant)]">{model.display_name}</div>
                                    {/if}
                                    {#if model.aliases.length > 0}
                                        <div class="flex flex-wrap gap-1 mt-1">
                                            {#each model.aliases as alias}
                                                <Badge variant="neutral" label={alias} />
                                            {/each}
                                        </div>
                                    {/if}
                                    {#if getCatalogSpec(model)?.source?.startsWith('discovered:')}
                                        <div class="mt-1">
                                            <Badge variant="neutral" label={getCatalogSpec(model)?.source ?? ""} />
                                        </div>
                                    {/if}
                                </td>
                                <td class="px-4 py-3">
                                    <div class="text-sm text-[var(--on-surface)]">{model.target_model}</div>
                                    <Badge variant="neutral" label={model.provider} />
                                </td>
                                <td class="px-4 py-3">
                                    <Badge
                                        variant={model.active_deployments > 0 ? 'success' : 'warning'}
                                        label={`${model.active_deployments} active`}
                                    />
                                    <div class="text-xs text-[var(--on-surface-variant)] mt-1">
                                        {model.matching_deployments} total
                                    </div>
                                </td>
                                <td class="px-4 py-3">
                                    {#if getCatalogSpec(model)}
                                        <div class="text-sm text-[var(--on-surface)]">
                                            {formatContextWindow(getCatalogSpec(model)?.context_window)}
                                        </div>
                                        <div class="text-xs text-[var(--on-surface-variant)]">
                                            {formatPricing(getCatalogSpec(model))}
                                        </div>
                                    {:else}
                                        <span class="text-sm text-[var(--on-surface-variant)]">—</span>
                                    {/if}
                                </td>
                                <td class="px-4 py-3">
                                    <Badge
                                        variant={model.visibility === 'public' ? 'success' : 'warning'}
                                        label={getAccessLabel(model)}
                                    />
                                </td>
                                <td class="px-4 py-3">
                                    <Button
                                        variant={model.is_active ? 'primary' : 'secondary'}
                                        size="sm"
                                        onclick={() => toggleActive(model)}
                                    >
                                        {model.is_active ? 'Active' : 'Inactive'}
                                    </Button>
                                </td>
                                <td class="px-4 py-3">
                                    <div class="flex gap-2">
                                        <Button variant="secondary" size="sm" onclick={() => openEdit(model)}>
                                            Edit
                                        </Button>
                                        <Button
                                            variant="ghost"
                                            size="sm"
                                            onclick={() => { deletingModel = model; }}
                                        >
                                            Delete
                                        </Button>
                                    </div>
                                </td>
                            </tr>
                        {/each}
                    {/if}
                </tbody>
            </table>
        </div>
    </Card>

    <ModelAccessModal
        open={modalOpen}
        editing={editingModel}
        teams={teams}
        users={users}
        apiKeys={apiKeys}
        deployments={deployments}
        catalogModels={catalogModels}
        providers={providers}
        onClose={() => { modalOpen = false; editingModel = null; }}
        onSaved={async (saved) => {
            modalOpen = false;
            editingModel = null;
            await loadAll();
        }}
    />

    <DiscoverModelsModal
        open={showDiscoverModal}
        providers={providers}
        allowLocalhostUpstreams={allowLocalhostUpstreams}
        onClose={() => { showDiscoverModal = false; }}
        onImported={async () => {
            showDiscoverModal = false;
            await loadAll();
        }}
    />

    <Modal open={deletingModel !== null} onclose={() => { deletingModel = null; }}>
        <div class="p-6">
            <h2 class="text-lg font-semibold text-[var(--on-surface)] mb-2">Delete Model</h2>
            <p class="text-sm text-[var(--on-surface-variant)] mb-4">
                Are you sure you want to delete "{deletingModel?.name}"? This will remove all access grants.
            </p>
            <div class="flex justify-end gap-2">
                <Button variant="secondary" onclick={() => { deletingModel = null; }}>Cancel</Button>
                <Button variant="primary" onclick={deleteModel} disabled={deleting}>
                    {deleting ? 'Deleting...' : 'Delete'}
                </Button>
            </div>
        </div>
    </Modal>
</div>