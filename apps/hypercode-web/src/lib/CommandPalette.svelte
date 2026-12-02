<script lang="ts">
	import { tick } from 'svelte';
	import type {
		AgentUiMode,
		DiscoveredModelInfo,
		McpServerView,
		SessionSummary,
		SlashCommandInfo
	} from './types.js';

	let {
		open = $bindable(false),
		sessions = [],
		activeSessionId = null,
		models = [],
		activeModel = '',
		mcpServers = [],
		slashCommands = [],
		activeMode = 'build',
		onSelectSession = () => {},
		onNewSession = () => {},
		onSelectModel = () => {},
		onToggleMcpServer = () => {},
		onOpenSettings = () => {},
		onOpenGateway = () => {},
		onRunSlashCommand = () => {},
		onSwitchMode = () => {}
	} = $props();

	let query = $state('');
	let selectedIndex = $state(0);
	let inputEl: HTMLInputElement | null = null;

	$effect(() => {
		if (open) {
			query = '';
			selectedIndex = 0;
			tick().then(() => inputEl?.focus());
		}
	});

	interface PaletteItem {
		id: string;
		label: string;
		sublabel?: string;
		category: string;
		icon: string;
		action: () => void;
	}

	function fuzzyMatch(text: string, query: string): number {
		if (!query) return 0;
		const t = text.toLowerCase();
		const q = query.toLowerCase();
		if (t === q) return 100;
		if (t.startsWith(q)) return 90;
		if (t.includes(q)) return 80;
		// Subsequence match
		let qi = 0;
		let score = 0;
		for (let ti = 0; ti < t.length && qi < q.length; ti++) {
			if (t[ti] === q[qi]) {
				score += 10;
				qi++;
			}
		}
		return qi === q.length ? score : -1;
	}

	function buildItems(): PaletteItem[] {
		const items: PaletteItem[] = [];

		// Modes
		const modes: { mode: AgentUiMode; label: string; desc: string }[] = [
			{ mode: 'build', label: 'Build Mode', desc: 'Execute changes directly' },
			{ mode: 'plan', label: 'Plan Mode', desc: 'Review before executing' },
			{ mode: 'chat', label: 'Chat Mode', desc: 'Conversational only' }
		];
		for (const m of modes) {
			items.push({
				id: `mode-${m.mode}`,
				label: m.label,
				sublabel: m.desc,
				category: 'Modes',
				icon: m.mode === activeMode ? '✓' : '○',
				action: () => onSwitchMode(m.mode)
			});
		}

		// Sessions
		items.push({
			id: 'session-new',
			label: 'New Session',
			sublabel: 'Start a fresh conversation',
			category: 'Sessions',
			icon: '+',
			action: () => onNewSession()
		});
		for (const s of sessions) {
			items.push({
				id: `session-${s.id}`,
				label: s.title || s.id,
				sublabel: s.id === activeSessionId ? 'Active' : s.id,
				category: 'Sessions',
				icon: s.id === activeSessionId ? '●' : '○',
				action: () => onSelectSession(s.id)
			});
		}

		// Models
		for (const m of models) {
			items.push({
				id: `model-${m.id}`,
				label: m.id,
				sublabel: m.provider,
				category: 'Models',
				icon: m.id === activeModel ? '✓' : '○',
				action: () => onSelectModel(m.id)
			});
		}

		// MCP Servers
		for (const s of mcpServers) {
			const connected = s.status.state === 'connected';
			items.push({
				id: `mcp-${s.name}`,
				label: s.name,
				sublabel: connected ? 'Connected' : 'Disconnected',
				category: 'MCP Servers',
				icon: connected ? '●' : '○',
				action: () => onToggleMcpServer(s)
			});
		}

		// Actions
		items.push({
			id: 'action-settings',
			label: 'Open Settings',
			sublabel: 'Configure HyperCode',
			category: 'Actions',
			icon: '⚙',
			action: () => onOpenSettings()
		});
		items.push({
			id: 'action-gateway',
			label: 'Open Gateway Onboarding',
			sublabel: 'Connect to HyperInfer Gateway',
			category: 'Actions',
			icon: '🌐',
			action: () => onOpenGateway()
		});

		// Slash Commands
		for (const cmd of slashCommands) {
			items.push({
				id: `slash-${cmd.name}`,
				label: `/${cmd.name}`,
				sublabel: cmd.description,
				category: 'Slash Commands',
				icon: '/',
				action: () => onRunSlashCommand(cmd)
			});
		}

		return items;
	}

	let allItems = $derived(buildItems());
	let filteredItems = $derived(
		query
			? allItems
					.map((item) => ({
						item,
						score: Math.max(
							fuzzyMatch(item.label, query),
							fuzzyMatch(item.sublabel || '', query)
						)
					}))
					.filter((x) => x.score >= 0)
					.sort((a, b) => b.score - a.score)
					.map((x) => x.item)
			: allItems
	);

	function handleKeydown(e: KeyboardEvent) {
		if (e.key === 'ArrowDown') {
			e.preventDefault();
			if (filteredItems.length === 0) return;
			selectedIndex = (selectedIndex + 1) % filteredItems.length;
		} else if (e.key === 'ArrowUp') {
			e.preventDefault();
			if (filteredItems.length === 0) return;
			selectedIndex =
				(selectedIndex - 1 + filteredItems.length) % filteredItems.length;
		} else if (e.key === 'Enter') {
			e.preventDefault();
			if (filteredItems[selectedIndex]) {
				filteredItems[selectedIndex].action();
				close();
			}
		} else if (e.key === 'Escape') {
			e.preventDefault();
			close();
		}
	}

	function close() {
		open = false;
		query = '';
		selectedIndex = 0;
	}

	function handleBackdropClick() {
		close();
	}
