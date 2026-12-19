<script lang="ts">
	import type { PageData } from './$types';
	import { goto } from '$app/navigation';
	import { onMount } from 'svelte';
	import { getStoredToken, getStoredRole } from '#lib/api/client.ts';
	import { mutateNode } from '#lib/bff/nodes.ts';
	import { mutateWithRefresh, isMutationOutcomeError } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import { nodeOperationContext } from '#lib/webui/node-operation-context.ts';
	import OperationOutcomeNotice from '#lib/components/vms/OperationOutcomeNotice.svelte';
	import NodeLifecycleDialog from '#lib/components/nodes/NodeLifecycleDialog.svelte';
	import type { NodeLifecycleAction } from '#lib/components/nodes/node-lifecycle.ts';
	import NodeLifecycleActions from '#lib/components/nodes/NodeLifecycleActions.svelte';
	import ResourceDetailHeader from '#lib/components/shell/ResourceDetailHeader.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import CompactMetricCard from '#lib/components/shared/CompactMetricCard.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import { Activity, Box, Info, AlertTriangle, ShieldCheck } from 'lucide-svelte';
	import TargetMonitoringPanel from '#lib/components/monitoring/TargetMonitoringPanel.svelte';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import { nodeObservationFromPlacement, nodeObservationLabel, nodeObservationStateLabel, nodeStateLabel, nodeStateTone } from '#lib/webui/node-state.ts';

	let { data }: { data: PageData } = $props();

	const detail = $derived(data.detail);
	const receivedAtMs = $derived(detail.summary.metadata_received_at_ms ?? null);
	let nowMs = $state(Date.now());
	let pendingAction = $state<string | null>(null);
	let lifecycleAction = $state<NodeLifecycleAction | null>(null);
	let lifecycleOpen = $state(false);
	let role = $state<string | null>(null);
	let roleResolved = $state(false);
	let outcomeKey = $state<string | null>(null);
	const outcome = $derived(operationOutcomes.byKey(outcomeKey));

	onMount(() => {
		role = getStoredRole();
		roleResolved = true;
		const timer = setInterval(() => {
			nowMs = Date.now();
		}, 1000);
		return () => clearInterval(timer);
	});

	function openLifecycle(action: NodeLifecycleAction) {
		if (pendingAction) return;
		lifecycleAction = action;
		lifecycleOpen = true;
	}

	function normalizeTone(status: string): ShellTone {
		const s = status.toLowerCase();
		if (['healthy', 'ready', 'active', 'online'].includes(s)) return 'healthy';
		if (['warning', 'maintenance', 'draining', 'starting', 'paused'].includes(s)) return 'warning';
		return ['degraded', 'offline', 'failed', 'error'].includes(s) ? 'failed' : 'unknown';
	}

	async function executeAction(
		action: string,
		options?: { allow_workload_stop?: boolean; force?: boolean; reason?: string }
	): Promise<boolean> {
		if (pendingAction) return false;
		pendingAction = action;
		const token = getStoredToken() ?? undefined;
		const node_id = detail.summary.node_id;
		let succeeded = true;
		outcomeKey = null;
		try {
			await mutateWithRefresh(
				() => mutateNode({ node_id, action, ...options }, token),
				{
					patterns: ['nodes:'],
					successMessage: `Host action accepted`,
					throwOnRefreshFailure: true,
					errorMessage: 'Action failed',
					operation: nodeOperationContext(action, {
						id: node_id,
						name: detail.summary.name
					})
				}
			);
		} catch (err: unknown) {
			succeeded = false;
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
			}
		} finally {
			pendingAction = null;
		}
		if (succeeded && action === 'remove') {
			// The removed node is excluded from every read surface; staying on
			// its detail route would only render a 404 refresh.
			await goto('/nodes');
		}
		return succeeded;
	}

	async function confirmLifecycle(options: {
		allow_workload_stop: boolean;
		force: boolean;
		reason: string;
	}): Promise<boolean> {
		const action = lifecycleAction;
		if (!action || pendingAction) return false;
		const succeeded = await executeAction(action, options);
		if (succeeded) lifecycleAction = null;
		return succeeded;
	}

	const observation = $derived(nodeObservationFromPlacement(detail.summary.placement, nowMs, receivedAtMs));
	const stateTone = $derived(nodeStateTone(detail.summary.state, detail.summary.health, detail.summary.placement, nowMs, receivedAtMs, detail.summary.maintenance));
	const healthConfirmedHealthy = $derived(stateTone === 'healthy');
	const postureProps = $derived([
		{ label: 'Lifecycle state', value: detail.summary.state || 'Unknown' },
		{ label: 'Health', value: detail.summary.health || 'unknown' },
		{ label: 'Last observed', value: nodeObservationLabel(detail.summary.placement, nowMs, receivedAtMs) },
		{ label: 'Observation state', value: nodeObservationStateLabel(detail.summary.placement, nowMs, receivedAtMs) },
		{ label: 'Storage capacity', value: detail.summary.storage },
		{ label: 'Network', value: detail.summary.network },
		{ label: 'KVM', value: detail.summary.hypervisor_capabilities?.includes('kvm') ? 'Enabled' : 'Unavailable' }
	]);

	const configProps = $derived(detail.configuration.map(c => ({ label: c.label, value: c.value })));

	const vmColumns = [
		{ key: 'name', label: 'Instance' },
		{ key: 'power_state', label: 'Power state', align: 'center' as const },
		{ key: 'health', label: 'Health', align: 'center' as const },
		{ key: 'cpu', label: 'Allocated vCPUs', align: 'right' as const },
		{ key: 'memory', label: 'Allocated memory', align: 'right' as const }
	];

	const vmRows = $derived(detail.hosted_vms.map(v => {
		// #799: qualify a non-observed state so the projection is never presented as an observation.
		const source = v.power_state_source;
		const label = source && source !== 'observed' ? `${v.power_state} (${source})` : v.power_state;
		const tone = source && source !== 'observed' && source !== 'authority' ? 'unknown' : normalizeTone(v.power_state);
		return { ...v, power_state: { label, tone }, health: { label: v.health, tone: normalizeTone(v.health) } };
	}));

	const timelineTasks = $derived(detail.recent_tasks.map(t => ({ ...t, tone: normalizeTone(t.status) })));
