<script lang="ts">
	import type { PageData } from './$types';
	import { getStoredToken } from '#lib/api/client.ts';
	import { deleteVolume, mutateVolume } from '#lib/bff/volumes.ts';
	import { buildDeleteVolumePayload } from '#lib/webui/volume-delete.ts';
	import { buildUpdateVolumeQosPayload } from '#lib/webui/disk-qos.ts';
	import type { DiskQos } from '#lib/bff/types.ts';
	import { normalizeTone } from '#lib/webui/volume-detail-view.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import ResourceDetailHeader from '#lib/components/shell/ResourceDetailHeader.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import DetailTabs from '#lib/components/shared/DetailTabs.svelte';
	import VolumeActions from '#lib/components/volumes/VolumeActions.svelte';
	import VolumeAttachModal from '#lib/components/volumes/VolumeAttachModal.svelte';
	import VolumeResizeModal from '#lib/components/volumes/VolumeResizeModal.svelte';
	import VolumeQosModal from '#lib/components/volumes/VolumeQosModal.svelte';
	import VolumeDetailContent from '#lib/components/volumes/VolumeDetailContent.svelte';
	import VolumeDetailAside from '#lib/components/volumes/VolumeDetailAside.svelte';
	import { goto } from '$app/navigation';

	let { data }: { data: PageData } = $props();

	const detail = $derived(data.detail);
	let pendingAction = $state<string | null>(null);

	// Attach / resize modal visibility. The modals own their form state and
	// load their own VM options; the page keeps only the open flag.
	let attachModalOpen = $state(false);
	let resizeModalOpen = $state(false);
	let qosModalOpen = $state(false);

	async function executeAttach(selectedVmId: string) {
		attachModalOpen = false;
		pendingAction = 'attach';
		const token = getStoredToken() ?? undefined;
		const volume_id = detail.summary.volume_id;
		try {
			await mutateWithRefresh(
				() => mutateVolume({ volume_id, action: 'attach', force: false, vm_id: selectedVmId }, token),
				{
					patterns: ['volumes:'],
					successMessage: 'Volume attach accepted',
					errorMessage: 'Attach failed'
				}
			);
		} catch {
			// Error already toasted by mutateWithRefresh
		} finally {
			pendingAction = null;
		}
	}

	async function executeResize(newBytes: number) {
		resizeModalOpen = false;
		pendingAction = 'resize';
		const token = getStoredToken() ?? undefined;
		const volume_id = detail.summary.volume_id;
		try {
			await mutateWithRefresh(
				() => mutateVolume({ volume_id, action: 'resize', force: false, resize_bytes: newBytes }, token),
				{
					patterns: ['volumes:'],
					successMessage: 'Volume resize accepted',
					errorMessage: 'Resize failed'
				}
			);
		} catch {
			// Error already toasted by mutateWithRefresh
		} finally {
			pendingAction = null;
		}
	}

	async function executeQos(qos: DiskQos | null) {
		pendingAction = 'update_qos';
		const token = getStoredToken() ?? undefined;
		const volume_id = detail.summary.volume_id;
		try {
			await mutateWithRefresh(
				() =>
					mutateVolume(
						buildUpdateVolumeQosPayload(
							volume_id,
							qos,
							detail.summary.desired_generation
						),
						token
					),
				{
					patterns: ['volumes:'],
					detailId: volume_id,
					successMessage:
						'Volume QoS updated; an existing attached disk applies it only after detach/re-attach or VM recreation/new attachment',
					errorMessage: 'Failed to update volume QoS'
				}
			);
		} catch {
			// Error already toasted by mutateWithRefresh
		} finally {
			pendingAction = null;
		}
	}

	async function executeAction(action: string) {
		pendingAction = action;
		const token = getStoredToken() ?? undefined;
		const volume_id = detail.summary.volume_id;
		try {
			await mutateWithRefresh(
				() => mutateVolume({ volume_id, action, force: false }, token),
				{
					patterns: ['volumes:'],
					successMessage: `Volume ${action} accepted`,
					errorMessage: 'Action failed'
				}
			);
		} catch {
			// Error already toasted by mutateWithRefresh
		} finally {
			pendingAction = null;
		}
	}

	// #522 DP12: the delete confirm action. Posts the one-key contract
	// through the BFF client tier, refreshes the volumes cache with the
	// VM-delete sibling's options (the tombstone flips the list/detail
	// status to 'Deleting' through the existing read COALESCE), then
	// navigates to the volumes list — the volume's rows persist (DP1),
	// but the operator's next surface after accepting a delete is the
	// list, not the tombstoned detail page. The task lands in the
	// Recent Activity TaskTimeline; a failed dispatch renders its
	// journaled cause there (#530) with zero extra work.
	async function executeDelete() {
		pendingAction = 'delete';
		const token = getStoredToken() ?? undefined;
		const volume_id = detail.summary.volume_id;
		try {
			await mutateWithRefresh(
				() =>
					deleteVolume(
						buildDeleteVolumePayload(volume_id, detail.summary.desired_generation),
						token
					),
				{
					patterns: ['volumes:'],
					detailId: volume_id,
					delayMs: 2000,
					successMessage: `Volume ${volume_id} delete accepted`,
					// Deliberately no errorMessage override: the delete's
					// 400/409 guards carry the loud reason (detach-first,
					// the in-flight op) — omitting the generic string lets
					// mutateWithRefresh surface the BFF's message verbatim.
				}
			);
			await goto('/volumes');
		} catch {
			// Error already toasted by mutateWithRefresh
		} finally {
			pendingAction = null;
		}
	}