</script>

{#if open}
	<div
		class="fixed inset-0 z-50 flex items-start justify-center pt-20 bg-black/50"
		role="dialog"
		aria-modal="true"
		aria-label="Command Palette"
		data-testid="command-palette"
		onclick={handleBackdropClick}
		onkeydown={handleKeydown}
	>
		<div
			class="w-full max-w-xl bg-white dark:bg-gray-800 rounded-lg shadow-xl border border-gray-200 dark:border-gray-700"
			onclick={(e) => e.stopPropagation()}
		>
			<div class="p-4 border-b border-gray-200 dark:border-gray-700">
				<input
					bind:value={query}
					type="text"
					placeholder="Search sessions, models, MCP servers, commands, modes..."
					class="w-full px-4 py-2 text-lg bg-transparent border-none outline-none text-gray-900 dark:text-gray-100 placeholder-gray-400"
					data-testid="command-palette-input"
					bind:this={inputEl}
				/>
			</div>
			<div class="max-h-96 overflow-y-auto">
				{#if filteredItems.length === 0}
					<div class="p-4 text-center text-gray-500">No results found</div>
				{:else}
					{#each filteredItems as item, i}
						<button
							class="w-full px-4 py-3 text-left flex items-center gap-3 hover:bg-gray-100 dark:hover:bg-gray-700 transition-colors"
							class:bg-blue-50={i === selectedIndex}
							class:dark:bg-blue-900={i === selectedIndex}
							role="option"
							aria-selected={i === selectedIndex}
							data-testid="command-palette-item"
							onclick={() => {
								item.action();
								close();
							}}
						>
							<span class="w-6 text-center text-gray-500">{item.icon}</span>
							<div class="flex-1 min-w-0">
								<div class="font-medium text-gray-900 dark:text-gray-100 truncate">
									{item.label}
								</div>
								{#if item.sublabel}
									<div class="text-sm text-gray-500 truncate">{item.sublabel}</div>
								{/if}
							</div>
							<span class="text-xs text-gray-400 uppercase">{item.category}</span>
						</button>
					{/each}
				{/if}
			</div>
		</div>
	</div>
{/if}