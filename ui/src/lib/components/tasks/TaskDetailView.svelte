<script lang="ts">
	import { onDestroy } from 'svelte';
	import ResourceLink from '#lib/components/shell/ResourceLink.svelte';
	import StatusBadge from '#lib/components/shell/StatusBadge.svelte';
	import TaskRelatedEvents from './TaskRelatedEvents.svelte';
	import {
		canLinkTaskTarget,
		formatTaskDuration,
		formatTaskTimestamp,
		type TaskDetail
	} from '#lib/webui/task-detail.ts';
	import { getTaskFailureCause } from '#lib/webui/task-failure.ts';
	import { getTaskStatusMeta } from '#lib/webui/tasks.ts';

	interface Props {
		task: TaskDetail;
	}

	let { task }: Props = $props();
	let copyState = $state<'idle' | 'copied' | 'failed'>('idle');
	let copyTimer: ReturnType<typeof setTimeout> | null = null;
	onDestroy(() => {
		if (copyTimer) clearTimeout(copyTimer);
	});

	const statusMeta = $derived(getTaskStatusMeta(task.status));
	const failure = $derived(getTaskFailureCause(task));
	const active = $derived(
		statusMeta.key === 'queued' ||
			statusMeta.key === 'pending' ||
			statusMeta.key === 'accepted' ||
			statusMeta.key === 'running' ||
			statusMeta.key === 'awaiting-operator-input'
	);
	const diagnosticMessage = $derived(task.error_message ?? task.failure_summary ?? null);
	const summaryNote = $derived(
		task.failure_summary && task.failure_summary !== diagnosticMessage ? task.failure_summary : null
	);
	const diagnosticCode = $derived(failure?.code ?? task.error_code ?? null);
	const durationText = $derived.by(() => {
		if (task.finished_unix_ms !== null && task.finished_unix_ms !== undefined) {
			return formatTaskDuration(task.started_unix_ms, task.finished_unix_ms);
		}
		if (!active) return 'Not recorded';
		if (task.started_unix_ms === null || task.started_unix_ms === undefined) return 'Not recorded';
		return `${formatTaskDuration(task.started_unix_ms, null)} (in progress)`;
	});

	function isoTime(unixMs: number | null | undefined): string | undefined {
		if (unixMs === null || unixMs === undefined || !Number.isFinite(unixMs)) return undefined;
		return new Date(unixMs).toISOString();
	}

	async function copyDiagnostic() {
		if (!diagnosticMessage) return;
		let copied = false;
		try {
			if (navigator.clipboard?.writeText) {
				await navigator.clipboard.writeText(diagnosticMessage);
				copied = true;
			}
		} catch {
			copied = false;
		}
		if (!copied) {
			try {
				const textarea = document.createElement('textarea');
				textarea.value = diagnosticMessage;
				textarea.setAttribute('readonly', '');
				textarea.style.position = 'fixed';
				textarea.style.opacity = '0';
				document.body.appendChild(textarea);
				textarea.select();
				copied = document.execCommand('copy');
				textarea.remove();
			} catch {
				copied = false;
			}
		}
		copyState = copied ? 'copied' : 'failed';
		if (copyTimer) clearTimeout(copyTimer);
		copyTimer = setTimeout(() => (copyState = 'idle'), 2500);
	}
</script>

