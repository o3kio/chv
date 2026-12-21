<script lang="ts">
	import Tooltip from './Tooltip.svelte';

	interface Props {
		onAction?: () => void;
		onAdjacent?: () => void;
	}

	let { onAction = () => {}, onAdjacent = () => {} }: Props = $props();
</script>

<Tooltip content="Save current changes" pinOnClick={false}>
	{#snippet children(tooltipId)}
		<button type="button" aria-describedby={tooltipId} onclick={onAction}>Save</button>
	{/snippet}
</Tooltip>
<button type="button" onclick={onAdjacent}>Cancel</button>