</script>

<div class="inventory-page">
	{#if detail.state === 'error'}
		<ErrorState title="Host details unavailable" description="The control plane could not load this host's details." />
	{:else if detail.state === 'empty'}
		<EmptyInfrastructureState title="Host not found" description="No host exists with this host ID." />
	{:else}
		<ResourceDetailHeader 
			title={detail.summary.name} 
			eyebrow="Host ID {detail.summary.node_id}"
			statusLabel={nodeStateLabel(detail.summary.state, detail.summary.placement, nowMs, receivedAtMs)}
			tone={stateTone}
			parentLabel="Hosts"
			parentHref="/nodes"
		>
			{#snippet actions()}
				<NodeLifecycleActions
					maintenance={detail.summary.maintenance}
					{pendingAction}
					{role}
					{roleResolved}
					onAction={executeAction}
					onLifecycle={openLifecycle}
				/>
			{/snippet}
		</ResourceDetailHeader>

		{#if outcome}
			<OperationOutcomeNotice entry={outcome} fallbackTarget={detail.summary.name} />
		{/if}

		<div class="inventory-metrics">
			<CompactMetricCard label="CPU capacity" value={detail.summary.cpu} color="primary" />
			<CompactMetricCard label="Memory capacity" value={detail.summary.memory} color="primary" />
			<CompactMetricCard label="Storage capacity" value={detail.summary.storage} color="neutral" />
			<CompactMetricCard label="Network" value={detail.summary.network} color="neutral" />
		</div>

		<main class="inventory-main">
			<section class="detail-content">
				<SectionCard title="Host summary" icon={Activity}>
					<PropertyGrid properties={postureProps} columns={2} />
				</SectionCard>

				<SectionCard title="Host metrics" icon={Activity}>
					<TargetMonitoringPanel
						targetKind="node"
						targetId={detail.summary.node_id}
						metricIds={[
							'node.cpu.capacity_ratio',
							'node.cpu.load1',
							'node.memory.available_bytes',
							'node.swap.used_bytes',
							'node.fs.available_bytes',
							'node.net.rx_bytes_total',
							'node.net.tx_bytes_total',
							'node.block.read_bytes_total',
							'node.block.write_bytes_total'
						]}
					/>
				</SectionCard>

				<SectionCard title="Instances on this host" icon={Box} badgeLabel={String(detail.hosted_vms.length)}>
					{#if detail.hosted_vms.length === 0}
						<p class="empty-hint">No instances are placed on this host.</p>
					{:else}
						<InventoryTable 
							columns={vmColumns} 
							rows={vmRows} 
							rowHref={(row) => `/vms/${row.vm_id}`} 
						>
               {#snippet cell({ column, row })}
                 {#if column.key === 'name'}
                   <span class="workload-name">{row.name}</span>
                 {:else if column.key === 'power_state' || column.key === 'health'}
                   <StatusBadge label={(row as any)[column.key].label} tone={(row as any)[column.key].tone} />
                 {:else}
                    <span class="cell-text">{(row as Record<string, unknown>)[column.key]}</span>
                 {/if}
               {/snippet}
            </InventoryTable>
					{/if}
				</SectionCard>

				<SectionCard title="Recent tasks" icon={Activity}>
					<TaskTimeline tasks={timelineTasks} />
				</SectionCard>
			</section>

			<aside class="support-area">
				<SectionCard title="Health" icon={ShieldCheck}>
					{#if healthConfirmedHealthy}
						<div class="safety-sign">
							<ShieldCheck size={16} />
							<span>Health reported healthy</span>
						</div>
					{:else}
						<div class="safety-sign alert">
							<AlertTriangle size={16} />
							<span>
								{#if detail.summary.health.trim().toLowerCase() === 'healthy'}
									Healthy health signal not confirmed by fresh observation
								{:else}
									Health reported {detail.summary.health || 'unknown'}
								{/if}
							</span>
						</div>
					{/if}
					{#if observation.stale}
						<p class="mt-2 text-(length:--chv-text-xs) text-(--shell-text-muted)">
							Agent observation is stale ({nodeObservationLabel(detail.summary.placement, nowMs, receivedAtMs)}).
							Lifecycle authority is unchanged; revalidate before depending on this state.
						</p>
					{/if}
				</SectionCard>

				<SectionCard title="Host details">
					<PropertyGrid 
						columns={1}
						properties={[
							{ label: 'Version', value: detail.summary.version },
							{ label: 'Uptime', value: detail.summary.uptime || '—' },
							{ label: 'Last check-in', value: detail.summary.last_checkin || '—' },
							{ label: 'Last observed', value: nodeObservationLabel(detail.summary.placement, nowMs, receivedAtMs) },
							{ label: 'Observation source', value: observation.source ?? 'Not supplied' }
						]} 
					/>
				</SectionCard>

				<SectionCard title="Configuration" icon={Info}>
					<PropertyGrid properties={configProps} columns={1} />
				</SectionCard>
			</aside>
		</main>
	{/if}
</div>

<NodeLifecycleDialog
	bind:open={lifecycleOpen}
	action={lifecycleAction ?? 'drain'}
	nodeId={detail.summary.node_id}
	nodeName={detail.summary.name}
	workloads={detail.hosted_vms}
	busy={pendingAction !== null}
	onConfirm={confirmLifecycle}
	onCancel={() => (lifecycleAction = null)}
/>

<style>
	.inventory-page {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.empty-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
		padding: 1rem 0;
	}
</style>
