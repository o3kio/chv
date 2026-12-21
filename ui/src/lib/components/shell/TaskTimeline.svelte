<script lang="ts">
	import StatusBadge from './StatusBadge.svelte';
	import type { ShellTone } from '#lib/shell/app-shell.ts';
	import { getTaskFailureCause } from '#lib/webui/task-failure.ts';
	import { sanitizeDiagnosticText } from '#lib/webui/task-detail.ts';
	import { getTaskStatusMeta, taskDetailHref } from '#lib/webui/tasks.ts';
	import { ExternalLink } from 'lucide-svelte';

	interface Task {
		task_id: string;
		summary: string;
		status: string;
		operation: string;
		started_at?: string;
		tone: ShellTone;
		/** #502: the journaled terminal-failure cause — null until a failure records it. */
		error_code?: string | null;
		error_message?: string | null;
	}

	interface Props {
		tasks: Task[];
		emptyText?: string;
	}

	let { tasks, emptyText }: Props = $props();
</script>

<div class="flex flex-col gap-2">
	{#if tasks.length === 0}
		<p class="text-(length:--chv-text-xs) text-(--shell-text-muted) py-2 text-center">{emptyText ?? 'No recent tasks recorded for this resource.'}</p>
	{:else}
		{#each tasks as task (task.task_id)}
			{@const statusMeta = getTaskStatusMeta(task.status)}
			{@const rawFailure = getTaskFailureCause(task)}
			{@const failure = rawFailure
				? {
						code: sanitizeDiagnosticText(rawFailure.code),
						message: sanitizeDiagnosticText(rawFailure.message)
					}
				: null}
			<div class="flex justify-between items-center p-2 bg-(--shell-surface-muted) border border-(--shell-line) rounded-sm gap-4">
				<div class="flex flex-col gap-[0.15rem] min-w-0 flex-1">
					<div class="flex items-center gap-2 justify-between">
						<span class="font-semibold text-(length:--chv-text-sm) text-(--shell-text) whitespace-nowrap overflow-hidden text-ellipsis">{task.summary}</span>
						<StatusBadge label={statusMeta.label} tone={statusMeta.tone} domain="task" value={task.status} domainLabelOverride={statusMeta.label} />
					</div>
					<div class="flex items-center gap-[0.35rem] text-(length:--chv-text-xs) text-(--shell-text-muted)">
						<span>{task.operation}</span>
						{#if task.started_at}
							<span class="opacity-50">·</span>
							<span>{task.started_at}</span>
						{/if}
					</div>
					{#if failure}
						<!-- #502: the recorded terminal-failure cause, rendered as-is —
						     the code as a chip beside the status badge's vocabulary,
						     the refusal text verbatim (it IS the diagnostic). Absent
						     fields stay absent; nothing is fabricated. -->
						<div class="flex flex-col gap-[0.15rem] pt-1 mt-1 border-t border-(--shell-line)" data-testid="task-failure-cause">
							{#if failure.code}
								<StatusBadge label={failure.code} tone="failed" />
							{/if}
							{#if failure.message}
								<p class="text-(length:--chv-text-xs) text-(--shell-text-muted) whitespace-pre-wrap wrap-break-word m-0">{failure.message}</p>
							{/if}
						</div>
					{/if}
				</div>
				<a
					href={taskDetailHref(task.task_id)}
					class="task-timeline-link text-(--shell-text-muted) transition-colors duration-150 ease-in-out flex min-h-6 min-w-6 items-center justify-center p-1 hover:text-(--shell-accent) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
					title="View detail"
					aria-label={`View task ${task.task_id}`}
					data-testid="task-timeline-link"
				>
					<ExternalLink size={14} />
				</a>
			</div>
		{/each}
	{/if}
</div>

<style>
	@media (pointer: coarse) {
		.task-timeline-link {
			min-width: var(--control-height-comfortable);
			min-height: var(--control-height-comfortable);
		}
	}
</style>
