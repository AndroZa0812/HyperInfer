<script lang="ts">
    import { api } from '#lib/api';
    import type { ProviderInstance, ProviderPreset } from '#lib/types';
    import { onMount } from 'svelte';
    import Card from '@hyperinfer/ui/Card.svelte';
    import Button from '@hyperinfer/ui/Button.svelte';
    import Badge from '@hyperinfer/ui/Badge.svelte';
    import Input from '@hyperinfer/ui/Input.svelte';
    import Modal from '@hyperinfer/ui/Modal.svelte';
    import ProviderInstanceModal from './ProviderInstanceModal.svelte';
    import DiscoverModelsModal from '../models/DiscoverModelsModal.svelte';

    let instances = $state<ProviderInstance[]>([]);
    let presets = $state<ProviderPreset[]>([]);
    let allowLocalhostUpstreams = $state(false);
    let loading = $state(true);
    let search = $state('');
    let modalOpen = $state(false);
    let editing = $state<ProviderInstance | null>(null);
    let deletingInstance = $state<ProviderInstance | null>(null);
    let deleting = $state(false);
    let discoverOpen = $state(false);
    let discoverInstance = $state<ProviderInstance | null>(null);
    let togglingIds = $state(new Set<string>());
    let error = $state('');

    let filtered = $derived(
        instances.filter((i) =>
            search === '' ||
            i.name.toLowerCase().includes(search.toLowerCase()) ||
            (i.preset_id ?? '').toLowerCase().includes(search.toLowerCase()) ||
            i.base_url.toLowerCase().includes(search.toLowerCase())
        )
    );
    let activeCount = $derived(instances.filter((i) => i.is_active).length);
    let keyedCount = $derived(instances.filter((i) => i.api_key_configured).length);

    async function loadAll() {
        loading = true;
        error = '';
        try {
            const [instancesRes, presetsRes] = await Promise.allSettled([
                api.getProviderInstances(),
                api.getProviderPresets(),
            ]);
            if (instancesRes.status === 'fulfilled') {
                instances = instancesRes.value;
            } else {
                error = 'Failed to load provider instances';
            }
            if (presetsRes.status === 'fulfilled') {
                presets = presetsRes.value.providers;
                allowLocalhostUpstreams = presetsRes.value.allow_localhost_upstreams;
            }
        } finally {
            loading = false;
        }
    }

    async function toggleActive(instance: ProviderInstance) {
        if (togglingIds.has(instance.id)) return;
        togglingIds = new Set(togglingIds).add(instance.id);
        try {
            await api.updateProviderInstance(instance.id, { is_active: !instance.is_active });
            await loadAll();
        } catch (e) {
            error = e instanceof Error ? e.message : 'Failed to update provider';
        } finally {
            const next = new Set(togglingIds);
            next.delete(instance.id);
            togglingIds = next;
        }
    }

    async function deleteInstance() {
        if (!deletingInstance) return;
        deleting = true;
        try {
            await api.deleteProviderInstance(deletingInstance.id);
            deletingInstance = null;
            await loadAll();
        } catch (e) {
            error = e instanceof Error ? e.message : 'Failed to delete provider';
        } finally {
            deleting = false;
        }
    }

    function openAdd() {
        editing = null;
        modalOpen = true;
    }

    function openEdit(instance: ProviderInstance) {
        editing = instance;
        modalOpen = true;
    }

    function openDiscover(instance: ProviderInstance) {
        discoverInstance = instance;
        discoverOpen = true;
    }

    onMount(loadAll);
</script>

