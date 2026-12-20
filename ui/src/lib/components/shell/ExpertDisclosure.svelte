<script lang="ts">
	import { ChevronRight } from 'lucide-svelte';
	import type { Snippet } from 'svelte';

	interface Props {
		title?: string;
		description?: string;
		children: Snippet;
	}

	let { title = 'Technical details', description, children }: Props = $props();
</script>

<details class="expert-disclosure" data-testid="expert-disclosure">
	<summary class="expert-disclosure__summary">
		<span class="expert-disclosure__chevron"><ChevronRight size={14} aria-hidden="true" /></span>
		<span>{title}</span>
	</summary>
	<div class="expert-disclosure__body">
		{#if description}<p class="expert-disclosure__description">{description}</p>{/if}
		{@render children()}
	</div>
</details>

<style>
	.expert-disclosure {
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
	}

	.expert-disclosure__summary {
		display: flex;
		align-items: center;
		gap: 0.35rem;
		min-height: 2rem;
		padding: 0.45rem 0.7rem;
		cursor: pointer;
		font-size: var(--chv-text-xs);
		font-weight: 700;
		letter-spacing: 0.04em;
		text-transform: uppercase;
		color: var(--shell-text-muted);
		list-style: none;
	}

	.expert-disclosure__summary::-webkit-details-marker {
		display: none;
	}

	.expert-disclosure__summary:focus-visible {
		outline: 2px solid var(--shell-accent);
		outline-offset: 2px;
		border-radius: var(--radius-xs);
	}

	.expert-disclosure__chevron {
		display: inline-flex;
		transition: transform 120ms ease-in-out;
	}

	.expert-disclosure[open] .expert-disclosure__chevron {
		transform: rotate(90deg);
	}

	.expert-disclosure__body {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		padding: 0 0.7rem 0.75rem;
		border-top: 1px solid var(--shell-line);
		padding-top: 0.75rem;
		min-width: 0;
	}

	.expert-disclosure__description {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.5;
	}
</style>
