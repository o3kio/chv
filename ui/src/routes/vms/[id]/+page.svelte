<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page as appPage } from '$app/state';
	import type { PageData } from './$types';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { resolveInstanceActions } from '#lib/shell/instance-actions.ts';
	import {
		deleteVmFromDetail,
		executeVmLifecycleAction,
		migrateVmFromDetail,
		readStoredRoleHint
	} from '#lib/webui/vm-detail-actions.ts';
	import { clearMigrateQuery } from '#lib/webui/vm-detail-migration.ts';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import DetailTabs from '#lib/components/shared/DetailTabs.svelte';
	import VmDetailErrorState from '#lib/components/vms/VmDetailErrorState.svelte';
	import VmDetailSupportRail from '#lib/components/vms/VmDetailSupportRail.svelte';
	import DeleteInstanceDialog from '#lib/components/vms/DeleteInstanceDialog.svelte';
	import PowerOffInstanceDialog from '#lib/components/vms/PowerOffInstanceDialog.svelte';
	import VmMigrateModal from '#lib/components/vms/VmMigrateModal.svelte';
	import VmDetailHeader from '#lib/components/vms/VmDetailHeader.svelte';
	import VmDetailTabContent from '#lib/components/vms/VmDetailTabContent.svelte';
	import GuestAgentEnrollDialog from '#lib/components/monitoring/GuestAgentEnrollDialog.svelte';
	import {
		actionPowerState,
		reportedPowerLabel,
		statusTone
	} from '#lib/webui/vm-detail-power.ts';
	import { VmDetailDataController } from '#lib/webui/vm-detail-data.svelte.ts';

	let { data }: { data: PageData } = $props();

	const detail = $derived(data.detail);
	const vmData = new VmDetailDataController(
		() => detail.summary.vm_id,
		() => detail.currentTab
	);
	let role = $state<string | null>(null);
	let roleResolved = $state(false);
	let pendingAction = $state<string | null>(null);
	let supportRailOpen = $state(false);
	let deleteDialogOpen = $state(false);
	let poweroffDialogOpen = $state(false);
	let migrateModalOpen = $state(appPage.url.searchParams.get('migrate') === '1');
	let migrateSubmitting = $state(false);
	let agentEnrollOpen = $state(false);

	onMount(() => {
		role = readStoredRoleHint();
		roleResolved = true;
	});

	$effect(() => {
		if (appPage.url.searchParams.get('migrate') === '1') {
			migrateModalOpen = true;
		}
	});

	const actions = $derived(
		resolveInstanceActions({
			status: actionPowerState(detail.summary),
			role,
			roleResolved,
			pendingAction
		})
	);

	async function retryDetailLoad() {
		await liveState.invalidateAndRefresh();
	}

	async function executeAction(action: string): Promise<boolean> {
		if (pendingAction) return false;
		if (action !== 'start' && action !== 'shutdown' && action !== 'restart' && action !== 'poweroff') {
			return false;
		}
		pendingAction = action;
		try {
			return await executeVmLifecycleAction(
				detail.summary.vm_id,
				detail.summary.name,
				action
			);
		} finally {
			pendingAction = null;
		}
	}

	async function handleAction(actionId: string) {
		if (pendingAction || migrateSubmitting) return;
		const vm_id = detail.summary.vm_id;
		switch (actionId) {
			case 'open':
				await goto(`/vms/${vm_id}`);
				break;
			case 'console':
				await goto(`/vms/${vm_id}?tab=console`);
				break;
			case 'start':
			case 'shutdown':
			case 'restart':
				await executeAction(actionId);
				break;
			case 'poweroff':
				poweroffDialogOpen = true;
				break;
			case 'migrate':
				migrateModalOpen = true;
				break;
			case 'delete':
				deleteDialogOpen = true;
				break;
		}
	}

	async function handleDeleteConfirm(): Promise<boolean> {
		if (pendingAction || migrateSubmitting) return false;
		pendingAction = 'delete';
		try {
			const ok = await deleteVmFromDetail(detail.summary.vm_id, detail.summary.name);
			if (ok) deleteDialogOpen = false;
			return ok;
		} finally {
			pendingAction = null;
		}
	}

	async function handlePowerOffConfirm(): Promise<boolean> {
		const ok = await executeAction('poweroff');
		if (ok) poweroffDialogOpen = false;
		return ok;
	}

	async function closeMigrateModal() {
		migrateModalOpen = false;
		await clearMigrateQuery();
	}

	async function executeMigrate(targetNodeId: string) {
		if (migrateSubmitting || pendingAction) return;
		migrateSubmitting = true;
		pendingAction = 'migrate';
		try {
			if (await migrateVmFromDetail(detail.summary.vm_id, detail.summary.name, targetNodeId)) {
				await closeMigrateModal();
			}
		} finally {
			migrateSubmitting = false;
			pendingAction = null;
		}
	}

	const configProps = $derived(detail.configuration.map((c) => ({ ...c })));