</script>

<div class="resource-detail">
	{#if detail.state === 'error'}
		<ErrorState title="Volume details unavailable" description="Could not load this volume from the control plane." />
	{:else if detail.state === 'empty'}
		<EmptyInfrastructureState
			hint="Check the ID and try again"
			title="Volume not found"
			description="The requested volume ID is not recognized."
		/>
	{:else}
		<ResourceDetailHeader
			title={detail.summary.name || 'Not available'}
			eyebrow={detail.summary.volume_id ? `Volume ID ${detail.summary.volume_id}` : 'Volume ID not available'}
			statusLabel={detail.summary.status || 'Not observed'}
			tone={detail.summary.status ? normalizeTone(detail.summary.status) : 'unknown'}
			parentLabel="Volumes"
			parentHref="/volumes"
			description="Persistent volume."
		>
			{#snippet actions()}
				<VolumeActions
					volumeName={detail.summary.name}
					volumeSize={detail.summary.size}
					attachedVmId={detail.summary.attached_vm_id}
					{pendingAction}
					onAttach={() => (attachModalOpen = true)}
					onDetach={() => executeAction('detach')}
					onResize={() => (resizeModalOpen = true)}
					onEditQos={() => (qosModalOpen = true)}
					onDelete={executeDelete}
				/>
			{/snippet}
		</ResourceDetailHeader>

		<div class="tabs-area">
			<DetailTabs tabs={detail.sections} currentId={detail.currentTab} />
		</div>

		<main class="detail-grid">
			<section class="detail-main-span">
				<VolumeDetailContent {detail} />
			</section>
			<VolumeDetailAside {detail} />
		</main>
	{/if}
</div>

<VolumeAttachModal
	bind:open={attachModalOpen}
	volumeId={detail.summary.volume_id}
	nodeId={detail.summary.node_id}
	attachedVmId={detail.summary.attached_vm_id}
	onAttach={executeAttach}
/>

<VolumeResizeModal
	bind:open={resizeModalOpen}
	currentBytes={detail.summary.capacity_bytes ?? 0}
	currentSizeLabel={detail.summary.size}
	onResize={executeResize}
/>

<VolumeQosModal
	bind:open={qosModalOpen}
	volumeId={detail.summary.volume_id}
	currentQos={detail.summary.qos ?? null}
	onSave={executeQos}
/>

<style>
	.resource-detail {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}

	.tabs-area {
		margin-bottom: 1rem;
	}

	.detail-grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(16rem, 320px);
		gap: 1rem;
		align-items: start;
		min-width: 0;
	}

	.detail-main-span {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	@media (max-width: 1200px) {
		.detail-grid {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
