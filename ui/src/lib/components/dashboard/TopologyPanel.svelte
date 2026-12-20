<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import TopologyCanvas from '#lib/components/shared/TopologyCanvas.svelte';
	import { Minus, Network, Plus, X } from 'lucide-svelte';

	interface Props {
		highlightedResourceIds: string[];
		collapsed: boolean;
		onToggleCollapsed: () => void;
		onHide: () => void;
	}

	let {
		highlightedResourceIds,
		collapsed,
		onToggleCollapsed,
		onHide
	}: Props = $props();
</script>

<div data-testid="topology-panel">
	<SectionCard title="Topology" icon={Network} {collapsed}>
		{#snippet actions()}
			<button
				class="panel-icon-button"
				type="button"
				aria-label={collapsed ? 'Expand topology' : 'Minimize topology'}
				onclick={onToggleCollapsed}
			>
				{#if collapsed}<Plus size={12} />{:else}<Minus size={12} />{/if}
			</button>
			<button
				class="panel-icon-button"
				type="button"
				aria-label="Remove topology from dashboard"
				onclick={onHide}
			>
				<X size={12} />
			</button>
		{/snippet}
		<div class="cockpit-topology">
			<TopologyCanvas {highlightedResourceIds} />
		</div>
	</SectionCard>
</div>
