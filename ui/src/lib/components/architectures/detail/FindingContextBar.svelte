<script lang="ts">
	import type { ArchitectureTab } from './tabs.ts';

	interface FindingContext {
		path: string;
		resourceRef: string | null;
		sourceTab: ArchitectureTab;
		code?: string | null;
		message?: string | null;
	}

	interface Props {
		context: FindingContext | null;
		schemaText: string;
		selectedNodeId: string | null;
		onOpenTab: (tab: ArchitectureTab) => void;
		onClear: () => void;
	}

	let { context, schemaText, selectedNodeId, onOpenTab, onClear }: Props = $props();
</script>

{#if context}
	<div class="bar" role="status" data-testid="finding-context-bar">
		<div class="copy">
			<strong>Linked finding context</strong>
			{#if context.code}
				<code data-testid="finding-context-code">{context.code}</code>
			{/if}
			<span data-testid="finding-context-path">
				Field: <code>{context.path || '(topology)'}</code>
			</span>
			{#if context.resourceRef}
				<span data-testid="finding-context-resource">
					Resource: <code>{context.resourceRef}</code>
				</span>
			{/if}
			<span data-testid="finding-context-node">
				{selectedNodeId ? `Canvas node selected: ${selectedNodeId}` : 'No canvas node selected'}
			</span>
			<span class="schema" data-testid="finding-context-schema">{schemaText}</span>
		</div>
		<div class="actions">
			<button
				type="button"
				class="action"
				onclick={() => onOpenTab('overview')}
				data-testid="finding-context-open-overview"
			>
				Open canvas &amp; inspector
			</button>
			<button
				type="button"
				class="action"
				onclick={() => onOpenTab('yaml')}
				data-testid="finding-context-open-yaml"
			>
				Edit YAML
			</button>
			<button
				type="button"
				class="action"
				onclick={() => onOpenTab(context.sourceTab)}
				data-testid="finding-context-back"
			>
				Back to findings
			</button>
			<button type="button" class="action" onclick={onClear} data-testid="finding-context-clear">
				Clear
			</button>
		</div>
	</div>
{/if}

<style>
	.bar {
		display: flex;
		justify-content: space-between;
		align-items: center;
		gap: 0.45rem;
		flex-wrap: wrap;
		padding: 0.4rem 0.55rem;
		background: var(--status-degraded-bg);
		border: 1px solid var(--status-degraded-border);
		border-radius: var(--radius-xs);
		font-size: var(--chv-text-xs);
		color: var(--shell-text);
	}

	.copy {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.25rem 0.55rem;
	}

	.copy code {
		font-family: var(--chv-font-mono, monospace);
	}

	.schema {
		padding: 0.05rem 0.35rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
		font-size: var(--chv-text-xs);
	}

	.actions {
		display: flex;
		gap: 0.4rem;
		flex-wrap: wrap;
	}

	.action {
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

	.action:hover {
		background: var(--content-hover);
	}

	.action:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	@media (pointer: coarse) {
		.action {
			min-width: var(--control-height-comfortable, 2.5rem);
			min-height: var(--control-height-comfortable, 2.5rem);
		}
	}
</style>
