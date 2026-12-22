<script lang="ts">
	import PageHeaderWithAction from '#lib/components/shell/PageHeaderWithAction.svelte';
	import InventoryTable from '#lib/components/shell/InventoryTable.svelte';
	import InventoryPager from '#lib/components/shell/InventoryPager.svelte';
	import FilterBar from '#lib/components/shared/FilterBar.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import EmptyInfrastructureState from '#lib/components/shell/EmptyInfrastructureState.svelte';
	import ResourceLink from '#lib/components/shell/ResourceLink.svelte';
	import DurationLine from '#lib/components/shell/DurationLine.svelte';
	import CompactMetricCard from '#lib/components/shared/CompactMetricCard.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import TaskListSidebar from '#lib/components/tasks/TaskListSidebar.svelte';
	import { getPageDefinition } from '#lib/shell/app-shell.ts';
	import { getTaskStatusMeta, isActiveTaskStatus, normalizeTaskStatus, taskDetailHref } from '#lib/webui/tasks.ts';
	import {
		clearFiltersHref,
		filterChangeHref,
		pageChangeHref,
		sortChangeHref
	} from '#lib/webui/list-query.ts';
	import { TASK_FILTER_ALIASES, TASK_FILTER_KEYS } from '#lib/webui/tasks-load.ts';
	import { createPageCanonicalizer } from '#lib/webui/page-canonicalization.ts';
	import type { TableSortState } from '#lib/components/shared/datatable/useTableSorting.ts';
	import type { PageData } from './$types';
	import { User } from 'lucide-svelte';
	import { onDestroy } from 'svelte';
	import { afterNavigate, beforeNavigate, goto } from '$app/navigation';
	import { page as appPage } from '$app/state';

	let { data }: { data: PageData } = $props();

	const page = getPageDefinition('/tasks');
	const tasks = $derived(data.tasks);
	const items = $derived(tasks.items);

	const RESOURCE_KIND_LABELS: Record<string, string> = {
		vm: 'Instance',
		node: 'Host',
		volume: 'Volume',
		network: 'Network'
	};
	const WINDOW_LABELS: Record<string, string> = {
		active: 'Active only',
		'24h': 'Last 24 hours',
		'7d': 'Last 7 days',
		'30d': 'Last 30 days',
		all: 'All time'
	};

	const filters = $derived([
		{ key: 'query', label: 'Search', type: 'text' as const, placeholder: 'Task ID or resource...' },
		{
			key: 'status',
			label: 'Status',
			type: 'select' as const,
			options: tasks.filters.options.statuses.map((s: string) => ({
				value: s,
				label: getTaskStatusMeta(s).label
			}))
		},
		{
			key: 'resourceKind',
			label: 'Resource',
			type: 'select' as const,
			options: tasks.filters.options.resourceKinds.map((k: string) => ({
				value: k,
				label: RESOURCE_KIND_LABELS[k] ?? k
			}))
		},
		{
			key: 'window',
			label: 'Window',
			type: 'select' as const,
			options: tasks.filters.options.windows.map((w: string) => ({
				value: w,
				label: WINDOW_LABELS[w] ?? w
			})),
			allIsActive: true,
			clearValue: 'all'
		}
	]);

	function handleFilterChange(key: string, value: unknown) {
		const nextValue =
			key === 'window' && (value === '' || value === undefined || value === null) ? 'all' : value;
		goto(
			filterChangeHref(appPage.url, key, nextValue, {
				preserveAll: key === 'window',
				aliases: TASK_FILTER_ALIASES[key]
			}),
			{ reset: false }
		);
	}

	function handleClearFilters() {
		goto(clearFiltersHref(appPage.url, TASK_FILTER_KEYS, { window: 'all' }));
	}

	function handleSortChange(sort: TableSortState) {
		goto(sortChangeHref(appPage.url, sort), { reset: false });
	}

	function handlePageChange(nextPage: number) {
		goto(pageChangeHref(appPage.url, nextPage), { reset: false });
	}

	const pageCanonicalizer = createPageCanonicalizer();
	afterNavigate(() => {
		pageCanonicalizer.sync(appPage.url, tasks.state, tasks.page);
	});
	beforeNavigate(({ to }) => {
		pageCanonicalizer.onBeforeNavigate(to?.url ?? null);
	});
	$effect(() => {
		// Live refreshes and invalidations rerun loaders without afterNavigate.
		pageCanonicalizer.sync(appPage.url, tasks.state, tasks.page);
	});
	onDestroy(() => {
		pageCanonicalizer.cancel();
	});

	const columns = [
		{ key: 'operation', label: 'Task', sortable: true, sortKey: 'operation' },
		{ key: 'status', label: 'Status', sortable: true },
		{ key: 'resource', label: 'Resource', sortable: true, sortKey: 'resource_kind' },
		{ key: 'actor', label: 'Requested by', sortable: true },
		{ key: 'started', label: 'Started', sortable: true, sortKey: 'started_unix_ms' },
		{ key: 'duration', label: 'Duration', align: 'right' as const, sortable: true }
	];

	const rows = $derived(
		items.map((task) => {
			const statusMeta = getTaskStatusMeta(task.status);
			return {
				...task,
				status: { label: statusMeta.label, tone: statusMeta.tone, domain: 'task' as const, value: task.status },
				started:
					task.started_unix_ms !== null
						? new Date(task.started_unix_ms).toLocaleString('en-US', {
								month: 'short',
								day: 'numeric',
								hour: 'numeric',
								minute: '2-digit'
							})
						: 'Not recorded'
			};
		})
	);

	// The BFF serializes statuses capitalized ("Failed"); normalize
	// before comparing (review SF-1 — the raw 'failed' compare never
	// matched, so the rail never populated).
	const failedTasks = $derived(
		items.filter(t => normalizeTaskStatus(t.status) === 'failed').slice(0, 3)
	);
	const failedCount = $derived(
		items.filter(t => normalizeTaskStatus(t.status) === 'failed').length
	);
	const activeCount = $derived(
		items.filter(t => isActiveTaskStatus(t.status)).length
	);
	const awaitingCount = $derived(
		items.filter(t => normalizeTaskStatus(t.status) === 'awaiting-operator-input').length
	);
