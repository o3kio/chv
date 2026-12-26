<script lang="ts">
	import PageHeaderWithAction from '#lib/components/shell/PageHeaderWithAction.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import CompactMetricCard from '#lib/components/shared/CompactMetricCard.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import MaintenanceWindowList from '#lib/components/maintenance/MaintenanceWindowList.svelte';
	import MaintenanceWindowCreateModal from '#lib/components/maintenance/MaintenanceWindowCreateModal.svelte';
	import MaintenanceWindowCancelDialog from '#lib/components/maintenance/MaintenanceWindowCancelDialog.svelte';
	import MaintenanceHostActions from '#lib/components/maintenance/MaintenanceHostActions.svelte';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import { getStoredRole } from '#lib/api/client.ts';
	import type { PageData } from './$types';
	import { onMount } from 'svelte';
	import { Activity, Plus } from 'lucide-svelte';
	import {
		buildMaintenanceView,
		shouldShowMaintenanceEmptyState,
		type MaintenanceWindowView
	} from '#lib/webui/maintenance.ts';
	import type {
		CancelMaintenanceWindowResponse,
		CreateMaintenanceWindowResponse
	} from '#lib/bff/types.ts';

	let { data }: { data: PageData } = $props();

	const page = getPageDefinition('/maintenance');
	const maintenance = $derived(buildMaintenanceView(data.maintenance, data.hosts));
	const showEmpty = $derived(shouldShowMaintenanceEmptyState(maintenance, data.hostsError));

	let role = $state<string | null>(null);
	let roleResolved = $state(false);
	let createOpen = $state(false);
	let cancelOpen = $state(false);
	let cancelTarget = $state<MaintenanceWindowView | null>(null);
	let actionNotice = $state('');

	onMount(() => {
		role = getStoredRole();
		roleResolved = true;
	});

	const normalizedRole = $derived((role ?? '').trim().toLowerCase());
	const canOperate = $derived(
		roleResolved && (normalizedRole === 'admin' || normalizedRole === 'operator')
	);
	const roleHint = $derived(
		!roleResolved
			? 'Checking permissions...'
			: normalizedRole === 'viewer'
				? 'Requires operator or admin role'
				: canOperate
					? null
					: 'Role not confirmed; sign in again'
	);

	const evacuatingCount = $derived(
		maintenance.nodes.filter((node) => node.state === 'draining').length
	);
	const inMaintenanceCount = $derived(
		maintenance.nodes.filter((node) => node.state === 'in_maintenance').length
	);

	function openCancel(window: MaintenanceWindowView) {
		if (!canOperate) return;
		cancelTarget = window;
		cancelOpen = true;
	}

	function onCreated(result: CreateMaintenanceWindowResponse) {
		const audit = result.audit_id ? ` Audit ${result.audit_id}.` : '';
		actionNotice = `Window ${result.window.window_id} created with status ${result.window.status}.${audit}`;
	}

	function onCancelled(result: CancelMaintenanceWindowResponse) {
		const audit = result.audit_id ? ` Audit ${result.audit_id}.` : '';
		actionNotice = `Window ${result.window.window_id} cancelled; terminal status ${result.window.status}.${audit}`;
	}
</script>

<div class="inventory-page">
	<PageHeaderWithAction page={page}>
		{#snippet actions()}
			{#if canOperate}
				<Button variant="primary" onclick={() => (createOpen = true)}>
					<Plus size={14} />
					Create window
				</Button>
			{/if}
		{/snippet}
	</PageHeaderWithAction>

	{#if data.error}
		<ErrorState />
	{:else if showEmpty}
		<EmptyInfrastructureState
			title="No maintenance activity"
			description="No maintenance windows are recorded and no hosts are available."
			hint="Windows are coordination records. Host actions and read-only re-home plan status are available per host."
		/>
	{:else}
		{#if actionNotice}
			<div class="action-notice" role="status">{actionNotice}</div>
		{/if}
		<div class="inventory-metrics">
			<CompactMetricCard label="Draining hosts" value={evacuatingCount} color="warning" />
			<CompactMetricCard label="In maintenance" value={inMaintenanceCount} color="neutral" />
			<CompactMetricCard
				label="Pending actions"
				value={maintenance.pendingActions}
				color={maintenance.pendingActions > 0 ? 'danger' : 'neutral'}
			/>
		</div>

		<main class="inventory-main">
			<div class="main-content-flow">
				<MaintenanceWindowList
					windows={maintenance.windows}
					{canOperate}
					{roleHint}
					onCancel={openCancel}
				/>

				<SectionCard title="Host maintenance and re-home" icon={Activity}>
					<MaintenanceHostActions
						hosts={maintenance.hosts}
						{role}
						{roleResolved}
						hostsError={data.hostsError}
					/>
				</SectionCard>
			</div>

			<aside class="support-area">
				<SectionCard title="Summary" icon={Activity}>
					<div class="audit-summary">
						<div class="summary-row">
							<span>Windows in view</span>
							<span>{maintenance.windows.length}</span>
						</div>
						<div class="summary-row">
							<span>Hosts</span>
							<span>{data.hostsError ? 'Unavailable' : maintenance.hosts.length}</span>
						</div>
						<div class="summary-row">
							<span>Pending actions</span>
							<span>{maintenance.pendingActions}</span>
						</div>
					</div>
				</SectionCard>
			</aside>
		</main>
	{/if}
</div>

<MaintenanceWindowCreateModal
	bind:open={createOpen}
	hosts={data.hosts.map((host) => ({ node_id: host.node_id, name: host.name }))}
	hostsError={data.hostsError}
	disabled={!canOperate}
	disabledReason={roleHint ?? ''}
	{onCreated}
/>

<MaintenanceWindowCancelDialog
	bind:open={cancelOpen}
	window={cancelTarget}
	disabled={!canOperate}
	disabledReason={roleHint ?? ''}
	{onCancelled}
/>

<style>
	.inventory-page {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}
	.action-notice {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--shell-line);
		border-radius: 0.25rem;
		background: var(--bg-surface-muted);
		font-size: var(--chv-text-xs);
		color: var(--chv-text);
		user-select: text;
	}
	.inventory-metrics {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
		gap: 0.75rem;
	}
	.inventory-main {
		display: grid;
		grid-template-columns: 1fr 300px;
		gap: 1rem;
		align-items: start;
	}
	.main-content-flow {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}
	.support-area {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}
	.audit-summary {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}
	.summary-row {
		display: flex;
		justify-content: space-between;
		font-size: 10px;
		color: var(--chv-color-neutral-600);
		padding: 0.35rem 0.5rem;
		background: var(--bg-surface-muted);
		border-radius: var(--radius-xs);
	}
	.summary-row span:last-child {
		font-weight: 800;
		color: var(--chv-color-neutral-900);
	}
	@media (max-width: 1100px) {
		.inventory-main {
			grid-template-columns: 1fr;
		}
	}
</style>
