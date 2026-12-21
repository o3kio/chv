<script lang="ts">
	import type { PageDefinition } from '#lib/shell/app-shell.ts';

	interface Props {
		page: PageDefinition;
		actions?: import('svelte').Snippet;
	}

	let { page, actions }: Props = $props();
</script>

<header class="grid gap-1.5">
	<div class="flex items-center gap-2 max-[720px]:items-start">
		<div class="grid place-items-center w-7 h-7 rounded-sm border border-(--shell-line) bg-(--shell-surface) text-(--shell-accent) shrink-0" aria-hidden="true">
			<page.icon size={15}></page.icon>
		</div>
		<div class="min-w-0">
			<div class="text-(length:--chv-text-xs) font-medium text-(--shell-text-muted)">{page.eyebrow}</div>
			<h1 class="mt-0.5 text-(length:--chv-text-2xl) font-semibold leading-tight text-(--shell-text)">{page.title}</h1>
		</div>
		{#if actions}
			<div class="flex ml-auto gap-1.5 items-center">
				{@render actions()}
			</div>
		{/if}
	</div>

	<div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-1">
		<p class="max-w-3xl text-(length:--chv-text-sm) leading-snug text-(--shell-text-secondary)">{page.description}</p>
	</div>
</header>
