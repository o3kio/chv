<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page as appPage } from '$app/state';
	import type { PageData } from './$types';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { resolveInstanceActions } from '#lib/shell/instance-actions.ts';
	import {
		deleteVmFromDetail, executeConsoleRestart, executeVmLifecycleActionDetailed, migrateVmFromDetail,
		readStoredRoleHint, type DetailLifecycleAction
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
	import VmDetailRefreshNotice from '#lib/components/vms/VmDetailRefreshNotice.svelte';
	import GuestAgentEnrollDialog from '#lib/components/monitoring/GuestAgentEnrollDialog.svelte';
	import { actionPowerState, isVmStarting, powerPresentation } from '#lib/webui/vm-detail-power.ts';
	import { VmDetailDataController } from '#lib/webui/vm-detail-data.svelte.ts';
	import { VmDetailRefreshController } from '#lib/webui/vm-detail-refresh.svelte.ts';

	let { data }: { data: PageData } = $props();

	const vmRefresh = new VmDetailRefreshController({
		getVmId: () => data.requestedVmId || data.detail.summary.vm_id,
		getCurrentTab: () => data.detail.currentTab,
		initialDetail: untrack(() => data.detail)
	});
	const detail = $derived(vmRefresh.detail);
	const pendingAction = $derived(vmRefresh.pendingAction);
	const vmData = new VmDetailDataController(
		() => detail.summary.vm_id,
		() => detail.currentTab,
		() => isVmStarting(detail.summary)
	);
	let role = $state<string | null>(null);
	let roleResolved = $state(false);
	let supportRailOpen = $state(false);
	let deleteDialogOpen = $state(false);
	let poweroffDialogOpen = $state(false);
	let migrateModalOpen = $state(appPage.url.searchParams.get('migrate') === '1');
	let migrateSubmitting = $state(false);
	let agentEnrollOpen = $state(false);

	onMount(() => {
		role = readStoredRoleHint();
		roleResolved = true;
		vmRefresh.start();
		return () => {
			vmRefresh.destroy();
			vmData.destroy();
		};
	});
	$effect(() => {
		if (appPage.url.searchParams.get('migrate') === '1') {
			migrateModalOpen = true;
		}
	});

	$effect(() => {
		const incoming = data.detail;
		const requestedVmId = data.requestedVmId;
		untrack(() => vmRefresh.syncIncomingDetail(incoming, requestedVmId));
	});

	$effect(() => {
		vmRefresh.reconcilePending();
	});

	const powerDisplay = $derived(powerPresentation(detail.summary));

	const actions = $derived(
		resolveInstanceActions({
			status: actionPowerState(detail.summary),
			role,
			roleResolved,
			pendingAction
		})
	);

	async function executeAction(action: DetailLifecycleAction): Promise<boolean> {
		return vmRefresh.runPendingAction(action, () =>
			executeVmLifecycleActionDetailed(detail.summary.vm_id, detail.summary.name, action)
		);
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
			case 'pause':
			case 'resume':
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
		if (migrateSubmitting) return false;
		const ok = await vmRefresh.runTransientAction('delete', () =>
			deleteVmFromDetail(detail.summary.vm_id, detail.summary.name)
		);
		if (ok) deleteDialogOpen = false;
		return ok;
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
		if (migrateSubmitting) return;
		migrateSubmitting = true;
		try {
			const ok = await vmRefresh.runTransientAction('migrate', () =>
				migrateVmFromDetail(detail.summary.vm_id, detail.summary.name, targetNodeId)
			);
			if (ok) await closeMigrateModal();
		} finally {
			migrateSubmitting = false;
		}
	}
</script>

<div class="inventory-page">
	{#if detail.state === 'error'}
		<VmDetailErrorState
			vmId={detail.summary.vm_id}
			requestedVmId={data.requestedVmId}
			currentTab={detail.currentTab}
			nodeId={detail.summary.node_id}
			errorMessage={detail.errorMessage}
			onRetry={() => void liveState.invalidateAndRefresh()}
		/>
	{:else if detail.state === 'empty'}
		<EmptyInfrastructureState
			title="Instance not found"
			description="No instance is recognized with this ID."
			hint="Return to Instances and refresh the list."
		/>
	{:else}
		<VmDetailHeader vmId={detail.summary.vm_id}
			title={detail.summary.name || 'Not available'}
			eyebrow={`Instance ID ${detail.summary.vm_id}`}
			description={detail.summary.description} labels={detail.summary.labels}
			desiredGeneration={detail.summary.desired_generation} canEditMetadata={roleResolved && (role === 'operator' || role === 'admin')}
			statusLabel={powerDisplay.label}
			statusValue={powerDisplay.value}
			statusSource={powerDisplay.source}
			tone={powerDisplay.tone}
			parentLabel="Instances"
			parentHref="/vms"
			instanceActions={actions}
			onAction={handleAction}
		/>

		<VmDetailRefreshNotice notice={vmRefresh.notice} />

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
					onRefreshSnapshots={() => vmData.loadSnapshots()}
					events={vmData.events}
					eventsLoading={vmData.eventsLoading}
					eventsError={vmData.eventsError}
					onEnroll={() => (agentEnrollOpen = true)}
					restartAction={actions.find((action) => action.id === 'restart') ?? null}
					onRestart={() => executeConsoleRestart(vmRefresh, detail.summary.vm_id, detail.summary.name)}
				/>
			</section>

			<VmDetailSupportRail
				nodeId={detail.summary.node_id}
				configProps={detail.configuration.map((c) => ({ ...c }))}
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
