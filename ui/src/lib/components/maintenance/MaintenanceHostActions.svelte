<script lang="ts">
	import { getStoredToken } from '#lib/api/client.ts';
	import { getNode, mutateNode } from '#lib/bff/nodes.ts';
	import type { NodeHostedVm } from '#lib/bff/types.ts';
	import { mutateWithRefresh, isMutationOutcomeError } from '#lib/stores/mutation.svelte.ts';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import { nodeActionLabel, nodeOperationContext } from '#lib/webui/node-operation-context.ts';
	import type {
		MaintenanceHostView,
		MaintenanceRehomeLoadState,
		MaintenanceRehomeView
	} from '#lib/webui/maintenance.ts';
	import OperationOutcomeNotice from '#lib/components/vms/OperationOutcomeNotice.svelte';
	import NodeLifecycleActions from '#lib/components/nodes/NodeLifecycleActions.svelte';
	import NodeLifecycleDialog from '#lib/components/nodes/NodeLifecycleDialog.svelte';
	import MaintenanceHostRehome from './MaintenanceHostRehome.svelte';
	import MaintenanceRehomeDialogNotice from './MaintenanceRehomeDialogNotice.svelte';
	import MaintenanceCoordinationNote from './MaintenanceCoordinationNote.svelte';
	import type { NodeLifecycleAction } from '#lib/components/nodes/node-lifecycle.ts';

	interface Props {
		hosts: MaintenanceHostView[];
		role: string | null;
		roleResolved: boolean;
		hostsError?: boolean;
	}

	let { hosts, role, roleResolved, hostsError = false }: Props = $props();

	let pendingByNode = $state<Record<string, string | null>>({});
	let dialogOpen = $state(false);
	let lifecycleAction = $state<NodeLifecycleAction>('drain');
	let lifecycleHost = $state<MaintenanceHostView | null>(null);
	let workloads = $state<NodeHostedVm[]>([]);
	let workloadsState = $state<'ready' | 'loading' | 'unavailable'>('ready');
	let outcomeKey = $state<string | null>(null);
	let actionError = $state('');
	let rehomeByNode = $state<Record<string, MaintenanceRehomeView | null>>({});
	let rehomeStateByNode = $state<Record<string, MaintenanceRehomeLoadState>>({});
	let rehomeRefreshByNode = $state<Record<string, number>>({});
	let dialogSeq = 0;
	const outcome = $derived(operationOutcomes.byKey(outcomeKey));
	const dialogRehomeState = $derived(
		lifecycleHost ? (rehomeStateByNode[lifecycleHost.node_id] ?? 'idle') : 'idle'
	);
	const dialogRehome = $derived(
		lifecycleHost && lifecycleAction === 'enter_maintenance' && dialogRehomeState === 'ready'
			? (rehomeByNode[lifecycleHost.node_id] ?? null)
			: null
	);

	function pendingFor(nodeId: string): string | null {
		return pendingByNode[nodeId] ?? null;
	}

	function bumpRehome(nodeId: string) {
		rehomeStateByNode = { ...rehomeStateByNode, [nodeId]: 'loading' };
		rehomeByNode = { ...rehomeByNode, [nodeId]: null };
		rehomeRefreshByNode = {
			...rehomeRefreshByNode,
			[nodeId]: (rehomeRefreshByNode[nodeId] ?? 0) + 1
		};
	}

	function setRehomeStatus(
		nodeId: string,
		state: MaintenanceRehomeLoadState,
		view: MaintenanceRehomeView | null
	) {
		rehomeStateByNode = { ...rehomeStateByNode, [nodeId]: state };
		rehomeByNode = { ...rehomeByNode, [nodeId]: view };
	}

	function formatError(err: unknown, fallback: string): string {
		if (!(err instanceof Error)) return fallback;
		const code = 'code' in err && typeof err.code === 'string' ? err.code : '';
		if (code && !err.message.includes(code)) return `${code}: ${err.message}`;
		return err.message || fallback;
	}

	async function executeAction(
		host: MaintenanceHostView,
		action: string,
		options?: { allow_workload_stop?: boolean; force?: boolean; reason?: string }
	): Promise<boolean> {
		if (pendingByNode[host.node_id]) return false;
		pendingByNode[host.node_id] = action;
		outcomeKey = null;
		actionError = '';
		const token = getStoredToken() ?? undefined;
		let succeeded = true;
		try {
			await mutateWithRefresh(
				() => mutateNode({ node_id: host.node_id, action, ...options }, token),
				{
					patterns: ['nodes:'],
					successMessage: `Host action accepted: ${nodeActionLabel(action)}`,
					throwOnRefreshFailure: true,
					errorMessage: 'Host action failed',
					operation: nodeOperationContext(action, { id: host.node_id, name: host.name })
				}
			);
		} catch (err) {
			succeeded = false;
			if (isMutationOutcomeError(err) && err.outcomePhase !== 'rejected') {
				outcomeKey = err.outcomeKey ?? null;
			} else {
				actionError = formatError(err, 'Host action failed');
			}
		} finally {
			pendingByNode[host.node_id] = null;
		}
		// Reload persisted re-home status after the action outcome instead of
		// predicting plan/entry state in the browser. A successful removal
		// tombstones the node, so its re-home read would correctly 404.
		if (!(succeeded && action === 'remove')) bumpRehome(host.node_id);
		return succeeded;
	}

	async function openLifecycle(host: MaintenanceHostView, action: NodeLifecycleAction) {
		if (pendingByNode[host.node_id] || dialogOpen) return;
		outcomeKey = null;
		actionError = '';
		lifecycleHost = host;
		lifecycleAction = action;
		dialogOpen = true;
		workloads = [];
		workloadsState = 'loading';
		if (action === 'drain' || action === 'enter_maintenance') bumpRehome(host.node_id);
		const seq = ++dialogSeq;
		try {
			const res = await getNode({ node_id: host.node_id }, getStoredToken() ?? undefined);
			if (seq !== dialogSeq) return;
			workloads = res.hostedVms ?? [];
			workloadsState = 'ready';
		} catch {
			if (seq !== dialogSeq) return;
			workloadsState = 'unavailable';
		}
	}

	async function confirmLifecycle(options: {
		allow_workload_stop: boolean;
		force: boolean;
		reason: string;
	}): Promise<boolean> {
		const host = lifecycleHost;
		if (!host || pendingByNode[host.node_id]) return false;
		const succeeded = await executeAction(host, lifecycleAction, options);
		if (succeeded) {
			dialogOpen = false;
			lifecycleHost = null;
		}
		return succeeded;
	}

	function cancelDialog() {
		dialogSeq += 1;
		actionError = '';
		lifecycleHost = null;
	}
