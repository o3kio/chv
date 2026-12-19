<script lang="ts">
	import TaskDetailView from '#lib/components/tasks/TaskDetailView.svelte';
	import type { PageData } from './$types';

	let { data }: { data: PageData } = $props();

	function retry() {
		window.location.reload();
	}
</script>

<svelte:head>
	<title>{data.state === 'ready' && data.task ? `Task ${data.task.task_id}` : 'Task'} · CellHV</title>
</svelte:head>

<div class="flex flex-col gap-3" data-testid="task-detail-page" data-state={data.state}>
	{#if data.state === 'ready' && data.task}
		<TaskDetailView task={data.task} />
	{:else}
		<a
			href="/tasks"
			class="self-start text-(length:--chv-text-xs) font-medium text-(--shell-text-muted) no-underline hover:text-(--shell-accent) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
		>
			← Back to tasks
		</a>
		<section
			class="max-w-2xl rounded-sm border border-(--shell-line) bg-(--shell-surface) p-4"
			role="alert"
			data-testid={`task-detail-${data.state}`}
		>
			<p class="mt-0 mb-1 text-(length:--chv-text-xs) font-bold uppercase tracking-[0.08em] text-(--shell-text-muted)">
				Task {data.taskId || 'unknown'}
			</p>
			<h1 class="mt-0 mb-2 text-(length:--chv-text-lg) font-bold">{data.title}</h1>
			<p class="mt-0 mb-3 text-(length:--chv-text-sm) text-(--shell-text-secondary)">
				{data.description}
			</p>
			<div class="flex flex-wrap items-center gap-2">
				{#if data.state === 'unavailable'}
					<button
						type="button"
						class="min-h-9 rounded-xs border border-(--shell-line) px-3 text-(length:--chv-text-sm) font-medium hover:border-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
						onclick={retry}
						data-testid="task-detail-retry"
					>
						Retry loading details
					</button>
				{/if}
				<a
					href="/tasks"
					class="inline-flex min-h-9 items-center rounded-xs px-2 text-(length:--chv-text-sm) font-medium text-(--shell-accent) hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
				>
					Browse tasks
				</a>
			</div>
		</section>
	{/if}
</div>
