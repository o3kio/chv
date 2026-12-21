<script lang="ts">
	import type { Finding, ValidationSeverity } from '#lib/bff/architectures.ts';
	import FindingDetail from './FindingDetail.svelte';
	import type { SchemaEvidence } from '#lib/architectures/finding-diagnosis.ts';

	interface Props {
		finding: Finding;
		/** Emitted when the user clicks the resource_ref pill so a future
		 *  Phase 2 canvas can highlight the offending node. Phase 1 owners
		 *  can ignore this — it is wired through but not yet consumed. */
		onSelectResource?: (resourceRef: string) => void;
		/** Emits the affected field path + resource ref for exact context selection. */
		onSelectField?: (path: string, resourceRef: string | null) => void;
		/** Rich selection callback used by the detail page to link code, path and resource. */
		onSelectFinding?: (finding: Finding) => void;
		/** Schema/version evidence shown next to the exact diagnostic. */
		schemaEvidence?: SchemaEvidence;
	}

	let { finding, onSelectResource, onSelectField, onSelectFinding, schemaEvidence }: Props = $props();

	const severityLabel: Record<ValidationSeverity, string> = {
		error: 'Error',
		warning: 'Warning',
		info: 'Info'
	};

	function handleSelect() {
		if (onSelectFinding) {
			onSelectFinding(finding);
		} else if (finding.resource_ref) {
			onSelectResource?.(finding.resource_ref);
		}
	}

	function handleSelectField(path: string, resourceRef: string | null) {
		if (onSelectFinding) {
			onSelectFinding(finding);
		} else {
			onSelectField?.(path, resourceRef);
		}
	}
</script>

<li class="finding finding-{finding.severity}" data-testid="finding-item">
	<div class="finding-head">
		<span
			class="severity-pill severity-{finding.severity}"
			aria-label={severityLabel[finding.severity]}
			data-testid="finding-severity"
		>
			{severityLabel[finding.severity]}
		</span>
		<code class="code" data-testid="finding-code">{finding.code}</code>
		{#if finding.blocking}
			<span class="blocking-pill" aria-label="Blocking">blocking</span>
		{/if}
	</div>

	<p class="message" data-testid="finding-message">{finding.message}</p>

	<div class="finding-foot">
		<code class="path" title={finding.path} data-testid="finding-path">{finding.path}</code>
		{#if finding.resource_ref}
			<button
				type="button"
				class="resource-pill"
				onclick={handleSelect}
				aria-label={`Select resource ${finding.resource_ref}`}
				data-testid="finding-resource-ref"
			>
				{finding.resource_ref}
			</button>
		{/if}
	</div>

	<FindingDetail {finding} {schemaEvidence} onSelectField={handleSelectField} />
</li>

<style>
	.finding {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		padding: 0.5rem 0.6rem;
		border: 1px solid var(--shell-line);
		border-left-width: 3px;
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
		font-size: var(--chv-text-sm);
	}

	.finding-error {
		border-left-color: var(--status-failed-text);
	}

	.finding-warning {
		border-left-color: var(--status-warning-text);
	}

	.finding-info {
		border-left-color: var(--shell-accent);
	}

	.finding-head {
		display: flex;
		align-items: center;
		gap: 0.4rem;
		flex-wrap: wrap;
	}

	.severity-pill {
		display: inline-block;
		padding: 0.1rem 0.45rem;
		font-size: var(--chv-text-xs);
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		border-radius: var(--radius-xs);
		border: 1px solid transparent;
	}

	.severity-error {
		background: var(--status-failed-bg); border-color: var(--status-failed-border); color: var(--status-failed-text);
	}

	.severity-warning {
		background: var(--status-warning-bg); border-color: var(--status-warning-border); color: var(--status-warning-text);
	}

	.severity-info {
		background: var(--status-degraded-bg); border-color: var(--status-degraded-border); color: var(--status-degraded-text);
	}

	.blocking-pill {
		display: inline-block;
		padding: 0.05rem 0.4rem;
		font-size: var(--chv-text-xs);
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--status-failed-text);
		border: 1px solid var(--status-failed-border);
		border-radius: var(--radius-xs);
		background: var(--status-failed-bg);
	}

	.code {
		font-family: var(--chv-font-mono, monospace);
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
	}

	.message {
		margin: 0;
		color: var(--shell-text);
		line-height: 1.4;
	}

	.finding-foot {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		flex-wrap: wrap;
	}

	.path {
		flex: 1 1 auto;
		min-width: 0;
		font-family: var(--chv-font-mono, monospace);
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}

	.resource-pill {
		flex: 0 0 auto;
		display: inline-block;
		padding: 0.1rem 0.45rem;
		font-family: var(--chv-font-mono, monospace);
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		background: var(--shell-surface-muted);
		border: 1px solid var(--shell-line-strong);
		border-radius: var(--radius-xs);
		cursor: pointer;
	}

	.resource-pill:hover {
		background: var(--content-hover);
	}

	.resource-pill:focus-visible {
		outline: 2px solid var(--color-primary);
		outline-offset: 2px;
	}

	@media (pointer: coarse) {
		.resource-pill {
			display: inline-flex;
			align-items: center;
			min-width: var(--control-height-comfortable, 2.5rem);
			min-height: var(--control-height-comfortable, 2.5rem);
		}
	}
</style>
