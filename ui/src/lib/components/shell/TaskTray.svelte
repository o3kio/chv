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

	let started = false;

	onMount(() => {
		return () => {
			started = false;
			taskTray.stop();
		};
	});

	$effect(() => {
		if (started || taskStream.authExpired) return;
		// Wait for the live stream to open or fall back to polling so an
		// expired session's 401 never triggers task-list requests.
		if (taskStream.status === 'open' || taskStream.transport === 'polling') {
			started = true;
			taskTray.start();
		}
	});

	let toggleButton = $state<HTMLButtonElement | null>(null);

	function handleKeydown(event: KeyboardEvent) {
		if (event.key !== 'Escape' || taskTray.collapsed) return;
		event.preventDefault();
		event.stopPropagation();
		taskTray.setCollapsed(true);
		toggleButton?.focus();
	}

	const updateStatus = $derived(taskTray.updateLabel);

	const activeTasks = $derived(taskTray.active);
	const recentFailures = $derived(taskTray.recentFailures);
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<aside
	class="task-tray text-(--shell-text)"
	aria-label="Task tray"
	data-testid="task-tray"
	onkeydown={handleKeydown}
>
	<section
		id="task-tray-panel"
		hidden={taskTray.collapsed}
		class="task-tray-panel w-full overflow-y-auto bg-(--shell-surface)"
		aria-label="Task tray details"
		data-testid="task-tray-panel"
	>
		<header class="flex items-center justify-between gap-2 border-b border-(--shell-line) bg-(--shell-surface-muted) px-2 py-1">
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
					class="task-tray-refresh inline-flex min-h-8 items-center gap-1 rounded-xs border border-(--shell-line) px-2 text-(length:--chv-text-xs) font-medium hover:border-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
					onclick={() => taskTray.refresh()}
					disabled={taskTray.updateState === 'refreshing'}
					data-testid="task-tray-refresh"
				>
					<RefreshCw size={12} aria-hidden="true" class={taskTray.updateState === 'refreshing' ? 'animate-spin' : ''} />
					Refresh
				</button>
			</header>

			<div class="flex flex-col gap-2 p-2">
				<section aria-labelledby="task-tray-active-heading">
					<div class="mb-1.5 flex items-center justify-between gap-2">
						<h3 id="task-tray-active-heading" class="m-0 text-(length:--chv-text-xs) font-semibold text-(--shell-text-muted)">
							Active tasks
						</h3>
						<span class="text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="task-tray-active-total">
							{taskTray.activeCount}
						</span>
					</div>
					{#if activeTasks.length === 0}
						<p class="m-0 text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="task-tray-active-empty">
							No active tasks.
						</p>
					{:else}
						<ul class="m-0 flex list-none flex-col gap-2 p-0">
							{#each activeTasks as task (task.task_id)}
								{@const meta = getTaskStatusMeta(task.status)}
								<li
									class="rounded-xs border border-(--shell-line) bg-(--shell-surface-muted) p-1.5"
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
												{task.operation || 'Task'}
											</span>
											<code class="block truncate text-(length:--chv-text-xs) text-(--shell-text-muted)">{task.task_id}</code>
										</a>
							<StatusBadge label={meta.label} tone={meta.tone} domain="task" value={task.status} domainLabelOverride={meta.label} />
									</div>
									<div
										class="mt-1.5 h-1 w-full overflow-hidden rounded-full bg-(--shell-line)"
										role="progressbar"
										aria-label={`Task ${task.task_id} progress`}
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
								Showing {activeTasks.length} of {taskTray.activeCount} active tasks. Open Tasks for the full history.
							</p>
						{/if}
					{/if}
				</section>

				<section aria-labelledby="task-tray-failures-heading">
					<div class="mb-1.5 flex items-center justify-between gap-2">
						<h3 id="task-tray-failures-heading" class="m-0 flex items-center gap-1 text-(length:--chv-text-xs) font-semibold text-(--shell-text-muted)">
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
									class="rounded-xs border border-(--shell-line) bg-(--shell-surface-muted) p-1.5"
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
												{task.operation || 'Task'}
											</span>
											<code class="block truncate text-(length:--chv-text-xs) text-(--shell-text-muted)">{task.task_id}</code>
										</a>
							<StatusBadge label={meta.label} tone={meta.tone} domain="task" value={task.status} domainLabelOverride={meta.label} />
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

	<div class="task-tray-toggle-row flex max-w-full items-center">
		<button
			bind:this={toggleButton}
			type="button"
			class="task-tray-toggle inline-flex min-h-8 w-full items-center gap-1.5 px-2 text-(length:--chv-text-xs) font-medium hover:bg-(--shell-surface-muted) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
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
						: 'bg-(--status-healthy-text)'}"
				title={updateStatus}
				aria-hidden="true"
				data-testid="task-tray-update-status"
			></span>
			<span class="sr-only" data-testid="task-tray-update-status-text">{updateStatus}</span>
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
	.task-tray { flex: none; min-width: 0; border-top: 1px solid var(--shell-line); background: var(--shell-surface); }
	.task-tray-panel { max-height: min(28vh, 15rem); border-bottom: 1px solid var(--shell-line); }
	.task-tray-toggle-row { min-height: 2rem; }
	.task-tray-toggle-row button { color: var(--shell-text); }
	@media (pointer: coarse) {
		.task-tray-refresh, .task-tray-toggle { min-height: var(--control-height-comfortable); min-width: var(--control-height-comfortable); }
	}
	.task-tray-panel[hidden] { display: none; }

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
