<script lang="ts">
	import type { PageData } from './$types';
	import { getStoredToken } from '#lib/api/client.ts';
	import { mutateVm, deleteVm } from '#lib/bff/vms.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { vmOperationContext } from '#lib/webui/vm-operation-context.ts';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import DetailTabs from '#lib/components/shared/DetailTabs.svelte';
	import VmDetailErrorState from '#lib/components/vms/VmDetailErrorState.svelte';
	import VmDetailSupportRail from '#lib/components/vms/VmDetailSupportRail.svelte';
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
	let pendingAction = $state<string | null>(null);
	let supportRailOpen = $state(false);
	let migrateModalOpen = $state(false);
	let migrateSubmitting = $state(false);
	let agentEnrollOpen = $state(false);

	async function retryDetailLoad() {
		await liveState.invalidateAndRefresh();
	}

	async function executeAction(action: string) {
		pendingAction = action;
		const token = getStoredToken() ?? undefined;
		const vm_id = detail.summary.vm_id;
		const target = { id: vm_id, name: detail.summary.name };

		try {
			if (action === 'delete') {
				await mutateWithRefresh(
					() => deleteVm({ vm_id, requested_by: 'webui' }, token),
					{
						patterns: ['vms:'],
						detailId: vm_id,
						delayMs: 2000,
						successMessage: `Instance ${vm_id} delete accepted`,
						errorMessage: 'Instance action failed',
						operation: vmOperationContext('delete', target)
					}
				);
			} else {
				const apiAction = action === 'shutdown' ? 'stop' : action;
				const isForce = action === 'poweroff';
				await mutateWithRefresh(
					() => mutateVm({ vm_id, action: apiAction, force: isForce }, token),
					{
						patterns: ['vms:'],
						detailId: vm_id,
						delayMs: 2000,
						successMessage: `Instance ${action} accepted`,
						errorMessage: 'Instance action failed',
						operation: vmOperationContext(action, target)
					}
				);
			}
		} catch {
			// Error already toasted by mutateWithRefresh
		} finally {
			pendingAction = null;
		}
	}

	async function executeMigrate(targetNodeId: string, pauseFirst: boolean) {
		migrateSubmitting = true;
		const token = getStoredToken() ?? undefined;
		const vm_id = detail.summary.vm_id;

		try {
			await mutateWithRefresh(
				() =>
					mutateVm(
						{
							vm_id,
							action: 'migrate',
							force: false,
							target_node_id: targetNodeId,
							pause_first: pauseFirst
						},
						token
					),
				{
					patterns: ['vms:'],
					detailId: vm_id,
					successMessage: `Migration of instance ${vm_id} accepted`,
					errorMessage: 'Migration failed',
					operation: vmOperationContext('migrate', { id: vm_id, name: detail.summary.name })
				}
			);
			migrateModalOpen = false;
		} catch {
			// Error already toasted by mutateWithRefresh
		} finally {
			migrateSubmitting = false;
		}
	}

	const configProps = $derived(
		detail.configuration.map((c) => ({ label: c.label, value: c.value }))
	);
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
			title={detail.summary.name}
			eyebrow={`Instance ID ${detail.summary.vm_id}`}
			statusLabel={reportedPowerLabel(detail.summary)}
			tone={statusTone(detail.summary)}
			parentLabel="Instances"
			parentHref="/vms"
			{pendingAction}
			powerState={actionPowerState(detail.summary)}
			onExecute={executeAction}
			onMigrate={() => {
				migrateModalOpen = true;
			}}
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

<VmMigrateModal
	bind:open={migrateModalOpen}
	vmId={detail.summary.vm_id}
	currentNodeId={detail.summary.node_id}
	submitting={migrateSubmitting}
	onmigrate={executeMigrate}
	onclose={() => {
		migrateModalOpen = false;
	}}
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