<div class="space-y-6">
    <div class="flex items-start justify-between">
        <div>
            <h1 class="text-2xl font-semibold text-[var(--on-surface)]">Providers</h1>
            <p class="text-sm text-[var(--on-surface-variant)] mt-1">
                Upstream provider instances persisted on this gateway. Credentials stay server-side;
                connected HyperCode clients see this pool read-only.
            </p>
        </div>
        <Button onclick={openAdd}>Add Provider</Button>
    </div>

    {#if error}
        <div class="p-3 bg-[var(--error)]/10 border border-[var(--error)] rounded-lg text-sm text-[var(--error)]">{error}</div>
    {/if}

    <div class="grid grid-cols-3 gap-4">
        <Card>
            <div class="p-4">
                <p class="text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Total Providers</p>
                <p class="text-2xl font-semibold text-[var(--on-surface)] mt-1">{instances.length}</p>
            </div>
        </Card>
        <Card>
            <div class="p-4">
                <p class="text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Active</p>
                <p class="text-2xl font-semibold text-[var(--on-surface)] mt-1">{activeCount}</p>
            </div>
        </Card>
        <Card>
            <div class="p-4">
                <p class="text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">With Key</p>
                <p class="text-2xl font-semibold text-[var(--on-surface)] mt-1">{keyedCount}</p>
            </div>
        </Card>
    </div>

    <div class="flex items-center gap-3">
        <Input placeholder="Search providers..." bind:value={search} class="flex-1" />
    </div>

    <Card>
        <div class="overflow-x-auto">
            <table class="w-full">
                <thead>
                    <tr class="border-b border-[var(--outline-variant)]">
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Provider</th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Preset</th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Kind</th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Base URL</th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Key</th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Status</th>
                        <th class="text-left px-4 py-3 text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)]">Actions</th>
                    </tr>
                </thead>
                <tbody>
                    {#if loading}
                        <tr><td colspan="7" class="px-4 py-8 text-center text-[var(--on-surface-variant)]">Loading...</td></tr>
                    {:else if filtered.length === 0}
                        <tr>
                            <td colspan="7" class="px-4 py-8 text-center text-[var(--on-surface-variant)]">
                                {instances.length === 0 ? 'No providers yet. Add your first provider to get started.' : 'No providers match your filters.'}
                            </td>
                        </tr>
                    {:else}
                        {#each filtered as instance}
                            <tr class="border-b border-[var(--outline-variant)] hover:bg-[var(--surface-container)]/50 transition-colors">
                                <td class="px-4 py-3">
                                    <div class="font-medium text-[var(--on-surface)]">{instance.name}</div>
                                </td>
                                <td class="px-4 py-3">
                                    <Badge variant="neutral" label={instance.preset_id ?? 'custom'} />
                                </td>
                                <td class="px-4 py-3">
                                    <Badge variant="neutral" label={instance.kind} />
                                </td>
                                <td class="px-4 py-3">
                                    <div class="text-sm text-[var(--on-surface-variant)] break-all">{instance.base_url}</div>
                                </td>
                                <td class="px-4 py-3">
                                    {#if instance.api_key_configured}
                                        <Badge variant="success" label={instance.masked_hint ?? 'configured'} />
                                    {:else}
                                        <span class="text-sm text-[var(--on-surface-variant)]">—</span>
                                    {/if}
                                </td>
                                <td class="px-4 py-3">
                                    <Button variant={instance.is_active ? 'primary' : 'secondary'} size="sm" disabled={togglingIds.has(instance.id)} onclick={() => toggleActive(instance)}>
                                        {instance.is_active ? 'Active' : 'Inactive'}
                                    </Button>
                                </td>
                                <td class="px-4 py-3">
                                    <div class="flex gap-2">
                                        <Button variant="secondary" size="sm" onclick={() => openDiscover(instance)}>Discover</Button>
                                        <Button variant="secondary" size="sm" onclick={() => openEdit(instance)}>Edit</Button>
                                        <Button variant="ghost" size="sm" onclick={() => { deletingInstance = instance; }}>Delete</Button>
                                    </div>
                                </td>
                            </tr>
                        {/each}
                    {/if}
                </tbody>
            </table>
        </div>
    </Card>

    <ProviderInstanceModal
        open={modalOpen}
        editing={editing}
        presets={presets}
        onClose={() => { modalOpen = false; editing = null; }}
        onSaved={async () => {
            modalOpen = false;
            editing = null;
            await loadAll();
        }}
    />

    <DiscoverModelsModal
        open={discoverOpen}
        providers={presets}
        allowLocalhostUpstreams={allowLocalhostUpstreams}
        providerInstance={discoverInstance}
        onClose={() => { discoverOpen = false; discoverInstance = null; }}
        onImported={async () => { await loadAll(); }}
    />

    {#if deletingInstance}
        <Modal open={true} onclose={() => { deletingInstance = null; }}>
            <div class="p-6">
                <h2 class="text-lg font-semibold text-[var(--on-surface)] mb-2">Delete Provider</h2>
                <p class="text-sm text-[var(--on-surface-variant)] mb-6">
                    Delete provider instance <strong>{deletingInstance.name}</strong>? Deployments referencing it
                    will fail closed until re-pointed.
                </p>
                <div class="flex justify-end gap-2">
                    <Button variant="ghost" onclick={() => { deletingInstance = null; }}>Cancel</Button>
                    <Button variant="primary" onclick={deleteInstance} disabled={deleting}>
                        {deleting ? 'Deleting...' : 'Delete'}
                    </Button>
                </div>
            </div>
        </Modal>
    {/if}
</div>
