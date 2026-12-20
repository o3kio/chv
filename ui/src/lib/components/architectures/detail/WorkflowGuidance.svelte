<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import type { ArchitectureTab } from './tabs.ts';
	import type {
		WorkflowGuidance,
		WorkflowNextAction,
		WorkflowStepState
	} from '#lib/architectures/workflow.ts';

	interface Props {
		guidance: WorkflowGuidance;
		architectureId: string;
		activeTab: ArchitectureTab;
		onNext: (next: WorkflowNextAction) => void;
		onOpenTab: (tab: ArchitectureTab) => void;
	}

	let { guidance, architectureId, activeTab, onNext, onOpenTab }: Props = $props();

	const stateLabel: Record<WorkflowStepState, string> = {
		complete: 'complete',
		current: 'current',
		pending: 'pending',
		blocked: 'blocked',
		attention: 'needs attention'
	};
</script>

<section class="guidance" aria-labelledby="workflow-heading" data-testid="workflow-guidance">
	<header class="header">
		<div>
			<h2 id="workflow-heading" class="title">Architecture workflow</h2>
			<p class="summary" data-testid="workflow-summary">{guidance.summary}</p>
		</div>
		<Button
			variant="primary"
			size="sm"
			onclick={() => onNext(guidance.next)}
			data-testid="workflow-next-action"
		>
			Next: {guidance.next.label}
		</Button>
	</header>

	<ol class="steps" aria-label="Architecture lifecycle steps">
		{#each guidance.steps as step, index (step.id)}
			<li
				class="step step-{step.state}"
				data-testid="workflow-step"
				data-step={step.id}
				data-state={step.state}
			>
				<button
					type="button"
					class="step-button"
					class:active={activeTab === step.tab}
					aria-current={activeTab === step.tab ? 'true' : undefined}
					onclick={() => onOpenTab(step.tab)}
					data-testid={`workflow-step-${step.id}`}
					data-step={step.id}
					data-state={step.state}
				>
					<span class="step-index" aria-hidden="true">{index + 1}</span>
					<span class="step-copy">
						<span class="step-label">{step.label}</span>
						<span class="step-state">{stateLabel[step.state]}</span>
					</span>
					<span class="step-summary">{step.summary}</span>
				</button>
			</li>
		{/each}
	</ol>

	<footer class="alternatives" data-testid="workflow-alternatives">
		<span class="alt-label">Alternative paths:</span>
		<button
			type="button"
			class="alt-link"
			onclick={() => onOpenTab('yaml')}
			data-testid="workflow-open-yaml"
		>
			Edit YAML directly
		</button>
		<a class="alt-link" href={`/architectures/${architectureId}/runs`} data-testid="workflow-open-runs">
			Run history
		</a>
		<span class="alt-hint">
			Use the Overview canvas with the inspector, or skip the canvas entirely via YAML.
		</span>
	</footer>
</section>

<style>
	.guidance {
		display: flex;
		flex-direction: column;
		gap: 0.65rem;
		padding: 0.85rem 1rem;
		background: var(--bg-surface);
		border: 1px solid var(--chv-color-neutral-200);
		border-left: 3px solid var(--color-primary);
		border-radius: var(--radius-sm);
	}

	.header {
		display: flex;
		justify-content: space-between;
		align-items: flex-start;
		gap: 0.75rem;
		flex-wrap: wrap;
	}

	.title {
		margin: 0;
		font-size: var(--chv-text-sm);
		font-weight: 700;
		color: var(--chv-color-neutral-800);
	}

	.summary {
		margin: 0.15rem 0 0;
		font-size: 12px;
		color: var(--chv-color-neutral-600);
	}

	.steps {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
		gap: 0.4rem;
	}

	.step {
		min-width: 0;
	}

	.step-button {
		appearance: none;
		width: 100%;
		height: 100%;
		display: grid;
		grid-template-columns: auto minmax(0, 1fr);
		gap: 0.35rem 0.45rem;
		text-align: left;
		padding: 0.45rem 0.55rem;
		border: 1px solid var(--chv-color-neutral-200);
		border-radius: var(--radius-xs);
		background: var(--chv-color-neutral-50, #f8fafc);
		color: inherit;
		cursor: pointer;
	}

	.step-button:hover {
		border-color: var(--color-primary);
	}

	.step-button:focus-visible {
		outline: 2px solid var(--color-primary);
		outline-offset: 2px;
	}

	.step-button.active {
		box-shadow: inset 0 0 0 1px var(--color-primary);
	}

	.step-index {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 18px;
		height: 18px;
		border-radius: 50%;
		font-size: 11px;
		font-weight: 700;
		background: var(--chv-color-neutral-200);
		color: var(--chv-color-neutral-700);
	}

	.step-complete .step-index {
		background: #15803d;
		color: white;
	}

	.step-current .step-index {
		background: #1d4ed8;
		color: white;
	}

	.step-blocked .step-index {
		background: #b91c1c;
		color: white;
	}

	.step-attention .step-index {
		background: #b45309;
		color: white;
	}

	.step-copy {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.35rem;
		min-width: 0;
	}

	.step-label {
		font-size: 12px;
		font-weight: 700;
		color: var(--chv-color-neutral-800);
	}

	.step-state {
		font-size: 10px;
		text-transform: uppercase;
		letter-spacing: 0.03em;
		color: var(--chv-color-neutral-500);
	}

	.step-summary {
		grid-column: 2;
		font-size: 11px;
		line-height: 1.35;
		color: var(--chv-color-neutral-600);
	}

	.alternatives {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem 0.65rem;
		font-size: 12px;
		color: var(--chv-color-neutral-600);
	}

	.alt-label {
		font-weight: 600;
		color: var(--chv-color-neutral-700);
	}

	.alt-link {
		appearance: none;
		background: none;
		border: none;
		padding: 0;
		font: inherit;
		color: var(--color-primary);
		text-decoration: underline;
		cursor: pointer;
	}

	.alt-link:focus-visible {
		outline: 2px solid var(--color-primary);
		outline-offset: 2px;
	}

	.alt-hint {
		color: var(--chv-color-neutral-500);
	}
</style>
