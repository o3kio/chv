<script lang="ts">
	import type { DriftFinding } from '#lib/bff/architectures.ts';

	interface Props {
		finding: DriftFinding;
	}

	let { finding }: Props = $props();

	// Compact human label per code — mirrors DriftSummaryChips so the row
	// header reads consistently with the chip strip above the list.
	const codeLabels: Record<DriftFinding['code'], string> = {
		DRIFT_MISSING_RESOURCE: 'Missing resource',
		DRIFT_UNEXPECTED_RESOURCE: 'Unexpected resource',
		DRIFT_FIELD_CHANGED: 'Field changed',
		DRIFT_CAPACITY_CHANGED: 'Capacity changed',
		DRIFT_NETWORK_CHANGED: 'Network changed',
		DRIFT_PERMISSION_CHANGED: 'Permission changed',
		DRIFT_ATTACHMENT_CHANGED: 'Attachment changed'
	};

	// `null` rendering for NetworkChanged (e.g. no bridge configured before).
	function renderNullable(value: string | null): string {
		return value === null ? '∅' : value;
	}

	const actions: Record<DriftFinding['code'], string> = {
		DRIFT_MISSING_RESOURCE:
			'Observed runtime is missing this applied resource. Investigate the runtime or re-apply through a reviewed plan; do not assume automatic recreation.',
		DRIFT_UNEXPECTED_RESOURCE:
			'Observed runtime contains a resource not in the applied desired configuration. Inspect it first; remove it via a reviewed plan with confirmation or manual cleanup, never automatically.',
		DRIFT_FIELD_CHANGED:
			'Applied desired field differs from observed runtime. Reconcile manually and review a new plan before applying.',
		DRIFT_CAPACITY_CHANGED:
			'Applied desired capacity differs from observed runtime. Reconcile manually and review a new plan before applying.',
		DRIFT_NETWORK_CHANGED:
			'Applied desired network setting differs from observed runtime. Reconcile manually and review a new plan before applying.',
		DRIFT_PERMISSION_CHANGED:
			'Applied desired permission differs from observed runtime. Reconcile manually and review a new plan before applying.',
		DRIFT_ATTACHMENT_CHANGED:
			'Applied desired attachment differs from observed runtime. Reconcile manually and review a new plan before applying.'
	};
</script>

<li
	class="row"
	data-testid="drift-finding-row"
	data-drift-code={finding.code}
	aria-label={`${codeLabels[finding.code]}: ${finding.resource_ref}`}
>
	<div class="row-header">
		<span class="row-code" aria-label="Finding code">
			{codeLabels[finding.code]}
		</span>
		<span class="row-ref" data-testid="drift-finding-ref">{finding.resource_ref}</span>
	</div>
	<div class="row-message">{finding.message}</div>
	<div class="row-meta">
		<span class="row-path" aria-label="Path">{finding.path}</span>
	</div>
	<details class="row-guidance">
		<summary>Recommended next step</summary>
		<p class="row-action" data-testid="drift-finding-action">{actions[finding.code]}</p>
	</details>

	{#if finding.code === 'DRIFT_MISSING_RESOURCE'}
		<div class="diff" aria-label="Missing resource diff">
			<span class="diff-field" data-testid="drift-finding-desired-label">Desired (applied): present</span>
			<span class="diff-arrow" aria-hidden="true">→</span>
			<span class="diff-actual-label" data-testid="drift-finding-observed-label">Observed (runtime): missing</span>
		</div>
	{:else if finding.code === 'DRIFT_UNEXPECTED_RESOURCE'}
		<div class="diff" aria-label="Unexpected resource diff">
			<span class="diff-expected-label" data-testid="drift-finding-desired-label">Desired (applied): absent</span>
			<span class="diff-arrow" aria-hidden="true">→</span>
			<span class="diff-actual" data-testid="drift-finding-observed-label">Observed (runtime): present</span>
		</div>
	{:else if finding.code === 'DRIFT_FIELD_CHANGED'}
		<div class="diff" aria-label="Field change">
			<span class="diff-field">{finding.field}</span>
			<span class="diff-expected-label" data-testid="drift-finding-desired-label">Desired (applied)</span>
			<span class="diff-expected">{finding.expected}</span>
			<span class="diff-arrow" aria-hidden="true">→</span>
			<span class="diff-actual-label" data-testid="drift-finding-observed-label">Observed (runtime)</span>
			<span class="diff-actual">{finding.actual}</span>
		</div>
	{:else if finding.code === 'DRIFT_CAPACITY_CHANGED'}
		<div class="diff" aria-label="Capacity change">
			<span class="diff-field">{finding.field}</span>
			<span class="diff-expected-label" data-testid="drift-finding-desired-label">Desired (applied)</span>
			<span class="diff-expected">{finding.expected}</span>
			<span class="diff-arrow" aria-hidden="true">→</span>
			<span class="diff-actual-label" data-testid="drift-finding-observed-label">Observed (runtime)</span>
			<span class="diff-actual">{finding.actual}</span>
		</div>
	{:else if finding.code === 'DRIFT_NETWORK_CHANGED'}
		<div class="diff" aria-label="Network change">
			<span class="diff-field">{finding.field}</span>
			<span class="diff-expected-label" data-testid="drift-finding-desired-label">Desired (applied)</span>
			<span class="diff-expected">{renderNullable(finding.expected)}</span>
			<span class="diff-arrow" aria-hidden="true">→</span>
			<span class="diff-actual-label" data-testid="drift-finding-observed-label">Observed (runtime)</span>
			<span class="diff-actual">{renderNullable(finding.actual)}</span>
		</div>
	{/if}
</li>

<style>
	.row {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.45rem 0.6rem;
		background: var(--shell-surface);
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
	}

	.row-header {
		display: flex;
		justify-content: space-between;
		align-items: baseline;
		gap: 0.5rem;
		flex-wrap: wrap;
	}

	.row-code {
		font-size: var(--chv-text-xs);
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--status-warning-text);
	}

	.row-ref {
		font-family: var(--chv-font-mono, ui-monospace, monospace);
		font-size: var(--chv-text-xs);
		color: var(--shell-text);
	}

	.row-message {
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
		line-height: 1.4;
	}

	.row-meta {
		display: flex;
		gap: 0.5rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}

	.row-path {
		font-family: var(--chv-font-mono, ui-monospace, monospace);
	}

	.row-action {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		line-height: 1.4;
	}

	.row-guidance { color: var(--shell-text-secondary); font-size: var(--chv-text-xs); }
	.row-guidance summary { width: fit-content; color: var(--shell-accent); cursor: pointer; }
	.row-guidance summary:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 2px; }
	.diff-expected-label,
	.diff-actual-label {
		font-size: 10px;
		text-transform: uppercase;
		letter-spacing: 0.03em;
		color: var(--shell-text-muted);
	}

	.diff {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.3rem;
		padding: 0.25rem 0.4rem;
		background: var(--shell-surface-muted);
		border: 1px dashed var(--shell-line);
		border-radius: var(--radius-xs);
		font-family: var(--chv-font-mono, ui-monospace, monospace);
		font-size: 11px;
		color: var(--shell-text-secondary);
	}

	.diff-field {
		font-weight: 700;
		color: var(--shell-text);
	}

	.diff-arrow {
		color: var(--shell-text-muted);
	}

	.diff-expected {
		color: var(--status-healthy-text);
	}

	.diff-actual {
		color: var(--status-failed-text);
	}

	@media (pointer: coarse) {
		.row-guidance summary {
			display: flex;
			align-items: center;
			min-height: var(--control-height-comfortable, 2.5rem);
		}
	}
</style>
