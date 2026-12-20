<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import type { ArchitectureSummary } from '#lib/bff/architectures.ts';

	interface Props {
		starters: ArchitectureSummary[];
		onOpenImport: () => void;
	}

	let { starters, onOpenImport }: Props = $props();
</script>

<section class="options" aria-labelledby="start-options-heading" data-testid="start-options">
	<h2 id="start-options-heading" class="title">Ways to start</h2>
	<p class="sequence" data-testid="start-workflow-sequence">
		After you create or import: Validate → Fleet check → Plan → Review → Apply → Observe drift.
	</p>

	<div class="paths">
		<div class="path" data-testid="start-path-canvas">
			<h3>Canvas + inspector</h3>
			<p>Create a draft, then place resources on the canvas and edit exact fields in the inspector.</p>
		</div>
		<div class="path" data-testid="start-path-yaml">
			<h3>Import or edit YAML</h3>
			<p>Paste or upload a CHVArchitecture document, or edit YAML directly on the YAML tab.</p>
			<Button
				variant="secondary"
				size="sm"
				onclick={onOpenImport}
				ariaLabel="Import from YAML"
				data-testid="start-import-yaml"
			>
				Import from YAML
			</Button>
		</div>
	</div>

	<section class="starters" aria-labelledby="starter-options-heading" data-testid="starter-options-section">
		<h3 id="starter-options-heading" class="subtitle">Start from a real starter topology</h3>
		{#if starters.length > 0}
			<ul class="starter-list" data-testid="starter-options">
				{#each starters as starter (starter.id)}
					<li class="starter" data-testid="starter-option">
						<div>
							<a
								class="starter-link"
								href={`/architectures/${starter.id}`}
								data-testid="starter-option-link"
							>
								{starter.display_name ?? starter.name}
							</a>
							{#if starter.description}
								<p class="starter-desc">{starter.description}</p>
							{/if}
						</div>
						<span class="starter-meta">
							{starter.environment ?? 'development'} · inspect then Clone starter
						</span>
					</li>
				{/each}
			</ul>
		{:else}
			<p class="empty" data-testid="starters-empty-guidance">
				No starter topologies are available yet. Create a draft above and use the canvas,
				inspector, or Import YAML.
			</p>
		{/if}
	</section>
</section>

<style>
	.options {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		padding: 1rem;
		background: var(--bg-surface);
		border: 1px solid var(--chv-color-neutral-200);
		border-radius: var(--radius-sm);
		max-width: 760px;
	}
	.title {
		margin: 0;
		font-size: var(--chv-text-sm);
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--chv-color-neutral-700);
	}
	.sequence {
		margin: 0;
		font-size: 12px;
		color: var(--chv-color-neutral-600);
	}
	.paths {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(230px, 1fr));
		gap: 0.6rem;
	}
	.path {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.3rem;
		padding: 0.65rem 0.75rem;
		border: 1px solid var(--chv-color-neutral-200);
		border-radius: var(--radius-xs);
		background: var(--chv-color-neutral-50, #f8fafc);
	}
	.path h3 {
		margin: 0;
		font-size: 12px;
		font-weight: 700;
		color: var(--chv-color-neutral-800);
	}
	.path p {
		margin: 0;
		font-size: 12px;
		line-height: 1.4;
		color: var(--chv-color-neutral-600);
	}
	.starters {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
	}
	.subtitle {
		margin: 0;
		font-size: 12px;
		font-weight: 700;
		color: var(--chv-color-neutral-700);
	}
	.starter-list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
		gap: 0.5rem;
	}
	.starter {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.55rem 0.65rem;
		border: 1px solid var(--chv-color-neutral-200);
		border-radius: var(--radius-xs);
	}
	.starter-link {
		font-size: 12px;
		font-weight: 700;
		color: var(--color-primary);
	}
	.starter-link:focus-visible {
		outline: 2px solid var(--color-primary);
		outline-offset: 2px;
	}
	.starter-desc {
		margin: 0.15rem 0 0;
		font-size: 11px;
		color: var(--chv-color-neutral-600);
		line-height: 1.35;
	}
	.starter-meta {
		font-size: 11px;
		color: var(--chv-color-neutral-500);
	}
	.empty {
		margin: 0;
		padding: 0.6rem 0.75rem;
		border: 1px dashed var(--chv-color-neutral-300);
		border-radius: var(--radius-xs);
		font-size: 12px;
		color: var(--chv-color-neutral-600);
		background: var(--chv-color-neutral-50, #f8fafc);
	}
</style>
