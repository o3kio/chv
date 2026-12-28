<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import { Disc, HardDrive } from 'lucide-svelte';
	import type { AttachedVolume, MediaAttachment, MediaBootGate } from '#lib/bff/types.ts';
	import {
		BOOT_ORDER_NEXT_BOOT_LABEL,
		BOOT_ORDER_NEXT_BOOT_NOTE,
		ISO_MEDIA_NEXT_BOOT_NOTE,
		ISO_MEDIA_SECTION_TITLE,
		bootOrderCandidates,
		resolveMediaBootGate
	} from '#lib/webui/vm-media.ts';
	import VmBootOrderDialog from './VmBootOrderDialog.svelte';
	import VmIsoMediaAttachDialog from './VmIsoMediaAttachDialog.svelte';
	import VmIsoMediaDetachDialog from './VmIsoMediaDetachDialog.svelte';

	interface Props {
		vmId: string;
		vmName?: string;
		volumes?: AttachedVolume[];
		mediaAttachments?: MediaAttachment[];
		bootOrder?: string[];
		mediaBootGate?: MediaBootGate | null;
		desiredGeneration?: number;
		nics?: { nic_id?: string }[];
	}

	let {
		vmId,
		vmName = '',
		volumes = [],
		mediaAttachments = [],
		bootOrder = [],
		mediaBootGate = null,
		desiredGeneration,
		nics = []
	}: Props = $props();

	const ids = $props.id();
	const mediaReasonId = `${ids}-media-reason`;
	const orderReasonId = `${ids}-order-reason`;
	let attachOpen = $state(false);
	let detachOpen = $state(false);
	let detachAttachment = $state<MediaAttachment | null>(null);
	let bootOrderOpen = $state(false);

	const gate = $derived(resolveMediaBootGate(mediaBootGate));
	const currentOrder = $derived(bootOrder.map((id) => id.trim()).filter(Boolean));
	const candidates = $derived(bootOrderCandidates(volumes, mediaAttachments));
	const expectedGeneration = $derived(
		typeof desiredGeneration === 'number' && desiredGeneration > 0 ? desiredGeneration : undefined
	);
	const existingAttachmentIds = $derived([
		...volumes.map((volume) => volume.volume_id),
		...mediaAttachments.map((attachment) => attachment.attachment_id),
		...nics.map((nic) => nic.nic_id ?? '')
	]);

	const columns = [
		{ key: 'attachment_id', label: 'Attachment id' },
		{ key: 'source_path', label: 'Source path' },
		{ key: 'read_only', label: 'Read-only', align: 'center' as const },
		{ key: 'actions', label: 'Actions', align: 'right' as const }
	];

	const rows = $derived(
		mediaAttachments.map((attachment) => {
			const inBootOrder = currentOrder.includes(attachment.attachment_id);
			const detachReason = !gate.isoMediaEnabled
				? gate.isoMediaDisabledReason
				: inBootOrder
					? 'Remove this attachment from boot order before detaching.'
					: null;
			return {
				attachment_id: attachment.attachment_id,
				source_path: attachment.source_path || 'Not available',
				read_only: attachment.read_only === false ? 'No' : 'Yes',
				detachReason
			};
		})
	);

	function openAttach() {
		if (gate.isoMediaEnabled) attachOpen = true;
	}

	function openBootOrder() {
		if (gate.bootOrderEnabled) bootOrderOpen = true;
	}

	function openDetach(attachment: MediaAttachment, reason: string | null) {
		if (reason) return;
		detachAttachment = attachment;
		detachOpen = true;
	}
</script>

