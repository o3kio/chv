<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { getTaskFailureCause } from '#lib/webui/task-failure.ts';
	import { taskDetailHref } from '#lib/webui/tasks.ts';
	import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
	import type { TaskListItem } from '#lib/bff/types.ts';
	import { History, ShieldAlert } from 'lucide-svelte';

	interface Props {
		items: TaskListItem[];
		failedTasks: TaskListItem[];
		failedCount: number;
	}

	let { items, failedTasks, failedCount }: Props = $props();
</script>

<SectionCard title="Task summary" icon={History}>
	<p class="empty-hint">Tasks are mutation operations; Events are audit records of what happened or was observed.</p>
	<div class="audit-summary">
		<div class="summary-row">
			<span>Tasks on this page</span>
			<span>{items.length}</span>
		</div>
		<div class="summary-row">
			<span>Failed on this page</span>
			<span>{failedCount}</span>
		</div>
	</div>
</SectionCard>

<SectionCard title="Failed tasks" icon={ShieldAlert} badgeLabel={String(failedTasks.length)}>
	{#if failedTasks.length === 0}
		<p class="empty-hint">No failed tasks on this page.</p>
	{:else}
		<ul class="attention-list">
			{#each failedTasks as task (task.task_id)}
				{@const rawFailure = getTaskFailureCause(task)}
				{@const failure = rawFailure
					? {
							code: sanitizeDiagnosticText(rawFailure.code),
							message: sanitizeDiagnosticText(rawFailure.message)
						}
					: null}
				<li>
					<div class="attention-card">
						<div class="attention-card__main">
							<a href={taskDetailHref(task.task_id)} class="res-name no-underline hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary" data-testid="failed-task-link">{task.operation}</a>
							<span class="res-issue">
								{#if failure?.code}
									<!-- #502: the journaled terminal-failure code, as a
										label beside the sibling status chips. -->
									<span class="failure-code" data-testid="task-failure-code">{failure.code}</span>
								{/if}
								Task: {task.task_id}
							</span>
							{#if failure?.message}
								<!-- #502: the agents' verbatim refusal text — rendered
									as-is, it IS the diagnostic. -->
								<span class="failure-message" data-testid="task-failure-message" title={failure.message}>{failure.message}</span>
							{/if}
						</div>
					</div>
				</li>
			{/each}
		</ul>
	{/if}
</SectionCard>

<style>
	/* #502: the surfaced terminal-failure cause in the Failed
	   Operations rail — the code as a small label, the refusal text
	   verbatim, clamped to keep one row per failure. */
	.failure-code {
		display: inline-block;
		margin-right: 0.35rem;
		padding: 0.05rem 0.35rem;
		border: 1px solid var(--status-failed-border);
		border-radius: 9999px;
		background: var(--status-failed-bg);
		color: var(--status-failed-text);
		font-size: var(--chv-text-xs);
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		white-space: nowrap;
	}

	.failure-message {
		display: block;
		margin-top: 0.25rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
</style>
