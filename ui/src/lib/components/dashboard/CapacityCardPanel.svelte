<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { Gauge, Minus, Plus, X } from 'lucide-svelte';
	import CapacityPanel from './CapacityPanel.svelte';
	import type { CapacityOverview } from '#lib/helpers/dashboard.ts';

	interface Props {
		capacity: CapacityOverview;
		collapsed: boolean;
		onToggleCollapsed: () => void;
		onHide: () => void;
	}

	let { capacity, collapsed, onToggleCollapsed, onHide }: Props = $props();

	const badgeTone = $derived.by(() => {
		if (capacity.cards.some((card) => card.level === 'critical')) return 'failed' as const;
		if (capacity.cards.some((card) => card.level === 'warning')) return 'warning' as const;
		if (capacity.missingHosts > 0) return 'warning' as const;
		return 'neutral' as const;
	});
	const badgeLabel = $derived(
		capacity.cards.every((card) => card.missingTelemetry)
			? 'Missing telemetry'
			: capacity.hotspots.length > 0
				? `${capacity.hotspots.length} pressure`
				: 'Allocation'
	);
</script>

<SectionCard
	title="Capacity & allocation"
	icon={Gauge}
	{badgeLabel}
	{badgeTone}
	{collapsed}
>
	{#snippet actions()}
		<button
			class="panel-icon-button"
			type="button"
			aria-label={collapsed ? 'Expand capacity and allocation' : 'Minimize capacity and allocation'}
			onclick={onToggleCollapsed}
		>
			{#if collapsed}<Plus size={12} />{:else}<Minus size={12} />{/if}
		</button>
		<button
			class="panel-icon-button"
			type="button"
			aria-label="Remove capacity and allocation from dashboard"
			onclick={onHide}
		>
			<X size={12} />
		</button>
	{/snippet}
	<CapacityPanel {capacity} />
</SectionCard>