<SectionCard title={ISO_MEDIA_SECTION_TITLE} icon={Disc} badgeLabel={String(mediaAttachments.length)}>
	{#snippet actions()}
		<button
			type="button"
			class="section-action"
			aria-disabled={gate.isoMediaEnabled ? undefined : 'true'}
			aria-describedby={gate.isoMediaEnabled ? undefined : mediaReasonId}
			title={gate.isoMediaEnabled ? 'Attach approved ISO media for the next boot' : gate.isoMediaDisabledReason}
			onclick={openAttach}
			data-testid="iso-media-attach"
		>
			Attach ISO media
		</button>
	{/snippet}

	{#if mediaAttachments.length === 0}
		<p class="empty-hint">No ISO media (read-only disk) is attached to this instance.</p>
	{:else}
		<InventoryTable {columns} {rows}>
			{#snippet cell({ column, row }: { column: any; row: Record<string, any> })}
				{#if column.key === 'source_path'}
					<code class="source-path">{row.source_path}</code>
				{:else if column.key === 'actions'}
					<button
						type="button"
						class="inline-action inline-action-danger"
						aria-disabled={row.detachReason ? 'true' : undefined}
						aria-describedby={row.detachReason && !gate.isoMediaEnabled ? mediaReasonId : undefined}
						title={row.detachReason ?? 'Detach ISO media from next-boot configuration'}
						onclick={() =>
							openDetach(
								mediaAttachments.find(
									(attachment) => attachment.attachment_id === row.attachment_id
								)!,
								row.detachReason
							)}
						data-testid={`iso-media-detach-${row.attachment_id}`}
					>
						Detach
					</button>
				{:else}
					<span class="cell-text">{row[column.key]}</span>
				{/if}
			{/snippet}
		</InventoryTable>
	{/if}
	<p class="note" data-testid="iso-media-next-boot-note">{ISO_MEDIA_NEXT_BOOT_NOTE}</p>
	{#if !gate.isoMediaEnabled && gate.isoMediaDisabledReason}
		<p id={mediaReasonId} class="disabled-reason" data-testid="iso-media-disabled-reason">
			{gate.isoMediaDisabledReason}
		</p>
	{/if}
</SectionCard>

<SectionCard title="Boot order" icon={HardDrive}>
	{#snippet actions()}
		<button
			type="button"
			class="section-action"
			aria-disabled={gate.bootOrderEnabled ? undefined : 'true'}
			aria-describedby={gate.bootOrderEnabled ? undefined : orderReasonId}
			title={gate.bootOrderEnabled ? 'Edit next-boot boot order' : gate.bootOrderDisabledReason}
			onclick={openBootOrder}
			data-testid="boot-order-edit"
		>
			Edit boot order
		</button>
	{/snippet}

	<p class="feature-label" data-testid="boot-order-feature-label">{BOOT_ORDER_NEXT_BOOT_LABEL}</p>
	{#if currentOrder.length === 0}
		<p class="empty-hint" data-testid="boot-order-default">Runtime default (no explicit boot order).</p>
	{:else}
		<ol class="boot-order-list" data-testid="boot-order-list">
			{#each currentOrder as id, index (id)}
				<li>
					<code>{id}</code>
					{#if index < currentOrder.length - 1}<span class="order-arrow" aria-hidden="true">→</span>{/if}
				</li>
			{/each}
		</ol>
	{/if}
	<p class="note" data-testid="boot-order-next-boot-note">{BOOT_ORDER_NEXT_BOOT_NOTE}</p>
	{#if !gate.bootOrderEnabled && gate.bootOrderDisabledReason}
		<p id={orderReasonId} class="disabled-reason" data-testid="boot-order-disabled-reason">
			{gate.bootOrderDisabledReason}
		</p>
	{/if}
</SectionCard>

<VmIsoMediaAttachDialog
	bind:open={attachOpen}
	{vmId}
	{vmName}
	{expectedGeneration}
	{existingAttachmentIds}
/>
<VmIsoMediaDetachDialog
	bind:open={detachOpen}
	{vmId}
	{vmName}
	attachment={detachAttachment}
	{expectedGeneration}
/>
<VmBootOrderDialog
	bind:open={bootOrderOpen}
	{vmId}
	{vmName}
	{candidates}
	currentOrder={currentOrder}
	{expectedGeneration}
/>

<style>
	.empty-hint {
		margin: 0;
		padding: 0.75rem 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
	}
	.section-action,
	.inline-action {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		height: 1.75rem;
		padding: 0 0.5rem;
		font-size: var(--chv-text-xs);
		font-weight: 500;
		color: var(--action-secondary-text);
		background: var(--action-secondary-bg);
		border: 1px solid var(--action-secondary-border);
		border-radius: var(--radius-xs);
		cursor: pointer;
	}
	.section-action:hover,
	.inline-action:hover {
		background: var(--action-secondary-bg-hover);
		border-color: var(--action-secondary-border-hover);
	}
	.section-action[aria-disabled='true'],
	.inline-action[aria-disabled='true'] {
		color: var(--content-disabled-text);
		background: var(--content-disabled-bg);
		border-color: var(--content-border);
		cursor: not-allowed;
	}
	.inline-action-danger {
		color: var(--color-danger);
	}
	.cell-text {
		color: var(--shell-text-secondary);
	}
	.source-path {
		word-break: break-all;
	}
	.note,
	.disabled-reason {
		margin: 0.6rem 0 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.feature-label {
		margin: 0 0 0.4rem;
		font-size: var(--chv-text-xs);
		font-weight: 600;
		color: var(--shell-text-secondary);
	}
	.boot-order-list {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.4rem;
		margin: 0;
		padding: 0;
		list-style: none;
		font-size: var(--chv-text-sm);
	}
	.order-arrow {
		color: var(--shell-text-muted);
	}
</style>
