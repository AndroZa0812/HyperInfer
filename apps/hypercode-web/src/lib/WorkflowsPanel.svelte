<script lang="ts">
	import { webApi } from './api';
	import type { WorkflowTemplate } from './types';

	let { open, onClose, onRunPrompt }: {
		open: boolean;
		onClose: () => void;
		onRunPrompt: (prompt: string) => void;
	} = $props();

	let workflows: WorkflowTemplate[] = $state([]);
	let selected: WorkflowTemplate | null = $state(null);
	let paramValues: Record<string, string> = $state({});
	let loading = $state(false);
	let error = $state<string | null>(null);

	$effect(() => {
		if (open) loadWorkflows();
	});

	async function loadWorkflows() {
		loading = true;
		error = null;
		try {
			const res = await webApi.listWorkflows();
			workflows = res.workflows;
			if (workflows.length > 0) selectWorkflow(workflows[0]);
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			loading = false;
		}
	}

	function selectWorkflow(wf: WorkflowTemplate) {
		selected = wf;
		const values: Record<string, string> = {};
		for (const p of wf.params) values[p.name] = p.default ?? '';
		paramValues = values;
	}

	async function runWorkflow() {
		if (!selected) return;
		loading = true;
		error = null;
		try {
			const res = await webApi.renderWorkflow(selected.name, paramValues);
			onRunPrompt(res.prompt);
			onClose();
		} catch (e) {
			error = e instanceof Error ? e.message : String(e);
		} finally {
			loading = false;
		}
	}
</script>

{#if open}
	<div class="fixed inset-0 z-50 flex items-center justify-center bg-black/50" data-testid="workflows-modal">
		<div class="w-full max-w-2xl rounded-lg bg-white p-6 shadow-xl dark:bg-gray-800">
			<div class="mb-4 flex items-center justify-between">
				<h2 class="text-lg font-semibold">Workflows (.hypercode/workflows)</h2>
				<button class="rounded p-1 hover:bg-gray-200 dark:hover:bg-gray-700" onclick={onClose}>✕</button>
			</div>
			{#if loading && workflows.length === 0}
				<p class="text-sm text-gray-500">Loading workflows...</p>
			{:else if workflows.length === 0}
				<p class="text-sm text-gray-500">No workflows found.</p>
			{:else}
				<div class="mb-4 flex gap-2 overflow-x-auto">
					{#each workflows as wf}
						<button class="flex-shrink-0 rounded border px-3 py-1.5 text-sm hover:bg-gray-100 dark:hover:bg-gray-700"
							class:border-blue-500={selected?.name === wf.name}
							class:bg-blue-50={selected?.name === wf.name}
							class:dark:bg-blue-900={selected?.name === wf.name}
							data-testid="workflow-item-{wf.name}"
							onclick={() => selectWorkflow(wf)}>{wf.name}</button>
					{/each}
				</div>
				{#if selected}
					<p class="mb-4 text-sm text-gray-600 dark:text-gray-400">{selected.description}</p>
					{#if selected.params.length > 0}
						<div class="mb-4 space-y-3">
							{#each selected.params as param}
								<div>
									<label class="mb-1 block text-sm font-medium" for="wf-param-{param.name}">
										{param.name}{#if param.required}<span class="text-red-500">*</span>{/if}
									</label>
									<input id="wf-param-{param.name}" type="text" class="w-full rounded border px-3 py-2 text-sm dark:border-gray-600 dark:bg-gray-700"
										data-testid="workflow-param-{param.name}"
										bind:value={paramValues[param.name]}
										placeholder={param.description || param.name} />
								</div>
							{/each}
						</div>
					{/if}
					{#if error}
						<p class="mb-4 text-sm text-red-500">{error}</p>
					{/if}
					<button class="rounded bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700 disabled:opacity-50"
						data-testid="workflow-run-btn" disabled={loading}
						onclick={runWorkflow}>
						{loading ? 'Rendering...' : 'Render & Run'}
					</button>
				{/if}
			{/if}
		</div>
	</div>
{/if}