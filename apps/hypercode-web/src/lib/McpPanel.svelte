<script lang="ts">
	import { webApi } from './api';
	import type { McpServerView, McpToolInfo } from './types';
	import Badge from '@hyperinfer/ui/Badge.svelte';
import Button from '@hyperinfer/ui/Button.svelte';
import Card from '@hyperinfer/ui/Card.svelte';
	import McpAddModal from './McpAddModal.svelte';

	interface Props {
		servers: McpServerView[];
		tools: McpToolInfo[];
		catalogMode: boolean;
		loadedSkills: string[];
		onrefresh?: () => void;
	}

	let { servers, tools, catalogMode, loadedSkills, onrefresh }: Props = $props();

	let addOpen = $state(false);
	let expandedTool = $state<string | null>(null);
	let actionError = $state<string | null>(null);

	async function handleLoad(name: string) {
		actionError = null;
		try {
			await webApi.loadMcpServer(name);
			onrefresh?.();
		} catch (e) {
			actionError = `Failed to load ${name}: ${e}`;
		}
	}

	async function handleUnload(name: string) {
		actionError = null;
		try {
			await webApi.unloadMcpServer(name);
			onrefresh?.();
		} catch (e) {
			actionError = `Failed to unload ${name}: ${e}`;
		}
	}

	async function handleReload(name: string) {
		actionError = null;
		try {
			await webApi.reloadMcpServer(name);
			onrefresh?.();
		} catch (e) {
			actionError = `Failed to reload ${name}: ${e}`;
		}
	}

	async function handleRemove(name: string) {
		actionError = null;
		try {
			await webApi.removeMcpServer(name);
			onrefresh?.();
		} catch (e) {
			actionError = `Failed to remove ${name}: ${e}`;
		}
	}

	async function handleCatalogToggle() {
		actionError = null;
		try {
			await webApi.setMcpCatalogMode(!catalogMode);
			onrefresh?.();
		} catch (e) {
			actionError = `Failed to toggle catalog mode: ${e}`;
		}
	}
</script>

<div class="space-y-4">
	<div class="flex items-center justify-between">
		<div class="flex items-center gap-2">
			<Button variant="secondary" size="sm" onclick={handleCatalogToggle}>
				{catalogMode ? 'Eager Mode' : 'Catalog Mode'}
			</Button>
			<Badge variant={catalogMode ? 'success' : 'neutral'} label={catalogMode ? 'Catalog' : 'Eager'} />
		</div>
		<div class="flex items-center gap-2">
			<Button variant="secondary" size="sm" onclick={onrefresh}>Refresh</Button>
			<Button variant="primary" size="sm" onclick={() => (addOpen = true)}>+ Add Server</Button>
		</div>
	</div>

	{#if actionError}
		<div class="mb-4 p-3 bg-[var(--error)]/10 border border-[var(--error)] rounded-lg text-sm text-[var(--error)]">
			{actionError}
		</div>
	{/if}

	{#if loadedSkills.length > 0}
		<div class="flex flex-wrap gap-1">
			<span class="text-xs text-[var(--on-surface-variant)]">Loaded skills:</span>
			{#each loadedSkills as skill}
				<Badge variant="info" label={skill} />
			{/each}
		</div>
	{/if}

	{#if servers.length === 0}
		<p class="text-sm text-[var(--on-surface-variant)]">No MCP servers configured.</p>
	{:else}
		{#each servers as server}
			<Card>
				<div class="p-4">
					<div class="flex items-center justify-between mb-2">
						<div class="flex items-center gap-2">
							<span class="font-medium">{server.name}</span>
							<Badge variant="neutral" label={server.transport_type} />
							{#if server.status.state === 'connected'}
								<Badge variant="success" label="connected" />
							{:else if server.status.state === 'error'}
								<Badge variant="error" label="error" />
							{:else}
								<Badge variant="neutral" label="disconnected" />
							{/if}
						</div>
						<span class="text-xs text-[var(--on-surface-variant)]">{server.tool_count} tools</span>
					</div>
					{#if server.status.state === 'error'}
						<p class="text-xs text-[var(--error)] mb-2">{server.status.message}</p>
					{/if}
					{#if Object.keys(server.env_masked).length > 0}
						<p class="text-xs text-[var(--on-surface-variant)] mb-1">
							Env: {Object.keys(server.env_masked).join(', ')}
						</p>
					{/if}
					{#if Object.keys(server.headers_masked).length > 0}
						<p class="text-xs text-[var(--on-surface-variant)] mb-2">
							Headers: {Object.keys(server.headers_masked).join(', ')}
						</p>
					{/if}
					<div class="flex gap-1">
						{#if server.status.state !== 'connected'}
							<Button variant="secondary" size="sm" onclick={() => handleLoad(server.name)}>Load</Button>
						{:else}
							<Button variant="secondary" size="sm" onclick={() => handleUnload(server.name)}>Unload</Button>
							<Button variant="secondary" size="sm" onclick={() => handleReload(server.name)}>Reload</Button>
						{/if}
						<Button variant="secondary" size="sm" onclick={() => handleRemove(server.name)}>Remove</Button>
					</div>
				</div>
			</Card>
		{/each}
	{/if}

	<div>
		<h3 class="text-sm font-semibold mb-2">Discovered Tools</h3>
		{#if tools.length === 0}
			<p class="text-sm text-[var(--on-surface-variant)]">No tools discovered.</p>
		{:else}
			{#each tools as tool}
				<div class="mb-2 border border-[var(--ghost-border)] rounded-lg p-3">
					<div class="flex items-center justify-between">
						<span class="font-mono text-sm">{tool.namespaced_name}</span>
						<Button
							variant="secondary"
							size="sm"
							onclick={() => (expandedTool = expandedTool === tool.namespaced_name ? null : tool.namespaced_name)}
						>
							{expandedTool === tool.namespaced_name ? 'Hide schema' : 'Show schema'}
						</Button>
					</div>
					<p class="text-xs text-[var(--on-surface-variant)] mt-1">{tool.description}</p>
					{#if expandedTool === tool.namespaced_name}
						<details class="mt-2">
							<summary class="text-xs cursor-pointer">Input schema</summary>
							<pre class="text-xs bg-[var(--surface-container)] p-2 rounded mt-1 overflow-auto">
{JSON.stringify(tool.input_schema, null, 2)}</pre>
						</details>
					{/if}
				</div>
			{/each}
		{/if}
	</div>
</div>

<McpAddModal open={addOpen} onclose={() => (addOpen = false)} onadded={onrefresh} />
