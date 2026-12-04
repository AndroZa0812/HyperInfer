<script lang="ts">
	import type { SessionSummary } from './types';

	let {
		sessions,
		activeSessionId,
		onSelectSession
	}: {
		sessions: SessionSummary[];
		activeSessionId: string | null;
		onSelectSession: (id: string) => void;
	} = $props();

	let searchQuery = $state('');

	function groupLabel(date: Date): string {
		const now = new Date();
		const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
		const yesterday = new Date(today);
		yesterday.setDate(yesterday.getDate() - 1);
		const weekAgo = new Date(today);
		weekAgo.setDate(weekAgo.getDate() - 7);

		if (date >= today) return 'Today';
		if (date >= yesterday) return 'Yesterday';
		if (date >= weekAgo) return 'Last 7 days';
		return 'Older';
	}

	const filtered = $derived(
		sessions.filter((s) => {
			if (!searchQuery.trim()) return true;
			const q = searchQuery.trim().toLowerCase();
			return s.title.toLowerCase().includes(q) || s.id.toLowerCase().includes(q);
		})
	);

	const groups = $derived(
		(() => {
			const map = new Map<string, SessionSummary[]>();
			const order: string[] = [];
			for (const s of filtered) {
				const label = groupLabel(new Date(s.created_at));
				if (!map.has(label)) {
					map.set(label, []);
					order.push(label);
				}
				map.get(label)!.push(s);
			}
			return order.map((label) => ({ label, sessions: map.get(label)! }));
		})()
	);
</script>

<div class="flex flex-col h-full">
	<div class="p-2 border-b border-[var(--ghost-border)]">
		<input
			data-testid="session-search-input"
			type="text"
			placeholder="Search sessions..."
			value={searchQuery}
			oninput={(e) => { searchQuery = e.currentTarget.value; }}
			class="w-full px-3 py-2 rounded-lg bg-[var(--surface-container)] text-[var(--on-surface)] text-xs border border-[var(--ghost-border)] focus:outline-none focus:ring-1 focus:ring-[var(--primary)]"
		/>
	</div>

	<div class="flex-1 overflow-y-auto p-2 space-y-3">
		{#each groups as group}
			<div>
				<div
					data-testid="session-group-heading"
					class="text-[10px] font-semibold uppercase tracking-wider text-[var(--on-surface-variant)] px-2 py-1"
				>
					{group.label}
				</div>
				<div class="space-y-1">
					{#each group.sessions as s}
						<button
							data-testid="session-item"
							type="button"
							onclick={() => onSelectSession(s.id)}
							class="w-full text-left px-3 py-2 rounded-lg text-xs transition-colors cursor-pointer {activeSessionId === s.id
								? 'bg-[var(--primary)]/15 text-[var(--primary)] font-medium'
								: 'text-[var(--on-surface-variant)] hover:bg-[var(--surface-container)]'}"
						>
							<p class="truncate">{s.title}</p>
							<p class="text-[10px] opacity-70 mt-0.5">{s.message_count} messages</p>
						</button>
					{/each}
				</div>
			</div>
		{/each}
	</div>
</div>
