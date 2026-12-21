<script lang="ts">
	import type { Finding } from '#lib/bff/architectures.ts';
	import {
		diagnoseFinding,
		formatSchemaEvidence,
		type SchemaEvidence
	} from '#lib/architectures/finding-diagnosis.ts';

	interface Props {
		finding: Finding;
		schemaEvidence?: SchemaEvidence;
		onSelectField?: (path: string, resourceRef: string | null) => void;
	}

	let { finding, schemaEvidence, onSelectField }: Props = $props();

	const diagnosis = $derived(diagnoseFinding(finding, schemaEvidence));

	function handleFieldSelect() {
		onSelectField?.(finding.path, finding.resource_ref);
	}
</script>

<div class="detail">
	<p class="line" data-testid="finding-cause">
		<span class="label">Why: </span>{diagnosis.cause}
	</p>
	{#if finding.suggestion}
		<p class="line" data-testid="finding-safe-step">
			<span class="label">Safe next step: </span><span data-testid="finding-suggestion">Try: {finding.suggestion}</span>
		</p>
	{:else}
		<p class="line" data-testid="finding-safe-step">
			<span class="label">Safe next step: </span>{diagnosis.safeStep}
		</p>
	{/if}
	<details class="technical-details">
		<summary>Technical details</summary>
		<div class="evidence">
			<code data-testid="finding-diagnostic">{diagnosis.diagnostic}</code>
			<span class="schema" data-testid="finding-schema-evidence">
				{formatSchemaEvidence(diagnosis.schemaEvidence)}
			</span>
			{#if finding.path}
				<button
					type="button"
					class="field-link"
					onclick={handleFieldSelect}
					aria-label={`Locate field ${finding.path}`}
					data-testid="finding-field-link"
				>
					Locate field
				</button>
			{/if}
		</div>
	</details>
</div>

<style>
	.detail {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		padding-top: 0.25rem;
		border-top: 1px dashed var(--shell-line);
	}

	.line {
		margin: 0;
		font-size: 12px;
		color: var(--shell-text-secondary);
		line-height: 1.4;
	}

	.label {
		font-weight: 600;
		color: var(--shell-text);
	}

	.technical-details { color: var(--shell-text-secondary); font-size: var(--chv-text-xs); }
	.technical-details summary { width: fit-content; color: var(--shell-accent); cursor: pointer; }
	.technical-details summary:focus-visible { outline: 2px solid var(--content-focus); outline-offset: 2px; }
	.evidence {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem;
		font-size: 11px;
		color: var(--shell-text-muted);
	}

	.evidence code {
		font-family: var(--chv-font-mono, monospace);
		overflow-wrap: anywhere;
	}

	.schema {
		padding: 0.05rem 0.35rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface-muted);
	}

	.field-link {
		appearance: none;
		border: 1px solid var(--shell-line-strong);
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
		color: var(--shell-accent);
		font-size: var(--chv-text-xs);
		min-height: 1.75rem;
		padding: 0.15rem 0.4rem;
		cursor: pointer;
	}

	.field-link:hover {
		background: var(--content-hover);
	}

	.field-link:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	@media (pointer: coarse) {
		.technical-details summary {
			display: flex;
			align-items: center;
			min-height: var(--control-height-comfortable, 2.5rem);
		}
		.field-link {
			min-width: var(--control-height-comfortable, 2.5rem);
			min-height: var(--control-height-comfortable, 2.5rem);
		}
	}
</style>
