<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { AlertCircle, Minus, Plus, X } from 'lucide-svelte';
	import AttentionList from './AttentionList.svelte';
	import type { AttentionItem } from '#lib/helpers/dashboard.ts';

	interface Props {
		items: AttentionItem[];
		collapsed: boolean;
		badgeLabel: string;
		badgeTone: 'healthy' | 'warning' | 'degraded' | 'failed' | 'neutral';
		onToggleCollapsed: () => void;
		onHide: () => void;
	}

	let {
		items,
		collapsed,
		badgeLabel,
		badgeTone,
		onToggleCollapsed,
		onHide
	}: Props = $props();
</script>

<SectionCard title="Needs attention" icon={AlertCircle} {badgeLabel} {badgeTone} {collapsed}>
	{#snippet actions()}
		<button
			class="panel-icon-button"
			type="button"
			aria-label={collapsed
				? 'Expand alerts needing attention'
				: 'Minimize alerts needing attention'}
			onclick={onToggleCollapsed}
		>
			{#if collapsed}<Plus size={12} />{:else}<Minus size={12} />{/if}
		</button>
		<button
			class="panel-icon-button"
			type="button"
			aria-label="Remove alerts needing attention from dashboard"
			onclick={onHide}
		>
			<X size={12} />
		</button>
	{/snippet}
	<AttentionList {items} />
</SectionCard>
