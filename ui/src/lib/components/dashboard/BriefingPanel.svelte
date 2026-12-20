<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { Minus, Plus, ShieldCheck, X } from 'lucide-svelte';
	import type { FleetBriefingItem } from '#lib/helpers/dashboard.ts';

	interface Props {
		items: FleetBriefingItem[];
		collapsed: boolean;
		onToggleCollapsed: () => void;
		onHide: () => void;
	}

	let { items, collapsed, onToggleCollapsed, onHide }: Props = $props();
</script>

<SectionCard title="Summary" icon={ShieldCheck} {collapsed}>
	{#snippet actions()}
		<button
			class="panel-icon-button"
			type="button"
			aria-label={collapsed ? 'Expand summary' : 'Minimize summary'}
			onclick={onToggleCollapsed}
		>
			{#if collapsed}<Plus size={12} />{:else}<Minus size={12} />{/if}
		</button>
		<button
			class="panel-icon-button"
			type="button"
			aria-label="Remove summary from dashboard"
			onclick={onHide}
		>
			<X size={12} />
		</button>
	{/snippet}
	<div class="briefing-grid">
		{#each items as item}
			<article class="briefing-card">
				<p class="briefing-label">{item.label}</p>
				<p class="briefing-value">{item.value}</p>
				<p class="briefing-note">{item.note}</p>
			</article>
		{/each}
	</div>
</SectionCard>