</script>

<div class="inventory-page">
	<PageHeaderWithAction page={page} />

	<div class="inventory-metrics">
		<CompactMetricCard label="Matching tasks" value={tasks.page.totalItems} color="neutral" />
		<CompactMetricCard label="Active (page)" value={activeCount} color="primary" />
		<CompactMetricCard
			label="Awaiting input (page)"
			value={awaitingCount}
			color={awaitingCount > 0 ? 'warning' : 'neutral'}
		/>
		<CompactMetricCard
			label="Failed (page)"
			value={failedCount}
			color={failedCount > 0 ? 'danger' : 'neutral'}
		/>
	</div>

	<div class="inventory-controls">
		<FilterBar
			{filters}
			activeFilters={tasks.filters.current}
			onFilterChange={handleFilterChange}
			onClearAll={handleClearFilters}
		/>
	</div>

	<main class="inventory-main">
		<section class="inventory-table-area">
			{#if tasks.state === 'error'}
				<ErrorState />
			{:else}
				{#if tasks.state === 'empty'}
					<EmptyInfrastructureState
						title="No tasks match these filters"
						description="Adjust your search criteria or time window."
						hint="Tasks are mutation operations. Events are audit records of what happened or was observed."
					/>
				{:else}
					<InventoryTable
						{columns}
						rows={rows}
						sort={tasks.sort}
						onSortChange={handleSortChange}
					>
						{#snippet cell({ column, row })}
							{#if column.key === 'operation'}
								<div class="op-cell">
									<a href={taskDetailHref(row.task_id)} class="op-name no-underline hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary" data-testid="task-row-link">{row.operation}</a>
									<a href={taskDetailHref(row.task_id)} class="op-id no-underline hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary" data-testid="task-row-id-link">{row.task_id}</a>
								</div>
							{:else if column.key === 'resource'}
								<ResourceLink kind={row.resource_kind} id={row.resource_id} name={row.resource_name} compact />
							{:else if column.key === 'actor'}
								<div class="actor-cell">
									<User size={10} />
									<span>{row.actor}</span>
								</div>
							{:else if column.key === 'duration'}
								<DurationLine
									startedMs={row.started_unix_ms ?? 0}
									finishedMs={row.finished_unix_ms ?? undefined}
								/>
							{:else if typeof (row as any)[column.key] === 'object' && (row as any)[column.key]?.tone}
								<StatusBadge
									label={(row as any)[column.key].label}
									tone={(row as any)[column.key].tone}
									domain="task"
									value={(row as any).status.value}
									domainLabelOverride={(row as any)[column.key].label}
								/>
							{:else}
								<span class="cell-text">{(row as any)[column.key]}</span>
							{/if}
						{/snippet}
					</InventoryTable>
				{/if}
				<div class="mt-2 rounded-[0.35rem] border border-(--shell-line) bg-(--shell-surface)">
					<InventoryPager pagination={tasks.page} onPageChange={handlePageChange} />
				</div>
			{/if}
		</section>

		<aside class="support-area">
			<TaskListSidebar {items} {failedTasks} {failedCount} />
		</aside>
	</main>
</div>

<style>
	.inventory-page {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.inventory-metrics {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
		gap: 0.75rem;
	}

	.inventory-controls {
		border-radius: 0.35rem;
		overflow: hidden;
	}

	.actor-cell {
		display: flex;
		align-items: center;
		gap: 0.35rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
</style>
