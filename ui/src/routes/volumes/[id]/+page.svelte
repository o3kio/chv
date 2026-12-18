<script lang="ts">
	import type { PageData } from './$types';
	import { getStoredToken } from '#lib/api/client.ts';
	import { deleteVolume, mutateVolume } from '#lib/bff/volumes.ts';
	import { buildDeleteVolumePayload } from '#lib/webui/volume-delete.ts';
	import { buildVolumeDetailView, normalizeTone } from '#lib/webui/volume-detail-view.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import ResourceDetailHeader from '#lib/components/shell/ResourceDetailHeader.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import VolumeActions from '#lib/components/volumes/VolumeActions.svelte';
	import VolumeAttachModal from '#lib/components/volumes/VolumeAttachModal.svelte';
	import VolumeResizeModal from '#lib/components/volumes/VolumeResizeModal.svelte';
	import { Database, Box, Activity, Info, AlertTriangle } from 'lucide-svelte';
	import { goto } from '$app/navigation';

	let { data }: { data: PageData } = $props();

	const detail = $derived(data.detail);
	let pendingAction = $state<string | null>(null);

	// Attach / resize modal visibility. The modals own their form state and
	// load their own VM options; the page keeps only the open flag.
	let attachModalOpen = $state(false);
	let resizeModalOpen = $state(false);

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

	const view = $derived(
		buildVolumeDetailView(detail.summary, detail.configuration, detail.recent_tasks)
	);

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
			title={detail.summary.name}
			eyebrow={detail.summary.node_id}
			statusLabel={detail.summary.status}
			tone={normalizeTone(detail.summary.status)}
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
					onDelete={executeDelete}
				/>
			{/snippet}
		</ResourceDetailHeader>

		<main class="detail-grid">
			<section class="detail-main-span">
				<div class="summary-top">
					<SectionCard title="Volume summary" icon={Database}>
						<PropertyGrid properties={[...view.postureProps, ...view.attachmentProps]} columns={4} />
					</SectionCard>
				</div>

				<div class="detail-sections">
					<SectionCard title="Attachment" icon={Box}>
						{#if !detail.summary.attached_vm_id}
							<p class="empty-hint">This volume is not attached to an instance.</p>
						{:else}
							<div class="attachment-info">
								<p>
									Attached to <strong>{detail.summary.attached_vm_name}</strong> as
									<code>{detail.summary.device_name}</code>.
								</p>
								<a href={`/vms/${detail.summary.attached_vm_id}`} class="btn-secondary btn-sm">
									View instance
								</a>
							</div>
						{/if}
					</SectionCard>

					<SectionCard title="Recent Activity" icon={Activity}>
						<TaskTimeline tasks={view.timelineTasks} />
					</SectionCard>

					<SectionCard title="Configuration" icon={Info}>
						<PropertyGrid properties={view.configProps} columns={2} />
					</SectionCard>
				</div>
			</section>

			<aside class="detail-side-span">
				<SectionCard title="Storage backend">
					<PropertyGrid
						columns={1}
						properties={[
							{ label: 'Volume kind', value: detail.summary.volume_kind || '—' },
							{ label: 'Storage class', value: detail.summary.storage_class || '—' }
						]}
					/>
					<p class="empty-hint">Storage class selects the backend class for this volume. Volumes are not listed in a separate pool catalog.</p>
				</SectionCard>

				<SectionCard title="Health" icon={AlertTriangle}>
					<p class="empty-hint">
						Control plane reports health as
						<strong>{detail.summary.health || 'unknown'}</strong>.
					</p>
				</SectionCard>
			</aside>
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

<style>
	.resource-detail {
		display: flex;
		flex-direction: column;
	}

	.detail-grid {
		display: grid;
		grid-template-columns: 1fr 320px;
		gap: 1.5rem;
		padding: 1.5rem;
	}

	.detail-main-span {
		display: flex;
		flex-direction: column;
		gap: 1.5rem;
	}

	.detail-sections {
		display: flex;
		flex-direction: column;
		gap: 1.5rem;
	}

	.summary-top {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.attachment-info {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.empty-hint {
		color: var(--color-muted);
		font-size: 0.875rem;
	}
</style>
