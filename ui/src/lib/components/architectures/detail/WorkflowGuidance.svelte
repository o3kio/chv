<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Tooltip from '#lib/components/shared/Tooltip.svelte';
	import { CircleHelp } from 'lucide-svelte';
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
				<div class="step-row">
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
					</button>
					<Tooltip content={step.summary}>
						{#snippet children(id)}
							<button type="button" class="step-help" aria-label={`Details for ${step.label}`} aria-describedby={id}><CircleHelp size={14} aria-hidden="true" /></button>
						{/snippet}
					</Tooltip>
				</div>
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
		<Tooltip content="Use the Overview canvas with the inspector, or skip the canvas entirely and edit YAML directly.">
			{#snippet children(id)}<button type="button" class="step-help" aria-label="More workflow options" aria-describedby={id}><CircleHelp size={14} aria-hidden="true" /></button>{/snippet}
		</Tooltip>
	</footer>
</section>

<style>
	.guidance {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.5rem 0.65rem;
		background: var(--shell-surface);
		border: 1px solid var(--shell-line);
		border-left: 3px solid var(--shell-accent);
		border-radius: var(--radius-xs);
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
		font-weight: 600;
		color: var(--shell-text);
	}

	.summary {
		margin: 0.15rem 0 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
	}

	.steps {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
		gap: 0.3rem;
	}

	.step { min-width: 0; }
	.step-row { display: flex; align-items: center; gap: 0.25rem; height: 100%; }

	.step-button {
		appearance: none;
		width: 100%;
		min-height: 2rem;
		flex: 1;
		display: grid;
		grid-template-columns: auto minmax(0, 1fr);
		gap: 0.35rem;
		text-align: left;
		padding: 0.3rem 0.4rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface-muted);
		color: var(--shell-text);
		cursor: pointer;
	}

	.step-button:hover {
		border-color: var(--color-primary);
	}

	.step-button:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	.step-button.active {
		box-shadow: inset 0 0 0 1px var(--shell-accent);
	}

	.step-index {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 16px;
		height: 16px;
		border-radius: 50%;
		font-size: 11px;
		font-weight: 700;
		border: 1px solid var(--shell-line);
		background: var(--shell-surface);
		color: var(--shell-text-secondary);
	}

	.step-complete .step-index {
		border-color: var(--status-healthy-border);
		background: var(--status-healthy-bg);
		color: var(--status-healthy-text);
	}

	.step-current .step-index {
		border-color: var(--content-focus);
		background: var(--color-primary-light);
		color: var(--shell-accent);
	}

	.step-blocked .step-index {
		border-color: var(--status-failed-border);
		background: var(--status-failed-bg);
		color: var(--status-failed-text);
	}

	.step-attention .step-index {
		border-color: var(--status-warning-border);
		background: var(--status-warning-bg);
		color: var(--status-warning-text);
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
		color: var(--shell-text);
	}

	.step-state {
		font-size: var(--chv-text-xs);
		text-transform: uppercase;
		letter-spacing: 0.03em;
		color: var(--shell-text-muted);
	}
	.step-help { display: inline-flex; width: 1.5rem; height: 1.5rem; align-items: center; justify-content: center; border: 1px solid transparent; border-radius: var(--radius-xs); background: transparent; color: var(--shell-text-muted); cursor: help; }
	.step-help:hover { background: var(--content-hover); color: var(--shell-text); }
	.step-help:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 1px; }

	.alternatives {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem 0.65rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
	}

	.alt-label {
		font-weight: 600;
		color: var(--shell-text);
	}

	.alt-link {
		appearance: none;
		background: none;
		border: none;
		padding: 0;
		font: inherit;
		color: var(--shell-accent);
		text-decoration: underline;
		cursor: pointer;
	}

	.alt-link:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	@media (pointer: coarse) {
		.step-button,
		.step-help,
		.alt-link {
			min-height: var(--control-height-comfortable, 2.5rem);
		}
		.step-help {
			min-width: var(--control-height-comfortable, 2.5rem);
		}
		.alt-link {
			display: inline-flex;
			align-items: center;
		}
	}
</style>
