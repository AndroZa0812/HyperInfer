<script>
  let { plan = null, onExecute = null, showExecute = false } = $props();

  let expanded = $state(false);

  let completedCount = $derived(
    plan ? plan.steps.filter((s) => s.status === 'completed').length : 0
  );
  let totalCount = $derived(plan ? plan.steps.length : 0);
  let progressPct = $derived(
    totalCount > 0 ? Math.round((completedCount / totalCount) * 100) : 0
  );
  let activeStep = $derived(
    plan
      ? plan.steps.find((s) => s.status === 'in_progress') ??
        plan.steps.find((s) => s.status === 'pending') ??
        null
      : null
  );

  function iconFor(status) {
    switch (status) {
      case 'completed':
        return '✓';
      case 'in_progress':
        return '▶';
      case 'failed':
        return '✗';
      case 'skipped':
        return '–';
      default:
        return '○';
    }
  }
</script>

{#if plan && plan.steps.length > 0}
  <div class="plan-bar">
    <div class="plan-header">
      <button type="button" class="plan-toggle" onclick={() => (expanded = !expanded)}>
        <span class="plan-title">Plan ({completedCount}/{totalCount})</span>
        <span class="progress-track">
          <span class="progress-fill" style="width: {progressPct}%"></span>
        </span>
        {#if activeStep}
          <span class="active-step truncate">{activeStep.content}</span>
        {/if}
        <span class="chevron">{expanded ? '▾' : '▸'}</span>
      </button>
      {#if showExecute && onExecute}
        <button type="button" class="execute-btn" onclick={() => onExecute(plan?.plan_revision)}>Execute Plan</button>
      {/if}
    </div>

    {#if expanded}
      <div class="plan-details">
        {#if plan.explanation}
          <p class="explanation">{plan.explanation}</p>
        {/if}
        <ul class="steps">
          {#each plan.steps as step}
            <li class="step step-{step.status}">
              <span class="step-icon">{iconFor(step.status)}</span>
              <span class="step-content">{step.content}</span>
              {#if step.priority === 'high'}
                <span class="priority-badge">high</span>
              {/if}
            </li>
          {/each}
        </ul>
      </div>
    {/if}
  </div>
{/if}

<style>
  .plan-bar {
    position: sticky;
    top: 0;
    z-index: 10;
    background: var(--bg-surface, #16181d);
    border: 1px solid var(--border-subtle, #2a2f3a);
    border-radius: 8px;
    color: var(--text-primary, #e2e8f0);
    overflow: hidden;
  }
  .plan-header {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    padding: 0.5rem 0.75rem;
  }
  .plan-toggle {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 0.75rem;
    min-width: 0;
    background: none;
    border: none;
    color: inherit;
    cursor: pointer;
    font: inherit;
    text-align: left;
    padding: 0;
  }
  .plan-title {
    flex-shrink: 0;
    font-weight: 600;
    font-size: 0.875rem;
  }
  .progress-track {
    flex-shrink: 0;
    width: 80px;
    height: 4px;
    border-radius: 999px;
    background: var(--border-subtle, #2a2f3a);
    overflow: hidden;
  }
  .progress-fill {
    display: block;
    height: 100%;
    background: var(--accent, #6366f1);
    transition: width 0.2s ease;
  }
  .active-step {
    flex: 1;
    min-width: 0;
    color: var(--text-muted, #94a3b8);
    font-size: 0.875rem;
  }
  .truncate {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .chevron {
    flex-shrink: 0;
    color: var(--text-muted, #94a3b8);
  }
  .execute-btn {
    flex-shrink: 0;
    background: var(--accent, #6366f1);
    color: #fff;
    border: none;
    border-radius: 6px;
    padding: 0.375rem 0.75rem;
    font: inherit;
    font-size: 0.875rem;
    cursor: pointer;
  }
  .plan-details {
    border-top: 1px solid var(--border-subtle, #2a2f3a);
    padding: 0.75rem;
  }
  .explanation {
    margin: 0 0 0.5rem;
    color: var(--text-muted, #94a3b8);
    font-size: 0.875rem;
  }
  .steps {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 0.375rem;
  }
  .step {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    font-size: 0.875rem;
  }
  .step-icon {
    flex-shrink: 0;
    width: 1rem;
    text-align: center;
  }
  .step-content {
    flex: 1;
    min-width: 0;
  }
  .step-completed .step-content {
    color: var(--text-muted, #94a3b8);
  }
  .step-failed .step-content {
    color: #f87171;
  }
  .priority-badge {
    flex-shrink: 0;
    font-size: 0.6875rem;
    font-weight: 600;
    text-transform: uppercase;
    color: var(--accent, #6366f1);
    border: 1px solid var(--accent, #6366f1);
    border-radius: 999px;
    padding: 0.125rem 0.375rem;
  }
</style>
