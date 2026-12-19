<script lang="ts">
	import {
		formatTaskTimestamp,
		paginateRelatedEvents,
		type TaskRelatedEvent
	} from '#lib/webui/task-detail.ts';

	interface Props {
		events: TaskRelatedEvent[];
	}

	let { events }: Props = $props();
	let page = $state(1);

	const paged = $derived(paginateRelatedEvents(events, page));

	function previousPage() {
		page = Math.max(1, paged.page - 1);
	}

	function nextPage() {
		page = Math.min(paged.totalPages, paged.page + 1);
	}
</script>

<section
	class="rounded-sm border border-(--shell-line) bg-(--shell-surface) p-3"
	aria-labelledby="task-related-events-heading"
	data-testid="task-related-events"
>
	<div class="mb-2 flex flex-wrap items-center justify-between gap-2">
		<h2 id="task-related-events-heading" class="m-0 text-(length:--chv-text-sm) font-semibold">
			Related events
		</h2>
		<span class="text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="task-related-events-page">
			Page {paged.page} of {paged.totalPages} · {paged.total} event{paged.total === 1 ? '' : 's'}
		</span>
	</div>

	{#if paged.items.length === 0}
		<p class="m-0 text-(length:--chv-text-sm) text-(--shell-text-muted)">
			No related events were supplied with this task.
		</p>
	{:else}
		<ol class="m-0 flex list-none flex-col gap-2 p-0">
			{#each paged.items as event, index (event.event_id || `${paged.page}-${index}`)}
				<li
					class="rounded-xs border border-(--shell-line) bg-(--shell-surface-muted) p-2"
					data-testid="task-related-event"
				>
					<div class="flex flex-wrap items-center gap-2 text-(length:--chv-text-xs) text-(--shell-text-muted)">
						<time
							datetime={event.occurred_at ?? undefined}
							title={event.occurred_at ?? undefined}
						>
							{formatTaskTimestamp(event.occurred_unix_ms)}
						</time>
						<span class="font-semibold uppercase tracking-[0.06em]">{event.severity}</span>
						<span>{event.type}</span>
						{#if event.event_id}
							<code>{event.event_id}</code>
						{/if}
					</div>
					{#if event.message}
						<p class="mt-1 mb-0 select-text whitespace-pre-wrap break-words text-(length:--chv-text-sm) text-(--shell-text)">
							{event.message}
						</p>
					{/if}
				</li>
			{/each}
		</ol>

		{#if paged.totalPages > 1}
			<nav class="mt-3 flex items-center justify-between gap-2" aria-label="Related events pagination">
				<button
					type="button"
					class="min-h-9 rounded-xs border border-(--shell-line) px-3 text-(length:--chv-text-xs) font-medium hover:border-primary disabled:cursor-not-allowed disabled:opacity-50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
					onclick={previousPage}
					disabled={!paged.hasPrevious}
					data-testid="task-related-events-previous"
				>
					Previous
				</button>
				<button
					type="button"
					class="min-h-9 rounded-xs border border-(--shell-line) px-3 text-(length:--chv-text-xs) font-medium hover:border-primary disabled:cursor-not-allowed disabled:opacity-50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
					onclick={nextPage}
					disabled={!paged.hasNext}
					data-testid="task-related-events-next"
				>
					Next
				</button>
			</nav>
		{/if}
	{/if}
</section>
