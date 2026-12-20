<script lang="ts">
	import { AlertTriangle } from 'lucide-svelte';
	import AttentionList from './AttentionList.svelte';
	import type { AttentionItem } from '#lib/helpers/dashboard.ts';

	interface Props {
		items: AttentionItem[];
		reason: 'hidden' | 'collapsed';
	}

	let { items, reason }: Props = $props();
</script>

<div
	class="pinned-criticals"
	role="region"
	aria-label="Critical indicators"
	data-testid="pinned-criticals"
>
	<p class="pinned-heading">
		<AlertTriangle size={13} aria-hidden="true" />
		<span>
			Critical indicators remain visible while the attention panel is {reason === 'hidden'
				? 'hidden'
				: 'minimized'}.
		</span>
	</p>
	<AttentionList {items} showEmpty={false} />
</div>

<style>
	.pinned-criticals {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		padding: 0.6rem 0.7rem;
		border: 1px solid var(--color-warning);
		border-radius: var(--radius-sm);
		background: var(--content-surface-muted);
		min-width: 0;
	}

	.pinned-heading {
		margin: 0;
		display: flex;
		align-items: center;
		gap: 0.35rem;
		font-size: 10px;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.05em;
		color: var(--color-warning);
	}
</style>
