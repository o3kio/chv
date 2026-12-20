<script lang="ts">
	import { onMount } from 'svelte';
	import { browser } from '$app/env';
	import './+page.css';
	import PageHeaderWithAction from '#lib/components/shell/PageHeaderWithAction.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import LoadingState from '#lib/components/shell/LoadingState.svelte';
	import MonitoringHealthCard from '#lib/components/monitoring/MonitoringHealthCard.svelte';
	import OverviewMetrics from '#lib/components/dashboard/OverviewMetrics.svelte';
	import DashboardPanelBar from '#lib/components/dashboard/DashboardPanelBar.svelte';
	import AttentionPanel from '#lib/components/dashboard/AttentionPanel.svelte';
	import PinnedCriticals from '#lib/components/dashboard/PinnedCriticals.svelte';
	import ActiveChangesPanel from '#lib/components/dashboard/ActiveChangesPanel.svelte';
	import BriefingPanel from '#lib/components/dashboard/BriefingPanel.svelte';
	import CapacityCardPanel from '#lib/components/dashboard/CapacityCardPanel.svelte';
	import TopologyPanel from '#lib/components/dashboard/TopologyPanel.svelte';
	import { inventory } from '#lib/stores/inventory.svelte.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { taskStream } from '#lib/stores/task-stream.svelte.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import { dashboard } from '#lib/stores/dashboard.svelte.ts';
	import { dashboardTriage } from '#lib/stores/dashboard-triage.svelte.ts';
	import { isAuthExpiryError } from '#lib/webui/freshness.ts';
	import {
		buildAttentionItems,
		buildCapacityOverview,
		buildFleetBriefing,
		dashboardPanelStorageKey,
		defaultPanelCollapsedState,
		defaultPanelState,
		formatRecentTasks,
		getActiveTopologyResourceIds,
		normalizePanelPreferences,
		selectCriticalPinItems,
		type PanelId
	} from '#lib/helpers/dashboard.ts';

	let panelVisible = $state<Record<PanelId, boolean>>({ ...defaultPanelState });
	let panelCollapsed = $state<Record<PanelId, boolean>>({ ...defaultPanelCollapsedState });
	let panelPrefsLoaded = $state(false);
	let nowMs = $state(Date.now());

	const overview = $derived(dashboard.overview);
	const incidents = $derived(dashboardTriage.incidents);
	const recentTasks = $derived(formatRecentTasks(overview.recent_tasks));
	const activeTopologyResourceIds = $derived(getActiveTopologyResourceIds(recentTasks));
	const authExpired = $derived(
		liveState.authExpired || taskStream.authExpired || dashboard.authExpired
	);
	const liveDegraded = $derived(
		!authExpired &&
			(taskStream.transport === 'polling' ||
				(taskStream.status === 'error' && taskStream.transport !== 'sse'))
	);
	const acquisitionStale = $derived(
		dashboard.stale ||
			liveState.hasStaleData ||
			liveState.hasCacheFallback ||
			(authExpired &&
				(liveState.inventoryLoaded || liveState.lastSuccessfulFetchAt !== null))
	);
	const fleetBriefing = $derived(
		buildFleetBriefing(
			overview,
			inventory.nodes,
			inventory.vms,
			nowMs,
			acquisitionStale,
			liveState.nodeInventoryScope
		)
	);
	const capacity = $derived(
		buildCapacityOverview(inventory.nodes, nowMs, liveState.nodeInventoryScope)
	);
	const attentionItems = $derived(
		buildAttentionItems({
			overview,
			nodes: inventory.nodes,
			...dashboardTriage.attentionInput,
			nowMs,
			acquisitionStale,
			liveDegraded,
			authExpired,
			liveLabel:
				'Live updates are unavailable; falling back to task polling. Task changes may be delayed.',
			capacity
		})
	);
	const incidentStatusText = $derived.by(() => {
		if (!browser || authExpired) return '';
		if (overview.state !== 'ready' && overview.state !== 'empty') return '';
		if (dashboardTriage.incidentsState === 'loading' && !dashboardTriage.incidentsLoaded) {
			return 'Loading incident details.';
		}
		if (dashboardTriage.incidentsState === 'error') {
			if (dashboardTriage.incidentsStale && dashboardTriage.incidents.length > 0) {
				return 'Incident refresh failed; showing last successfully loaded incident details (stale).';
			}
			if (dashboardTriage.incidentsStale && dashboardTriage.incidentsLoaded) {
				return overview.unresolved_alerts > 0 || overview.alerts.length > 0
					? 'Incident refresh failed; showing overview alert summary fallback (stale).'
					: 'Incident refresh failed; no current incident details are available (stale).';
			}
			return 'Incident details could not be loaded; overview alert summary is shown instead.';
		}
		return '';
	});
	const pinnedItems = $derived(
		selectCriticalPinItems(attentionItems, panelVisible.attention, panelCollapsed.attention)
	);
	const pinnedReason = $derived(panelVisible.attention ? 'collapsed' : 'hidden');
	const hasCriticalAttention = $derived(
		attentionItems.some((item) => item.severity === 'critical')
	);
	const attentionBadge = $derived(
		attentionItems.length > 0
			? `${attentionItems.length} item${attentionItems.length === 1 ? '' : 's'}`
			: 'Clear'
	);
	const overviewPage = getPageDefinition('/');

	$effect(() => {
		if (!browser) return;
		if (overview.state !== 'ready' && overview.state !== 'empty') return;
		const key = `${dashboard.lastSuccessAt ?? 'route'}:${liveState.authEpoch}`;
		dashboardTriage.sync(key, authExpired);
	});

	onMount(() => {
		// Route-entry revalidation happens after navigation/mount, never during
		// SvelteKit hover preloading of the universal loader.
		dashboard.setRouteActive(true);
		dashboard.startPolling();
		const clock = setInterval(() => {
			nowMs = Date.now();
		}, 1000);

		try {
			const stored = localStorage.getItem(dashboardPanelStorageKey);
			if (stored) {
				const prefs = normalizePanelPreferences(JSON.parse(stored));
				panelVisible = prefs.visible;
				panelCollapsed = prefs.collapsed;
			}
		} catch {
			// Ignore malformed local dashboard preferences.
		} finally {
			panelPrefsLoaded = true;
		}

		return () => {
			clearInterval(clock);
			dashboardTriage.dispose();
			dashboard.stopPolling();
			dashboard.setRouteActive(false);
		};
	});

	$effect(() => {
		const prefs = { visible: { ...panelVisible }, collapsed: { ...panelCollapsed } };
		if (!browser || !panelPrefsLoaded) return;
		localStorage.setItem(dashboardPanelStorageKey, JSON.stringify(prefs));
	});

	function togglePanelVisibility(id: PanelId) {
		panelVisible[id] = !panelVisible[id];
		if (panelVisible[id]) panelCollapsed[id] = false;
	}

	function togglePanelCollapsed(id: PanelId) {
		panelCollapsed[id] = !panelCollapsed[id];
	}

	function hidePanel(id: PanelId) {
		panelVisible[id] = false;
	}
