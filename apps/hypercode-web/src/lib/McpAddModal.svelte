<script lang="ts">
	import { webApi } from './api';
	import type { McpTransportConfig } from './types';
	import Button from '@hyperinfer/ui/Button.svelte';
import Input from '@hyperinfer/ui/Input.svelte';
import Modal from '@hyperinfer/ui/Modal.svelte';

	interface Props {
		open?: boolean;
		onclose?: () => void;
		onadded?: () => void;
	}

	let { open = $bindable(false), onclose, onadded }: Props = $props();

	let name = $state('');
	let transportType = $state<'stdio' | 'streamable_http' | 'sse' | 'gateway'>('stdio');
	let command = $state('');
	let args = $state('');
	let url = $state('');
	let envLines = $state('');
	let headersLines = $state('');
	let error = $state('');
	let saving = $state(false);

	const transportOptions = [
		{ value: 'stdio', label: 'stdio' },
		{ value: 'streamable_http', label: 'streamable_http' },
		{ value: 'sse', label: 'sse' },
		{ value: 'gateway', label: 'gateway' }
	];

	function parseKvLines(text: string): Record<string, string> {
		const result: Record<string, string> = {};
		for (const line of text.split('\n')) {
			const trimmed = line.trim();
			if (!trimmed) continue;
			const idx = trimmed.indexOf('=');
			if (idx <= 0) continue;
			result[trimmed.slice(0, idx).trim()] = trimmed.slice(idx + 1).trim();
		}
		return result;
	}

	async function submit() {
		error = '';
		if (!name.trim()) {
			error = 'Name is required';
			return;
		}
		let transport: McpTransportConfig;
		if (transportType === 'stdio') {
			if (!command.trim()) {
				error = 'Command is required for stdio transport';
				return;
			}
			transport = {
				type: 'stdio',
				command: command.trim(),
				args: args
					.trim()
					.split(/\s+/)
					.filter(Boolean),
				env: parseKvLines(envLines)
			};
		} else {
			if (!url.trim()) {
				error = 'URL is required for HTTP transports';
				return;
			}
			transport = {
				type: transportType,
				url: url.trim(),
				headers: parseKvLines(headersLines)
			};
		}
		saving = true;
		try {
			await webApi.addMcpServer({ name: name.trim(), transport });
			onadded?.();
			open = false;
			reset();
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			saving = false;
		}
	}

	function reset() {
		name = '';
		command = '';
		args = '';
		url = '';
		envLines = '';
		headersLines = '';
		error = '';
	}
</script>

<Modal open={open} onclose={() => { open = false; onclose?.(); }}>
	<div class="p-6">
		<h2 class="text-lg font-semibold mb-4">Add MCP Server</h2>
		<div class="space-y-4">
			<Input label="Name" bind:value={name} placeholder="my-server" />
			<div class="space-y-2">
				<label for="transport-select" class="block text-sm font-medium text-[var(--on-surface)]">Transport</label>
				<select
					id="transport-select"
					value={transportType}
					onchange={(e: Event) => (transportType = (e.target as HTMLSelectElement).value as typeof transportType)}
					class="bg-[var(--surface-container-low)] text-[var(--on-surface)] border border-[var(--ghost-border)] rounded-lg px-3 py-2 text-sm w-full"
				>
					{#each transportOptions as opt}
						<option value={opt.value}>{opt.label}</option>
					{/each}
				</select>
			</div>
			{#if transportType === 'stdio'}
				<Input label="Command" bind:value={command} placeholder="/usr/bin/mcp-server" />
				<Input label="Args (space-separated)" bind:value={args} placeholder="--flag value" />
				<Input
					label="Env (KEY=VALUE per line)"
					bind:value={envLines}
					placeholder="API_KEY=secret"
				/>
			{:else}
				<Input label="URL" bind:value={url} placeholder="https://mcp.example.com" />
				<Input
					label="Headers (KEY=VALUE per line)"
					bind:value={headersLines}
					placeholder="Authorization=Bearer $API_TOKEN"
				/>
			{/if}
			{#if error}
				<p class="text-sm text-[var(--error)]">{error}</p>
			{/if}
			<div class="flex justify-end gap-2">
				<Button variant="secondary" onclick={() => { open = false; onclose?.(); }}>Cancel</Button>
				<Button variant="primary" onclick={submit} disabled={saving}>{saving ? 'Adding...' : 'Add'}</Button>
			</div>
		</div>
	</div>
</Modal>
