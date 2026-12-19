<script lang="ts">
	import { onMount } from 'svelte';
	import { Activity, AlertTriangle, ChevronDown, ChevronUp, RefreshCw } from 'lucide-svelte';
	import ResourceLink from './ResourceLink.svelte';
	import StatusBadge from './StatusBadge.svelte';
	import { taskStream } from '#lib/stores/task-stream.svelte.ts';
	import { taskTray } from '#lib/stores/task-tray.svelte.ts';
	import { canLinkTaskTarget } from '#lib/webui/task-detail.ts';
	import { getTaskFailureCause } from '#lib/webui/task-failure.ts';
	import { getTaskStatusMeta, taskDetailHref } from '#lib/webui/tasks.ts';

	onMount(() => {
		taskTray.start();
		return () => taskTray.stop();
	});

	let toggleButton = $state<HTMLButtonElement | null>(null);

	function handleKeydown(event: KeyboardEvent) {
		if (event.key !== 'Escape' || taskTray.collapsed) return;
		event.preventDefault();
		event.stopPropagation();
		taskTray.setCollapsed(true);
		toggleButton?.focus();
	}

	function formatClock(unixMs: number | null): string {
		if (!unixMs) return 'Not refreshed yet';
		return `Updated ${new Date(unixMs).toLocaleTimeString('en-US', {
			hour: '2-digit',
			minute: '2-digit',
			second: '2-digit'
		})}`;
	}

	const updateStatus = $derived.by(() => {
		const streamLabel =
			taskStream.status === 'open'
				? 'Live updates connected'
				: taskStream.status === 'error'
					? 'Updates reconnecting'
					: taskStream.status === 'connecting'
						? 'Connecting updates'
						: 'Polling updates';
		if (taskTray.updateState === 'refreshing') return `Refreshing tasks · ${streamLabel}`;
		if (taskTray.updateState === 'error') return `Refresh unavailable · ${streamLabel}`;
		return `${formatClock(taskTray.lastUpdatedMs)} · ${streamLabel}`;
	});

	const activeTasks = $derived(taskTray.active);
	const recentFailures = $derived(taskTray.recentFailures);
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<aside
	class="pointer-events-none fixed bottom-3 right-3 z-30 flex max-w-[calc(100vw-1.5rem)] flex-col items-end gap-2 text-(--shell-text) max-[640px]:right-2 max-[640px]:bottom-2"
	aria-label="Task tray"
	data-testid="task-tray"
	onkeydown={handleKeydown}