</script>

<div class="cockpit-dashboard">
	<PageHeaderWithAction page={overviewPage} />

	{#if acquisitionStale && overview.state !== 'error' && overview.state !== 'loading' && !inventory.isLoading}
		<div
			class="mb-3 flex items-center gap-2 rounded-xs border border-(--color-warning, #b45309) bg-(--content-surface-muted) px-3 py-2 text-(length:--chv-text-xs) text-(--color-warning, #b45309)"
			role="status"
			data-testid="dashboard-stale-notice"
		>
			Data may be stale — showing last known fleet overview while refresh is unavailable.
		</div>
	{/if}

	{#if overview.state === 'error'}
		<ErrorState title="Overview unavailable" description="Health data for your clouds, hosts, and instances is currently unreachable." />
	{:else if overview.state === 'loading' || inventory.isLoading}
		<LoadingState title="Loading overview..." />
	{:else if overview.state === 'empty' && inventory.nodes.length === 0 && incidents.length === 0 && dashboardTriage.failureTasks.length === 0}
		<EmptyInfrastructureState
			title="No resources yet"
			description="No clouds or hosts have been reported yet."
			hint="Enroll a cloud and hosts to see topology."
		/>
	{:else}
		<OverviewMetrics {overview} />

		<DashboardPanelBar visible={panelVisible} onToggle={togglePanelVisibility} />

		{#if (!panelVisible.attention || panelCollapsed.attention) && pinnedItems.length > 0}
			<PinnedCriticals items={pinnedItems} reason={pinnedReason} />
		{/if}

		<div class="cockpit-triage">
			{#if panelVisible.attention}
				<AttentionPanel
					items={attentionItems}
					collapsed={panelCollapsed.attention}
					badgeLabel={attentionBadge}
					badgeTone={hasCriticalAttention
						? 'failed'
						: attentionItems.length > 0
							? 'warning'
							: 'healthy'}
					onToggleCollapsed={() => togglePanelCollapsed('attention')}
					onHide={() => hidePanel('attention')}
				/>
			{/if}

			{#if panelVisible.pipeline}
				<ActiveChangesPanel
					{overview}
					tasks={recentTasks}
					collapsed={panelCollapsed.pipeline}
					onToggleCollapsed={() => togglePanelCollapsed('pipeline')}
					onHide={() => hidePanel('pipeline')}
				/>
			{/if}

			<section class="cockpit-observed" aria-label="Observed health and capacity">
				{#if panelVisible.briefing}
					<BriefingPanel
						items={fleetBriefing}
						collapsed={panelCollapsed.briefing}
						onToggleCollapsed={() => togglePanelCollapsed('briefing')}
						onHide={() => hidePanel('briefing')}
					/>
				{/if}
				{#if panelVisible.capacity}
					<CapacityCardPanel
						{capacity}
						collapsed={panelCollapsed.capacity}
						onToggleCollapsed={() => togglePanelCollapsed('capacity')}
						onHide={() => hidePanel('capacity')}
					/>
				{/if}
				<div class="cockpit-monitoring">
					<MonitoringHealthCard />
				</div>
			</section>

			{#if panelVisible.topology}
				<TopologyPanel
					highlightedResourceIds={activeTopologyResourceIds}
					collapsed={panelCollapsed.topology}
					onToggleCollapsed={() => togglePanelCollapsed('topology')}
					onHide={() => hidePanel('topology')}
				/>
			{/if}
		</div>

	{/if}

	{#if incidentStatusText}
		<p class="sr-only" role="status" data-testid="incident-status">{incidentStatusText}</p>
	{/if}
</div>
