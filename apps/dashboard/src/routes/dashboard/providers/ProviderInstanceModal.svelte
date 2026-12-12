<script lang="ts">
    import { api } from '#lib/api';
    import type { ProviderInstance, ProviderPreset } from '#lib/types';
    import Modal from '@hyperinfer/ui/Modal.svelte';
    import Button from '@hyperinfer/ui/Button.svelte';
    import Input from '@hyperinfer/ui/Input.svelte';
    import Select from '@hyperinfer/ui/Select.svelte';

    interface Props {
        open: boolean;
        editing: ProviderInstance | null;
        presets: ProviderPreset[];
        onClose: () => void;
        onSaved: () => Promise<void> | void;
    }

    let { open, editing, presets, onClose, onSaved }: Props = $props();

    let name = $state('');
    let presetId = $state('');
    let kind = $state('custom');
    let baseUrl = $state('');
    let apiKey = $state('');
    let clearKey = $state(false);
    let headersText = $state('');
    let saving = $state(false);
    let error = $state('');

    const presetOptions = $derived([
        { value: '', label: 'Custom (no preset)' },
        ...presets.map((p) => ({ value: p.id, label: p.label })),
    ]);
    const kindOptions = [
        { value: 'local', label: 'Local' },
        { value: 'gateway', label: 'Gateway' },
        { value: 'custom', label: 'Custom' },
    ];
    const selectedPreset = $derived(presets.find((p) => p.id === presetId) ?? null);

    $effect(() => {
        if (open) {
            name = editing?.name ?? '';
            presetId = editing?.preset_id ?? '';
            kind = editing?.kind ?? 'custom';
            baseUrl = editing?.base_url ?? '';
            apiKey = '';
            clearKey = false;
            headersText = editing?.headers ? JSON.stringify(editing.headers, null, 2) : '';
            error = '';
        }
    });

    function onPresetChange(value: string) {
        presetId = value;
        const preset = presets.find((p) => p.id === value);
        if (preset) {
            if (preset.default_base_url) baseUrl = preset.default_base_url;
            if (preset.kind) kind = preset.kind;
            // Session-header presets (OpenCode Go) need a stable header;
            // generate one when none is present yet.
            if (preset.requires_session_header && !headersText.trim()) {
                const session = `ses_${crypto.randomUUID().replaceAll('-', '')}`;
                headersText = JSON.stringify({ 'x-opencode-session': session }, null, 2);
            }
        }
    }

    async function save() {
        if (!name.trim()) { error = 'Name is required'; return; }
        if (!baseUrl.trim()) { error = 'Base URL is required'; return; }
        let headers: Record<string, unknown> | undefined;
        if (headersText.trim()) {
            try {
                const parsed = JSON.parse(headersText);
                if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
                    error = 'Headers must be a JSON object';
                    return;
                }
                headers = parsed;
            } catch {
                error = 'Headers must be valid JSON';
                return;
            }
        }
        saving = true;
        error = '';
        try {
            if (editing) {
                await api.updateProviderInstance(editing.id, {
                    name: name.trim(),
                    preset_id: presetId || null,
                    kind,
                    base_url: baseUrl.trim(),
                    // Blank = keep the stored secret (server-side write-only);
                    // explicit null (clearKey) clears it.
                    api_key_ref: clearKey ? null : apiKey.trim() ? apiKey.trim() : undefined,
                    // Blank headers on edit = explicitly clear (null).
                    headers: headersText.trim() ? headers : null,
                    is_active: editing.is_active,
                });
            } else {
                await api.createProviderInstance({
                    name: name.trim(),
                    preset_id: presetId || undefined,
                    kind,
                    base_url: baseUrl.trim(),
                    api_key_ref: apiKey.trim() ? apiKey.trim() : undefined,
                    headers,
                    is_active: true,
                });
            }
            await onSaved();
        } catch (e) {
            error = e instanceof Error ? e.message : 'Failed to save provider';
        } finally {
            saving = false;
        }
    }
</script>

<Modal open={open} size="lg" onclose={onClose}>
    <div class="p-6">
        <h2 class="text-lg font-semibold text-[var(--on-surface)] mb-4">
            {editing ? 'Edit Provider' : 'Add Provider'}
        </h2>
        {#if error}
            <div class="mb-4 p-3 bg-[var(--error)]/10 border border-[var(--error)] rounded-lg text-sm text-[var(--error)]">{error}</div>
        {/if}
        <div class="space-y-4">
            <Input label="Name" bind:value={name} placeholder="e.g. nim, opencode-go, ollama" />
            <Select label="Preset" options={presetOptions} value={presetId} onchange={onPresetChange} />
            {#if selectedPreset?.notes}
                <div class="text-xs text-[var(--on-surface-variant)]">{selectedPreset.notes}</div>
            {/if}
            <Select label="Kind" options={kindOptions} value={kind} onchange={(v) => { kind = v; }} />
            <Input label="Base URL" bind:value={baseUrl} placeholder="https://integrate.api.nvidia.com/v1" />
            <Input
                label={editing ? 'API Key (leave blank to keep)' : 'API Key'}
                type="password"
                disabled={clearKey}
                bind:value={apiKey}
                placeholder={editing ? 'env:OPENAI_API_KEY, $VAR, or literal' : 'env:OPENAI_API_KEY, $VAR, or literal'}
            />
            {#if editing?.api_key_configured}
                <label class="flex items-center gap-2 text-sm text-[var(--on-surface)]">
                    <input type="checkbox" bind:checked={clearKey} />
                    Clear saved key
                </label>
            {/if}
            <Input label="Headers (JSON, optional)" bind:value={headersText} placeholder={'{"x-opencode-session": "ses_…"}'} />
        </div>
        <div class="flex justify-end gap-2 mt-6">
            <Button variant="ghost" onclick={onClose}>Cancel</Button>
            <Button variant="primary" onclick={save} disabled={saving}>
                {saving ? 'Saving...' : editing ? 'Update' : 'Create'}
            </Button>
        </div>
    </div>
</Modal>