>
	{#if !taskTray.collapsed}
		<section
			id="task-tray-panel"
			class="pointer-events-auto w-[min(22rem,calc(100vw-1.5rem))] max-h-[min(60vh,32rem)] overflow-y-auto rounded-sm border border-(--shell-line) bg-(--shell-surface) shadow-lg"
			aria-label="Task tray details"
			data-testid="task-tray-panel"
		>
			<header class="flex items-center justify-between gap-2 border-b border-(--shell-line) bg-(--shell-surface-muted) px-3 py-2">
				<div class="flex items-center gap-2 min-w-0">
					<Activity size={14} aria-hidden="true" class="shrink-0 text-(--shell-text-muted)" />
					<div class="min-w-0">
						<h2 class="m-0 text-(length:--chv-text-sm) font-semibold">Task tray</h2>
						<p class="m-0 truncate text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="task-tray-panel-update-status">
							{updateStatus}
						</p>
					</div>
				</div>
				<button
					type="button"
					class="inline-flex min-h-9 items-center gap-1 rounded-xs border border-(--shell-line) px-2 text-(length:--chv-text-xs) font-medium hover:border-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
					onclick={() => taskTray.refresh()}
					disabled={taskTray.updateState === 'refreshing'}
					data-testid="task-tray-refresh"
				>
					<RefreshCw size={12} aria-hidden="true" class={taskTray.updateState === 'refreshing' ? 'animate-spin' : ''} />
					Refresh
				</button>
			</header>

			<div class="flex flex-col gap-3 p-3">
				<section aria-labelledby="task-tray-active-heading">
					<div class="mb-1.5 flex items-center justify-between gap-2">
						<h3 id="task-tray-active-heading" class="m-0 text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.08em] text-(--shell-text-muted)">
							Active operations
						</h3>
						<span class="text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="task-tray-active-total">
							{taskTray.activeCount}
						</span>
					</div>
					{#if activeTasks.length === 0}
						<p class="m-0 text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="task-tray-active-empty">
							No active operations.
						</p>
					{:else}
						<ul class="m-0 flex list-none flex-col gap-2 p-0">
							{#each activeTasks as task (task.task_id)}
								{@const meta = getTaskStatusMeta(task.status)}
								<li
									class="rounded-xs border border-(--shell-line) bg-(--shell-surface-muted) p-2"
									data-testid="task-tray-active-item"
									data-task-id={task.task_id}
								>
									<div class="flex items-start justify-between gap-2">
										<a
											href={taskDetailHref(task.task_id)}
											class="min-w-0 no-underline hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
											data-testid="task-tray-task-link"
										>
											<span class="block truncate text-(length:--chv-text-sm) font-semibold text-(--shell-text)">
												{task.operation || 'Operation'}
											</span>
											<code class="block truncate text-(length:--chv-text-xs) text-(--shell-text-muted)">{task.task_id}</code>
										</a>
										<StatusBadge label={meta.label} tone={meta.tone} />
									</div>
									<div
										class="mt-1.5 h-1 w-full overflow-hidden rounded-full bg-(--shell-line)"
										role="progressbar"
										aria-label={`Task ${task.task_id} is in progress`}
										aria-valuetext={meta.label}
										data-testid="task-tray-indeterminate"
									>
										<span class="tray-progress block h-full w-1/3 rounded-full bg-(--shell-accent)"></span>
									</div>
									<div class="mt-2 flex items-center justify-between gap-2 text-(length:--chv-text-xs) text-(--shell-text-muted)">
										{#if task.resource_id}
											{#if canLinkTaskTarget(task.resource_kind, task.resource_id)}
												<ResourceLink kind={task.resource_kind} id={task.resource_id} name={task.resource_name} compact />
											{:else}
												<span class="truncate">{task.resource_kind} {task.resource_id}</span>
											{/if}
										{:else}
											<span>No target recorded</span>
										{/if}
									</div>
								</li>
							{/each}
						</ul>
						{#if taskTray.activeCount > activeTasks.length}
							<p class="mt-1.5 mb-0 text-(length:--chv-text-xs) text-(--shell-text-muted)">
								Showing {activeTasks.length} of {taskTray.activeCount} active operations. Open Tasks for the full history.
							</p>
						{/if}
					{/if}
				</section>

				<section aria-labelledby="task-tray-failures-heading">
					<div class="mb-1.5 flex items-center justify-between gap-2">
						<h3 id="task-tray-failures-heading" class="m-0 flex items-center gap-1 text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.08em] text-(--shell-text-muted)">
							<AlertTriangle size={12} aria-hidden="true" />
							Recent failures
						</h3>
						<span class="text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="task-tray-failure-total">
							{taskTray.failureCount}
						</span>
					</div>
					{#if recentFailures.length === 0}
						<p class="m-0 text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="task-tray-failures-empty">
							No recent failures.
						</p>
					{:else}
						<ul class="m-0 flex list-none flex-col gap-2 p-0">
							{#each recentFailures as task (task.task_id)}
								{@const failure = getTaskFailureCause(task)}
								{@const meta = getTaskStatusMeta(task.status)}
								<li
									class="rounded-xs border border-(--shell-line) bg-(--shell-surface-muted) p-2"
									data-testid="task-tray-failure-item"
									data-task-id={task.task_id}
								>
									<div class="flex items-start justify-between gap-2">
										<a
											href={taskDetailHref(task.task_id)}
											class="min-w-0 no-underline hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
											data-testid="task-tray-task-link"
										>
											<span class="block truncate text-(length:--chv-text-sm) font-semibold text-(--shell-text)">
												{task.operation || 'Operation'}
											</span>
											<code class="block truncate text-(length:--chv-text-xs) text-(--shell-text-muted)">{task.task_id}</code>
										</a>
										<StatusBadge label={meta.label} tone={meta.tone} />
									</div>
									{#if failure?.code || failure?.message}
										<div class="mt-1.5 flex flex-col gap-1" data-testid="task-tray-failure-cause">
											{#if failure.code}
												<code class="text-(length:--chv-text-xs) text-(--status-failed-text)">{failure.code}</code>
											{/if}
											{#if failure.message}
												<p class="m-0 line-clamp-2 whitespace-pre-wrap break-words text-(length:--chv-text-xs) text-(--shell-text-muted)">
													{failure.message}
												</p>
											{/if}
										</div>
									{/if}
									{#if task.resource_id}
										<div class="mt-1.5 flex items-center gap-2 text-(length:--chv-text-xs) text-(--shell-text-muted)">
											{#if canLinkTaskTarget(task.resource_kind, task.resource_id)}
												<ResourceLink kind={task.resource_kind} id={task.resource_id} name={task.resource_name} compact />
											{:else}
												<span class="truncate">{task.resource_kind} {task.resource_id}</span>
											{/if}
										</div>
									{/if}
								</li>
							{/each}
						</ul>
						{#if taskTray.failureCount > recentFailures.length}
							<p class="mt-1.5 mb-0 text-(length:--chv-text-xs) text-(--shell-text-muted)">
								Showing {recentFailures.length} of {taskTray.failureCount} recent failures.
							</p>
						{/if}
					{/if}
				</section>

				<a
					href="/tasks"
					class="text-(length:--chv-text-xs) font-medium text-(--shell-accent) hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
				>
					View all tasks
				</a>
			</div>
		</section>
	{/if}

	<div class="pointer-events-auto flex max-w-full items-center gap-2 rounded-sm border border-(--shell-line) bg-(--shell-surface) px-2 py-1 shadow-md">
		<button
			bind:this={toggleButton}
			type="button"
			class="inline-flex min-h-9 items-center gap-1.5 rounded-xs px-2 text-(length:--chv-text-sm) font-medium hover:bg-(--shell-surface-muted) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
			aria-expanded={!taskTray.collapsed}
			aria-controls="task-tray-panel"
			title={updateStatus}
			onclick={() => taskTray.toggle()}
			data-testid="task-tray-toggle"
		>
			<Activity size={14} aria-hidden="true" class="text-(--shell-text-muted)" />
			<span
				class="h-2 w-2 shrink-0 rounded-full {taskTray.updateState === 'error'
					? 'bg-(--status-failed-text)'
					: taskTray.updateState === 'refreshing'
						? 'animate-pulse bg-(--shell-accent)'
						: 'bg-(--status-succeeded-text)'}"
				title={updateStatus}
				aria-hidden="true"
				data-testid="task-tray-update-status"
			></span>
			<span>Task tray</span>
			{#if taskTray.activeCount > 0}
				<span class="rounded-full bg-(--status-warning-bg) px-1.5 py-0.5 text-(length:--chv-text-xs) font-semibold text-(--status-warning-text)" data-testid="task-tray-active-count">
					{taskTray.activeCount} active
				</span>
			{/if}
			{#if taskTray.failureCount > 0}
				<span class="rounded-full bg-(--status-failed-bg) px-1.5 py-0.5 text-(length:--chv-text-xs) font-semibold text-(--status-failed-text)" data-testid="task-tray-failure-count">
					{taskTray.failureCount} failed
				</span>
			{/if}
			{#if taskTray.collapsed}
				<ChevronUp size={14} aria-hidden="true" />
			{:else}
				<ChevronDown size={14} aria-hidden="true" />
			{/if}
		</button>
	</div>
</aside>

<style>
	@keyframes tray-progress-slide {
		0% {
			transform: translateX(-120%);
		}
		100% {
			transform: translateX(320%);
		}
	}

	.tray-progress {
		animation: tray-progress-slide 1.4s ease-in-out infinite;
	}

	@media (prefers-reduced-motion: reduce) {
		.tray-progress {
			animation: none;
			transform: translateX(50%);
		}
	}
</style>
