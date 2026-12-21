<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import Canvas from '#lib/components/architectures/canvas/Canvas.svelte';
	import Inspector from '#lib/components/architectures/inspector/Inspector.svelte';
	import { architectureCanvasStore } from '#lib/stores/architecture-canvas-store.svelte.ts';
	import type { Finding } from '#lib/bff/architectures.ts';

	interface Props {
		canvasEnabled: boolean;
		archived: boolean;
		canvasDirty: boolean;
		validating: boolean;
		canvasSaving: boolean;
		findings: Finding[];
		onValidate: () => void;
		onSave: () => void;
		onCanvasChange: () => void;
	}

	let {
		canvasEnabled,
		archived,
		canvasDirty,
		validating,
		canvasSaving,
		findings,
		onValidate,
		onSave,
		onCanvasChange
	}: Props = $props();
</script>

{#if canvasEnabled && !archived}
	<div
		id="tab-panel-overview"
		class="canvas-shell"
		role="tabpanel"
		aria-labelledby="tab-overview"
		data-testid="canvas-shell"
	>
		<div class="canvas-toolbar" data-testid="canvas-toolbar">
			<div class="toolbar-status">
				<span class="mode-hint" data-testid="canvas-mode-hint">Canvas + inspector</span>
				{#if architectureCanvasStore.dirty || canvasDirty}
					<span
						class="dirty-dot"
						data-testid="canvas-dirty-indicator"
						role="img"
						aria-label="Unsaved canvas changes"
						title="Unsaved canvas changes"
					></span>
					<span class="toolbar-status-text">Unsaved changes</span>
				{:else}
					<span class="toolbar-status-text">All changes saved</span>
				{/if}
			</div>
			<div class="toolbar-actions">
				<Button
					variant="secondary"
					size="sm"
					onclick={onValidate}
					disabled={validating}
					data-testid="canvas-validate-button"
				>
					{validating ? 'Validating…' : 'Validate'}
				</Button>
				<Button
					variant="primary"
					size="sm"
					onclick={onSave}
					disabled={canvasSaving || !(architectureCanvasStore.dirty || canvasDirty)}
					data-testid="canvas-save-button"
				>
					{canvasSaving ? 'Saving…' : 'Save canvas'}
				</Button>
			</div>
		</div>
		<div class="canvas-grid">
			<Canvas {findings} onChange={onCanvasChange} />
			<Inspector />
		</div>
	</div>
{:else if !canvasEnabled}
	<div
		id="tab-panel-overview"
		class="canvas-placeholder"
		role="tabpanel"
		aria-labelledby="tab-overview"
		aria-label="Designer canvas disabled"
		data-testid="canvas-disabled-banner"
	>
		<div class="placeholder-title">Designer canvas disabled</div>
		<p class="placeholder-text">
			The Svelte Flow canvas has been disabled by an operator
			(<code>PUBLIC_ARCHITECTURE_DESIGNER_CANVAS_DISABLED=1</code>). The
			YAML and Validation tabs remain available; unset the env var or
			restart the BFF to re-enable the canvas.
		</p>
	</div>
{:else}
	<div
		id="tab-panel-overview"
		class="canvas-placeholder"
		role="tabpanel"
		aria-labelledby="tab-overview"
		aria-label="Architecture archived — canvas read-only"
		data-testid="canvas-archived-banner"
	>
		<div class="placeholder-title">Architecture archived</div>
		<p class="placeholder-text">
			This architecture has been archived and is read-only. Use the YAML
			tab to inspect the saved topology, or restore the architecture to
			resume editing.
		</p>
	</div>
{/if}

<style>
	.canvas-placeholder {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 2rem;
		background: var(--shell-surface-muted);
		border: 1px dashed var(--shell-line-strong);
		border-radius: var(--radius-xs);
		text-align: center;
	}

	.canvas-shell {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.canvas-toolbar {
		display: flex;
		justify-content: space-between;
		align-items: center;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		background: var(--shell-surface-muted);
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
	}

	.toolbar-status {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
	}

	.mode-hint {
		font-weight: 600;
		color: var(--shell-text);
	}

	.toolbar-actions {
		display: flex;
		gap: 0.5rem;
	}

	.dirty-dot {
		display: inline-block;
		width: 8px;
		height: 8px;
		border-radius: 50%;
		background: var(--color-warning, #f59e0b);
	}

	.canvas-grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(260px, 300px);
		gap: 0.5rem;
		min-height: 520px;
	}

	.placeholder-title {
		font-size: var(--chv-text-sm);
		font-weight: 600;
		color: var(--shell-text);
	}

	.placeholder-text {
		margin: 0 auto;
		max-width: 520px;
		font-size: 12px;
		color: var(--shell-text-muted);
		line-height: 1.5;
	}

	@media (max-width: 960px) {
		.canvas-grid { grid-template-columns: minmax(0, 1fr); }
	}
</style>