<div class="flex flex-col gap-4" data-testid="task-detail">
	<header class="flex flex-col gap-2">
		<a
			href="/tasks"
			class="self-start text-(length:--chv-text-xs) font-medium text-(--shell-text-muted) no-underline hover:text-(--shell-accent) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
		>
			← Back to tasks
		</a>
		<div class="flex flex-wrap items-center justify-between gap-2">
			<div class="min-w-0">
				<p class="m-0 text-(length:--chv-text-xs) font-bold uppercase tracking-[0.08em] text-(--shell-text-muted)">
					Task
				</p>
				<h1 class="m-0 break-all text-(length:--chv-text-lg) font-bold">
					<code data-testid="task-detail-id">{task.task_id}</code>
				</h1>
				{#if task.operation}
					<p class="mt-1 mb-0 text-(length:--chv-text-sm) text-(--shell-text-secondary)" data-testid="task-detail-operation">
						{task.operation}
					</p>
				{/if}
			</div>
			<span data-testid="task-detail-status" data-status={task.status}>
				<StatusBadge label={statusMeta.label} tone={statusMeta.tone} />
			</span>
		</div>
	</header>

	{#if active}
		<section
			class="rounded-sm border border-(--shell-line) bg-(--shell-surface) p-3"
			aria-label="Task progress"
			data-testid="task-detail-progress"
		>
			<div
				class="h-1.5 w-full overflow-hidden rounded-full bg-(--shell-line)"
				role="progressbar"
				aria-label={`Task ${task.task_id} is in progress`}
				aria-valuetext={statusMeta.label}
			>
				<span class="detail-progress block h-full w-1/3 rounded-full bg-(--shell-accent)"></span>
			</div>
			<p class="mt-2 mb-0 text-(length:--chv-text-xs) text-(--shell-text-muted)">
				Status: {statusMeta.label}. {statusMeta.detail}. This task does not report a completion percentage.
			</p>
		</section>
	{/if}

	<section
		class="rounded-sm border border-(--shell-line) bg-(--shell-surface) p-3"
		aria-labelledby="task-facts-heading"
		data-testid="task-detail-facts"
	>
		<h2 id="task-facts-heading" class="mt-0 mb-3 text-(length:--chv-text-sm) font-semibold">
			Task details
		</h2>
		<dl class="m-0 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
			<div class="min-w-0">
				<dt class="text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.06em] text-(--shell-text-muted)">Task ID</dt>
				<dd class="mt-0.5 mb-0 break-all font-mono text-(length:--chv-text-sm)">{task.task_id}</dd>
			</div>
			<div class="min-w-0">
				<dt class="text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.06em] text-(--shell-text-muted)">Operation</dt>
				<dd class="mt-0.5 mb-0 break-words text-(length:--chv-text-sm)" data-testid="task-detail-operation-value">{task.operation || 'Not recorded'}</dd>
			</div>
			<div class="min-w-0">
				<dt class="text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.06em] text-(--shell-text-muted)">Target</dt>
				<dd class="mt-0.5 mb-0 text-(length:--chv-text-sm)" data-testid="task-detail-target">
					{#if task.resource_id && canLinkTaskTarget(task.resource_kind, task.resource_id)}
						<ResourceLink kind={task.resource_kind} id={task.resource_id} name={task.resource_name} />
					{:else if task.resource_id}
						<span class="break-all">{task.resource_kind ? `${task.resource_kind}: ` : ''}{task.resource_name || task.resource_id}</span>
					{:else if task.resource_name}
						<span>{task.resource_name}</span>
					{:else}
						<span>Not recorded</span>
					{/if}
				</dd>
			</div>
			<div class="min-w-0">
				<dt class="text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.06em] text-(--shell-text-muted)">Requested by</dt>
				<dd class="mt-0.5 mb-0 break-words text-(length:--chv-text-sm)" data-testid="task-detail-actor">{task.actor || 'Not recorded'}</dd>
			</div>
			<div class="min-w-0">
				<dt class="text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.06em] text-(--shell-text-muted)">Started</dt>
				<dd class="mt-0.5 mb-0 text-(length:--chv-text-sm)" data-testid="task-detail-started">
					<time datetime={isoTime(task.started_unix_ms)} title={isoTime(task.started_unix_ms)}>
						{formatTaskTimestamp(task.started_unix_ms)}
					</time>
				</dd>
			</div>
			<div class="min-w-0">
				<dt class="text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.06em] text-(--shell-text-muted)">Finished</dt>
				<dd class="mt-0.5 mb-0 text-(length:--chv-text-sm)" data-testid="task-detail-finished">
					{#if task.finished_unix_ms !== null && task.finished_unix_ms !== undefined}
						<time datetime={isoTime(task.finished_unix_ms)} title={isoTime(task.finished_unix_ms)}>
							{formatTaskTimestamp(task.finished_unix_ms)}
						</time>
					{:else}
						<span>{active ? 'Not finished yet' : 'Not recorded'}</span>
					{/if}
				</dd>
			</div>
			<div class="min-w-0">
				<dt class="text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.06em] text-(--shell-text-muted)">Duration</dt>
				<dd class="mt-0.5 mb-0 font-mono text-(length:--chv-text-sm)" data-testid="task-detail-duration">{durationText}</dd>
			</div>
		</dl>
	</section>

	{#if diagnosticCode || diagnosticMessage || summaryNote}
		<section
			class="rounded-sm border border-(--shell-line) bg-(--shell-surface) p-3"
			aria-labelledby="task-diagnostic-heading"
			data-testid="task-detail-diagnostic"
		>
			<div class="mb-2 flex flex-wrap items-start justify-between gap-2">
				<h2 id="task-diagnostic-heading" class="m-0 text-(length:--chv-text-sm) font-semibold">
					Recorded diagnostic
				</h2>
				{#if diagnosticMessage}
					<button
						type="button"
						class="min-h-9 rounded-xs border border-(--shell-line) px-3 text-(length:--chv-text-xs) font-medium hover:border-primary focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
						onclick={copyDiagnostic}
						data-testid="copy-task-message"
					>
						{copyState === 'copied' ? 'Copied' : copyState === 'failed' ? 'Copy failed' : 'Copy message'}
					</button>
				{/if}
			</div>
			{#if diagnosticCode}
				<div class="mb-2 flex flex-wrap items-center gap-2">
					<span class="text-(length:--chv-text-xs) font-semibold uppercase tracking-[0.06em] text-(--shell-text-muted)">Recorded code</span>
					<code
						class="rounded-xs border border-(--status-failed-border) bg-(--status-failed-bg) px-2 py-0.5 text-(length:--chv-text-xs) font-semibold text-(--status-failed-text)"
						data-testid="task-detail-error-code"
					>
						{diagnosticCode}
					</code>
				</div>
			{/if}
			{#if summaryNote}
				<p class="mt-0 mb-2 select-text whitespace-pre-wrap break-words text-(length:--chv-text-sm) text-(--shell-text-secondary)" data-testid="task-detail-failure-summary">
					{summaryNote}
				</p>
			{/if}
			{#if diagnosticMessage}
				<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
				<pre
					class="diagnostic-message m-0 max-h-96 overflow-auto rounded-xs border border-(--shell-line) bg-(--shell-surface-muted) p-2 text-(length:--chv-text-xs) text-(--shell-text)"
					tabindex="0"
					aria-label="Complete task message"
					data-testid="task-detail-error-message">{diagnosticMessage}</pre>
			{/if}
		</section>
	{/if}

	{#if task.related_events.length > 0}
		<TaskRelatedEvents events={task.related_events} />
	{/if}
</div>

<style>
	@keyframes detail-progress-slide {
		0% {
			transform: translateX(-120%);
		}
		100% {
			transform: translateX(320%);
		}
	}

	.detail-progress {
		animation: detail-progress-slide 1.4s ease-in-out infinite;
	}

	.diagnostic-message {
		user-select: text;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}

	@media (prefers-reduced-motion: reduce) {
		.detail-progress {
			animation: none;
			transform: translateX(50%);
		}
	}
</style>
