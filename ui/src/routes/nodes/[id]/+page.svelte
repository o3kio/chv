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
	import HostDetailContent from '#lib/components/nodes/HostDetailContent.svelte';
	import HostDetailAside from '#lib/components/nodes/HostDetailAside.svelte';
	import ResourceDetailHeader from '#lib/components/shell/ResourceDetailHeader.svelte';
	import DetailTabs from '#lib/components/shared/DetailTabs.svelte';
	import CompactMetricCard from '#lib/components/shared/CompactMetricCard.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import { nodeStateLabel, nodeStateTone } from '#lib/webui/node-state.ts';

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

	const stateTone = $derived(
		nodeStateTone(
			detail.summary.state,
			detail.summary.health,
			detail.summary.placement,
			nowMs,
			receivedAtMs,
			detail.summary.maintenance
		)
	);
</script>

<div class="inventory-page">
	{#if detail.state === 'error'}
		<ErrorState title="Host details unavailable" description="The control plane could not load this host's details." />
	{:else if detail.state === 'empty'}
		<EmptyInfrastructureState title="Host not found" description="No host exists with this host ID." />
	{:else}
		<ResourceDetailHeader
			title={detail.summary.name || 'Not available'}
			eyebrow="Host ID {detail.summary.node_id}"
			statusLabel={nodeStateLabel(detail.summary.state, detail.summary.placement, nowMs, receivedAtMs)}
			tone={stateTone}
			parentLabel="Hosts"
			parentHref="/nodes"
		>
			{#snippet actions()}
				<NodeLifecycleActions
					maintenance={detail.summary.maintenance === true}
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

		<div class="tabs-area">
			<DetailTabs tabs={detail.sections} currentId={detail.currentTab} />
		</div>

		<main class="inventory-main">
			<section class="detail-content">
				<HostDetailContent {detail} {nowMs} {receivedAtMs} />
			</section>

			<HostDetailAside
				summary={detail.summary}
				configuration={detail.configuration}
				{nowMs}
				{receivedAtMs}
			/>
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
		min-width: 0;
	}

	.tabs-area {
		margin-top: -0.25rem;
	}

	.inventory-metrics {
		display: grid;
		grid-template-columns: repeat(4, minmax(0, 1fr));
		gap: 0.75rem;
	}

	.inventory-main {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(16rem, 20rem);
		gap: 1rem;
		align-items: start;
		min-width: 0;
	}

	.detail-content {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	@media (max-width: 1200px) {
		.inventory-main {
			grid-template-columns: minmax(0, 1fr);
		}
	}

	@media (max-width: 720px) {
		.inventory-metrics {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}

		.tabs-area {
			margin-top: 0;
		}
	}
</style>
