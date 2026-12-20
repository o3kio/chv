<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import { Activity, Minus, Plus, X } from 'lucide-svelte';
	import {
		buildActiveChangesSummary,
		type OverviewModel,
		type RecentTaskViewModel
	} from '#lib/helpers/dashboard.ts';

	interface Props {
		overview: OverviewModel;
		tasks: RecentTaskViewModel[];
		collapsed: boolean;
		onToggleCollapsed: () => void;
		onHide: () => void;
	}

	let { overview, tasks, collapsed, onToggleCollapsed, onHide }: Props = $props();

	const visibleTasks = $derived(tasks.slice(0, 4));
	const summary = $derived(buildActiveChangesSummary(overview, visibleTasks.length, 4));
</script>

<SectionCard
	title="Active changes"
	icon={Activity}
	badgeLabel={summary.activeTotal > 0 ? `${summary.activeTotal} active` : 'Idle'}
	badgeTone={summary.activeTotal > 0 ? 'warning' : 'neutral'}
	{collapsed}
>
	{#snippet actions()}
		<button
			class="panel-icon-button"
			type="button"
			aria-label={collapsed ? 'Expand active changes' : 'Minimize active changes'}
			onclick={onToggleCollapsed}
		>
			{#if collapsed}<Plus size={12} />{:else}<Minus size={12} />{/if}
		</button>
		<button
			class="panel-icon-button"
			type="button"
			aria-label="Remove active changes from dashboard"
			onclick={onHide}
		>
			<X size={12} />
		</button>
	{/snippet}
	<p class="active-changes-meta" data-testid="active-changes-meta">
		{summary.scopeLabel}: {summary.activeTotal} active task{summary.activeTotal === 1 ? '' : 's'} ·
		Showing {summary.recentShown} of {summary.recentTotal} recent operation{summary.recentTotal === 1
			? ''
			: 's'} · Source: {summary.source}
	</p>
	<TaskTimeline tasks={visibleTasks} emptyText="No active or recent operations recorded." />
</SectionCard>

<style>
	.active-changes-meta {
		margin: 0 0 0.55rem;
		font-size: 10px;
		line-height: 1.45;
		color: var(--shell-text-muted);
	}
</style>
