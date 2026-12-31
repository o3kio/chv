<script lang="ts">
	import {
		DISK_SERIAL_GUEST_NOTE,
		GUEST_FILESYSTEM_GROWTH_NOTE
	} from '#lib/webui/vm-disks.ts';

	interface Props {
		resizeReasonId: string;
		disabledResizeReasons: Array<{ id: string; reason: string }>;
		onlineResizeReasonId?: string;
		disabledOnlineResizeReasons?: Array<{ id: string; reason: string }>;
	}

	let {
		resizeReasonId,
		disabledResizeReasons,
		onlineResizeReasonId = '',
		disabledOnlineResizeReasons = []
	}: Props = $props();
</script>

{#if disabledResizeReasons.length > 0}
	<div id={resizeReasonId} class="resize-note" data-testid="disk-resize-reason">
		{#each disabledResizeReasons as item (item.id)}
			<p>{item.reason}</p>
		{/each}
	</div>
{/if}
{#if disabledOnlineResizeReasons.length > 0}
	<div id={onlineResizeReasonId} class="resize-note" data-testid="disk-online-resize-reason">
		{#each disabledOnlineResizeReasons as item (item.id)}
			<p>{item.reason}</p>
		{/each}
	</div>
{/if}
<p class="resize-note" data-testid="disk-resize-guest-note">{GUEST_FILESYSTEM_GROWTH_NOTE}</p>
<p class="resize-note" data-testid="disk-serial-guest-note">{DISK_SERIAL_GUEST_NOTE}</p>

<style>
	.resize-note {
		margin: 0.75rem 0 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
</style>
