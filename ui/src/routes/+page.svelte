<script lang="ts">
	import { onMount } from 'svelte';
	import { browser } from '$app/env';
	import type { PageData } from './$types';
	import './+page.css';
	import PageHeaderWithAction from '#lib/components/shell/PageHeaderWithAction.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import SeverityShield from '#lib/components/shell/SeverityShield.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import LoadingState from '#lib/components/shell/LoadingState.svelte';
	import TopologyCanvas from '#lib/components/shared/TopologyCanvas.svelte';
	import CompactMetricCard from '#lib/components/shared/CompactMetricCard.svelte';
	import MonitoringHealthCard from '#lib/components/monitoring/MonitoringHealthCard.svelte';
	import {
		Activity,
		AlertCircle,
		Minus,
		Plus,
		Server,
		ShieldCheck,
		X
	} from 'lucide-svelte';
	import { inventory } from '#lib/stores/inventory.svelte.ts';
	import { liveState } from '#lib/stores/live-state.svelte.ts';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import { dashboard } from '#lib/stores/dashboard.svelte.ts';
	import {
		dashboardPanels,
		defaultPanelState,
		dashboardPanelStorageKey,
		formatRecentTasks,
		getActiveTopologyResourceIds,
		buildFleetBriefing,
		type PanelId
	} from '#lib/helpers/dashboard.ts';

	let { data }: { data: PageData } = $props();

	$effect(() => {
		dashboard.applyRouteOverview(data.overview, data.overviewMeta);
	});

	let panelVisible = $state<Record<PanelId, boolean>>({ ...defaultPanelState });
	let panelCollapsed = $state<Record<PanelId, boolean>>({
		briefing: false,
		attention: false,
		pipeline: false
	});
	let panelPrefsLoaded = $state(false);

	let nowMs = $state(Date.now());
	const overview = $derived(dashboard.overview);
	const recentTasks = $derived(formatRecentTasks(overview.recent_tasks));
	const activeTopologyResourceIds = $derived(getActiveTopologyResourceIds(recentTasks));
	const acquisitionStale = $derived(
		dashboard.stale ||
			liveState.hasStaleData ||
			liveState.hasCacheFallback ||
			(liveState.authExpired &&
				(liveState.inventoryLoaded || liveState.lastSuccessfulFetchAt !== null))
	);
	const fleetBriefing = $derived(
		buildFleetBriefing(overview, inventory.nodes, inventory.vms, nowMs, acquisitionStale)
	);
	const overviewPage = getPageDefinition('/');

	const hasBriefingRow = $derived(panelVisible.briefing || panelVisible.attention);
	const hasRailPanels = $derived(panelVisible.pipeline);
	const compactRail = $derived(hasRailPanels && panelCollapsed.pipeline);

	onMount(() => {
		// The route loader already revalidated the overview and supplied its
		// staleness metadata; avoid an immediate duplicate refresh on mount.
		dashboard.setRouteActive(true, { skipRefresh: true });
		dashboard.startPolling();
		const clock = setInterval(() => {
			nowMs = Date.now();
		}, 1000);

		try {
			const stored = localStorage.getItem(dashboardPanelStorageKey);
			if (stored) {
				const parsed = JSON.parse(stored) as {
					visible?: Partial<Record<PanelId, boolean>>;
					collapsed?: Partial<Record<PanelId, boolean>>;
				};
				panelVisible = { ...panelVisible, ...parsed.visible };
				panelCollapsed = { ...panelCollapsed, ...parsed.collapsed };
			}
		} catch {
			// Ignore malformed local dashboard preferences.
		} finally {
			panelPrefsLoaded = true;
		}

		return () => {
			clearInterval(clock);
			dashboard.stopPolling();
			dashboard.setRouteActive(false);
		};
	});

	$effect(() => {
		const prefs = {
			visible: { ...panelVisible },
			collapsed: { ...panelCollapsed }
		};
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

	{#if overview.state === 'error'}
		<ErrorState title="Overview unavailable" description="Health data for your clouds, hosts, and instances is currently unreachable." />
	{:else if overview.state === 'loading' || inventory.isLoading}
		<LoadingState title="Loading overview..." />
	{:else if overview.state === 'empty' && inventory.nodes.length === 0}
		<EmptyInfrastructureState
			title="No resources yet"
			description="No clouds or hosts have been reported yet."
			hint="Enroll a cloud and hosts to see topology."
		/>
	{:else}
		{#if acquisitionStale}
			<div
				class="mb-3 flex items-center gap-2 rounded-xs border border-(--color-warning, #b45309) bg-(--content-surface-muted) px-3 py-2 text-(length:--chv-text-xs) text-(--color-warning, #b45309)"
				role="status"
				data-testid="dashboard-stale-notice"
			>
				Data may be stale — showing last known fleet overview while refresh is unavailable.
			</div>
		{/if}
		<div class="cockpit-layout">
			<div class="cockpit-metrics">
				<CompactMetricCard
					label="Hosts"
					value={inventory.nodes.length}
					color="primary"
				/>
				<CompactMetricCard
					label="Observed Running"
					value={overview.vms_observed_running}
					unit={`/ ${overview.vms_total}`}
					color="accent"
				/>
				<CompactMetricCard
					label="Desired Running"
					value={overview.vms_desired_running}
					unit={`/ ${overview.vms_total}`}
					color="primary"
				/>
			</div>

			<div class="dashboard-panel-bar" role="group" aria-label="Dashboard panel visibility">
				<span>Dashboard panels</span>
				{#each dashboardPanels as panel}
					<button
						type="button"
						class:dashboard-panel-toggle--active={panelVisible[panel.id]}
						aria-pressed={panelVisible[panel.id]}
						onclick={() => togglePanelVisibility(panel.id)}
					>
						{panel.label}
					</button>
				{/each}
			</div>

			{#if hasBriefingRow}
				<div class="cockpit-briefing-grid" class:cockpit-briefing-grid--single={!(panelVisible.briefing && panelVisible.attention)}>
					{#if panelVisible.briefing}
						<SectionCard title="Summary" icon={ShieldCheck} collapsed={panelCollapsed.briefing}>
							{#snippet actions()}
								<button class="panel-icon-button" type="button" aria-label={panelCollapsed.briefing ? 'Expand summary' : 'Minimize summary'} onclick={() => togglePanelCollapsed('briefing')}>
									{#if panelCollapsed.briefing}<Plus size={12} />{:else}<Minus size={12} />{/if}
								</button>
								<button class="panel-icon-button" type="button" aria-label="Remove summary from dashboard" onclick={() => hidePanel('briefing')}>
									<X size={12} />
								</button>
							{/snippet}
							<div class="briefing-grid">
								{#each fleetBriefing as item}
									<article class="briefing-card">
										<p class="briefing-label">{item.label}</p>
										<p class="briefing-value">{item.value}</p>
										<p class="briefing-note">{item.note}</p>
									</article>
								{/each}
							</div>
						</SectionCard>
					{/if}

					{#if panelVisible.attention}
						<SectionCard
							title="Needs attention"
							icon={AlertCircle}
							badgeLabel={overview.unresolved_alerts > 0 ? String(overview.unresolved_alerts) : 'Clear'}
							badgeTone={overview.unresolved_alerts > 0 ? 'warning' : 'healthy'}
							collapsed={panelCollapsed.attention}
						>
							{#snippet actions()}
								<button class="panel-icon-button" type="button" aria-label={panelCollapsed.attention ? 'Expand alerts needing attention' : 'Minimize alerts needing attention'} onclick={() => togglePanelCollapsed('attention')}>
									{#if panelCollapsed.attention}<Plus size={12} />{:else}<Minus size={12} />{/if}
								</button>
								<button class="panel-icon-button" type="button" aria-label="Remove alerts needing attention from dashboard" onclick={() => hidePanel('attention')}>
									<X size={12} />
								</button>
							{/snippet}
							<ul class="attention-list">
								{#each overview.alerts.slice(0, 4) as alert}
									<li class="attention-item">
										<div class="attention-item__header">
											<SeverityShield severity={alert.severity} />
											<span class="attention-scope">{alert.scope}</span>
										</div>
										<p>{alert.summary}</p>
									</li>
								{/each}
								{#if overview.alerts.length === 0}
									<li class="attention-item attention-item--quiet">
										<Server size={15} />
										<div>
											<p>No alerts reported.</p>
											<span>No alerts need attention.</span>
										</div>
									</li>
								{/if}
							</ul>
						</SectionCard>
					{/if}
				</div>
			{/if}

			<div class="cockpit-workspace" class:cockpit-workspace--wide={!hasRailPanels} class:cockpit-workspace--compact-rail={compactRail}>
				<section class="cockpit-topology">
					<TopologyCanvas highlightedResourceIds={activeTopologyResourceIds} />
				</section>

				{#if hasRailPanels}
					<aside class="cockpit-rail">
						{#if panelVisible.pipeline}
							<SectionCard title="Active tasks" icon={Activity} badgeLabel="Live" collapsed={panelCollapsed.pipeline}>
								{#snippet actions()}
									<button class="panel-icon-button" type="button" aria-label={panelCollapsed.pipeline ? 'Expand active tasks' : 'Minimize active tasks'} onclick={() => togglePanelCollapsed('pipeline')}>
										{#if panelCollapsed.pipeline}<Plus size={12} />{:else}<Minus size={12} />{/if}
									</button>
									<button class="panel-icon-button" type="button" aria-label="Remove active tasks from dashboard" onclick={() => hidePanel('pipeline')}>
										<X size={12} />
									</button>
								{/snippet}
								<TaskTimeline tasks={recentTasks.slice(0, 4)} />
							</SectionCard>
						{/if}

						<MonitoringHealthCard />
					</aside>
				{/if}
			</div>
		</div>
	{/if}
</div>
