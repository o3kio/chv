<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import FindingItem from './FindingItem.svelte';
	import {
		formatSchemaEvidence,
		type SchemaEvidence
	} from '#lib/architectures/finding-diagnosis.ts';
	import type { YamlEditorState } from '#lib/architectures/yaml-editor-state.svelte.ts';
	import type { Finding, ValidationResult } from '#lib/bff/architectures.ts';

	interface Props {
		state: YamlEditorState;
		schemaEvidence: SchemaEvidence;
		onValidate: (yaml: string) => Promise<ValidationResult>;
		onSave: (yaml: string) => Promise<ValidationResult>;
		onSelectFinding?: (finding: Finding) => void;
		onClose: () => void;
	}

	let { state, schemaEvidence, onValidate, onSave, onSelectFinding, onClose }: Props = $props();

	function run(kind: 'validate' | 'save') {
		return state.run(kind, kind === 'save' ? onSave : onValidate);
	}

	const sortedFindings = $derived.by<Finding[]>(() => {
		if (!state.result) return [];
		const order: Record<Finding['severity'], number> = { error: 0, warning: 1, info: 2 };
		return [...state.result.findings].sort(
			(a, b) =>
				order[a.severity] - order[b.severity] ||
				a.code.localeCompare(b.code) ||
				a.path.localeCompare(b.path)
		);
	});
</script>

<section class="editor" aria-label="Expert YAML editor" data-testid="yaml-editor-section">
	<p class="scope" data-testid="yaml-schema-evidence">
		Schema/version evidence: {formatSchemaEvidence(schemaEvidence)}
	</p>
	<p class="hint">
		Edit the canonical CHVArchitecture YAML directly. Saving re-validates and keeps your
		canvas selection and inspector context intact.
	</p>
	<label class="sr-only" for="yaml-editor-textarea">Architecture YAML</label>
	<textarea
		id="yaml-editor-textarea"
		class="textarea"
		spellcheck="false"
		rows="18"
		value={state.draft}
		oninput={(event) => state.setDraft(event.currentTarget.value)}
		data-testid="yaml-editor"
	></textarea>
	<div class="actions">
		<Button
			variant="secondary"
			size="sm"
			loading={state.pending === 'validate'}
			disabled={state.pending !== null || state.draft.trim().length === 0}
			onclick={() => run('validate')}
			ariaLabel="Validate edited YAML"
			data-testid="yaml-edit-validate-button"
		>Validate</Button>
		<Button
			variant="primary"
			size="sm"
			loading={state.pending === 'save'}
			disabled={state.pending !== null || state.draft.trim().length === 0}
			onclick={() => run('save')}
			ariaLabel="Save edited YAML"
			data-testid="yaml-edit-save-button"
		>Save YAML</Button>
		<Button
			variant="ghost"
			size="sm"
			disabled={state.pending !== null}
			onclick={onClose}
			ariaLabel="Close YAML editor"
			data-testid="yaml-edit-close-button"
		>Close editor</Button>
	</div>
	{#if state.error}
		<p class="error" role="alert" data-testid="yaml-edit-error">{state.error}</p>
	{/if}
	{#if state.result}
		<div class="diagnostics" data-testid="yaml-diagnostics">
			<div class="diag-head">
				<span
					class="pill pill-{state.result.status}"
					data-testid="yaml-diagnostic-status"
					aria-label={`YAML validation status: ${state.result.status}`}
				>{state.result.status}</span>
				<span class="counts">
					{state.result.summary.errors} errors · {state.result.summary.warnings} warnings · {state.result.summary.info} info
				</span>
			</div>
			{#if sortedFindings.length === 0}
				<p class="ok" data-testid="yaml-diagnostics-empty">No findings — edited YAML is valid.</p>
			{:else}
				<ul class="list" aria-label="YAML diagnostics">
					{#each sortedFindings as finding (`${finding.code}|${finding.path}|${finding.message}`)}
						<FindingItem {finding} {schemaEvidence} {onSelectFinding} />
					{/each}
				</ul>
			{/if}
		</div>
	{/if}
</section>

<style>
	.editor { display: flex; flex-direction: column; gap: 0.5rem; }
	.scope { margin: 0; font-size: 11px; color: var(--chv-color-neutral-600); }
	.hint { margin: 0; font-size: 12px; color: var(--chv-color-neutral-600); line-height: 1.4; }
	.sr-only {
		position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px;
		overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0;
	}
	.textarea {
		width: 100%; min-height: 320px; padding: 0.75rem; resize: vertical;
		font-family: var(--chv-font-mono, ui-monospace, monospace); font-size: 12px;
		line-height: 1.5; color: var(--chv-color-neutral-900);
		background: var(--chv-color-neutral-50, #f8fafc);
		border: 1px solid var(--chv-color-neutral-300); border-radius: var(--radius-xs);
	}
	.textarea:focus-visible { outline: 2px solid var(--color-primary); outline-offset: 1px; }
	.actions { display: flex; flex-wrap: wrap; gap: 0.4rem; }
	.error { margin: 0; font-size: 12px; color: var(--chv-color-danger, #b91c1c); }
	.diagnostics {
		display: flex; flex-direction: column; gap: 0.4rem; padding: 0.65rem;
		border: 1px solid var(--chv-color-neutral-200); border-radius: var(--radius-xs);
		background: var(--chv-color-neutral-50, #f8fafc);
	}
	.diag-head { display: flex; align-items: center; gap: 0.5rem; flex-wrap: wrap; }
	.pill {
		display: inline-block; padding: 0.1rem 0.45rem; border-radius: var(--radius-xs);
		font-size: 11px; font-weight: 700; text-transform: uppercase; color: white;
	}
	.pill-valid { background: #15803d; }
	.pill-warning { background: #b45309; }
	.pill-invalid { background: #b91c1c; }
	.counts { font-size: 12px; color: var(--chv-color-neutral-600); }
	.ok { margin: 0; font-size: 12px; color: var(--chv-color-neutral-700); }
	.list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 0.35rem; }
</style>