</script>

<div class="inventory-page">
	{#if detail.state === 'error'}
		<VmDetailErrorState
			vmId={detail.summary.vm_id}
			requestedVmId={data.requestedVmId}
			currentTab={detail.currentTab}
			nodeId={detail.summary.node_id}
			errorMessage={detail.errorMessage}
			onRetry={retryDetailLoad}
		/>
	{:else if detail.state === 'empty'}
		<EmptyInfrastructureState
			title="Instance not found"
			description="No instance is recognized with this ID."
			hint="Return to Instances and refresh the list."
		/>
	{:else}
		<VmDetailHeader
			title={detail.summary.name || 'Not available'}
			eyebrow={`Instance ID ${detail.summary.vm_id}`}
			statusLabel={reportedPowerLabel(detail.summary)}
			statusValue={detail.summary.observed_power_state ?? detail.summary.power_state}
			statusSource={detail.summary.power_state_source ?? 'unknown'}
			tone={statusTone(detail.summary)}
			parentLabel="Instances"
			parentHref="/vms"
			instanceActions={actions}
			onAction={handleAction}
		/>

		<div class="tabs-area">
			<DetailTabs tabs={detail.sections} currentId={detail.currentTab} />
		</div>

		<main class="inventory-main" class:inventory-main--rail-open={supportRailOpen}>
			<section class="detail-content">
				<VmDetailTabContent
					{detail}
					consoleLoading={vmData.consoleLoading}
					liveConsoleUrl={vmData.liveConsoleUrl}
					liveConsoleToken={vmData.liveConsoleToken}
					liveConsoleExpiresAt={vmData.liveConsoleExpiresAt}
					VmConsoleComponent={vmData.VmConsoleComponent}
					getConsoleUrl={() => vmData.refreshConsoleConnection()}
					bootLog={vmData.bootLog}
					bootLogLoading={vmData.bootLogLoading}
					snapshots={vmData.snapshots}
					snapshotsLoading={vmData.snapshotsLoading}
					snapshotsError={vmData.snapshotsError}
					events={vmData.events}
					eventsLoading={vmData.eventsLoading}
					eventsError={vmData.eventsError}
					onEnroll={() => (agentEnrollOpen = true)}
				/>
			</section>

			<VmDetailSupportRail
				nodeId={detail.summary.node_id}
				{configProps}
				open={supportRailOpen}
				onToggle={() => (supportRailOpen = !supportRailOpen)}
			/>
		</main>
	{/if}
</div>

<GuestAgentEnrollDialog
	open={agentEnrollOpen}
	vmId={detail?.summary?.vm_id ?? ''}
	vmName={detail?.summary?.name}
	onClose={() => (agentEnrollOpen = false)}
/>

<DeleteInstanceDialog
	bind:open={deleteDialogOpen}
	instanceName={detail.summary.name}
	instanceId={detail.summary.vm_id}
	onConfirm={handleDeleteConfirm}
	onCancel={() => (deleteDialogOpen = false)}
/>
<PowerOffInstanceDialog
	bind:open={poweroffDialogOpen}
	instanceName={detail.summary.name}
	instanceId={detail.summary.vm_id}
	onConfirm={handlePowerOffConfirm}
	onCancel={() => (poweroffDialogOpen = false)}
/>
<VmMigrateModal
	bind:open={migrateModalOpen}
	vmId={detail.summary.vm_id}
	vmName={detail.summary.name}
	currentNodeId={detail.summary.node_id}
	submitting={migrateSubmitting}
	onmigrate={executeMigrate}
	onclose={() => void closeMigrateModal()}
/>

<style>
	.inventory-page {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.tabs-area {
		margin-top: -0.25rem;
	}

	.inventory-main {
		display: grid;
		grid-template-columns: minmax(0, 1fr) 2.4rem;
		gap: 1rem;
		align-items: start;
	}

	.inventory-main--rail-open {
		grid-template-columns: minmax(0, 1.65fr) minmax(17rem, 0.9fr);
	}

	.detail-content {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	@media (max-width: 1200px) {
		.inventory-main {
			grid-template-columns: 1fr;
		}
	}

	@media (max-width: 720px) {
		.tabs-area {
			margin-top: 0;
		}
	}
</style>