</script>

<div class="host-actions">
	<MaintenanceCoordinationNote />

	{#if outcome && !dialogOpen}
		<OperationOutcomeNotice entry={outcome} fallbackTarget={lifecycleHost?.name ?? ''} />
	{/if}
	{#if actionError && !dialogOpen}
		<div class="action-error" role="alert">{actionError}</div>
	{/if}

	{#if hostsError}
		<p class="empty-hint" role="alert">Hosts could not be loaded; host actions are unavailable.</p>
	{:else if hosts.length === 0}
		<p class="empty-hint">No live hosts are available for maintenance actions.</p>
	{:else}
		<div class="host-list">
			{#each hosts as host (host.node_id)}
				<div class="host-row">
					<div class="host-row-top">
						<div class="host-info">
							<a class="host-name" href={`/nodes/${host.node_id}`}>{host.name}</a>
							<span class="host-meta">{host.node_id} · {host.state}</span>
						</div>
						<NodeLifecycleActions
							maintenance={host.maintenance}
							pendingAction={pendingFor(host.node_id)}
							{role}
							{roleResolved}
							onAction={(action) => executeAction(host, action)}
							onLifecycle={(action) => openLifecycle(host, action)}
						/>
					</div>
					<MaintenanceHostRehome
						{host}
						refreshKey={rehomeRefreshByNode[host.node_id] ?? 0}
						onStatus={(state, view) => setRehomeStatus(host.node_id, state, view)}
					/>
				</div>
			{/each}
		</div>
	{/if}
</div>

<NodeLifecycleDialog
	bind:open={dialogOpen}
	action={lifecycleAction}
	nodeId={lifecycleHost?.node_id ?? ''}
	nodeName={lifecycleHost?.name}
	{workloads}
	{workloadsState}
	error={actionError}
	busy={lifecycleHost ? pendingFor(lifecycleHost.node_id) !== null : false}
	onConfirm={confirmLifecycle}
	onCancel={cancelDialog}
>
	{#snippet notice()}
		{#if lifecycleAction === 'enter_maintenance'}
			<MaintenanceRehomeDialogNotice
				state={dialogRehomeState}
				summary={dialogRehome?.summary ?? null}
			/>
		{/if}
		{#if outcome}
			<OperationOutcomeNotice entry={outcome} fallbackTarget={lifecycleHost?.name ?? ''} />
		{/if}
	{/snippet}
</NodeLifecycleDialog>

<style>
	.host-actions {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}
	.host-list {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}
	.host-row {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		background: var(--bg-surface-muted);
		border-radius: var(--radius-xs);
	}
	.host-row-top {
		display: flex;
		justify-content: space-between;
		align-items: flex-start;
		gap: 1rem;
	}
	.host-info {
		display: flex;
		flex-direction: column;
		gap: 1px;
		min-width: 0;
	}
	.host-name {
		font-size: 11px;
		font-weight: 700;
		color: var(--chv-color-neutral-900);
		text-decoration: none;
	}
	.host-name:hover {
		text-decoration: underline;
	}
	.host-meta {
		font-size: 10px;
		color: var(--chv-color-neutral-500);
	}
	.action-error {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--chv-color-danger, #b91c1c);
		border-radius: 0.25rem;
		color: var(--chv-color-danger, #b91c1c);
		font-size: var(--chv-text-sm);
	}
	.empty-hint {
		font-size: 11px;
		color: var(--chv-color-neutral-400);
		padding: 1rem;
		text-align: center;
	}
</style>
