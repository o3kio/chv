<script lang="ts">
	import type { PageDefinition } from '#lib/shell/app-shell.ts';

	interface Props {
		page: PageDefinition;
		actions?: import('svelte').Snippet;
	}

	let { page, actions }: Props = $props();
</script>

<header class="grid gap-2">
	<div class="flex items-center gap-2.5 max-[720px]:items-start">
		<div class="grid place-items-center w-7 h-7 rounded-lg border border-(--shell-line) bg-(--shell-surface) text-(--shell-accent) shrink-0" aria-hidden="true">
			<page.icon size={17}></page.icon>
		</div>
		<div class="min-w-0">
			<div class="text-(length:--chv-text-xs) font-semibold tracking-[0.12em] uppercase text-(--shell-text-muted)">{page.eyebrow}</div>
			<h1 class="mt-[0.15rem] text-(length:--chv-text-3xl) leading-[1.05] text-(--shell-text)">{page.title}</h1>
		</div>
		{#if actions}
			<div class="flex ml-auto gap-2 items-center">
				{@render actions()}
			</div>
		{/if}
	</div>

	<div class="flex flex-wrap items-center justify-between gap-x-5 gap-y-1">
		<p class="max-w-3xl text-(length:--chv-text-sm) leading-snug text-(--shell-text-secondary)">{page.description}</p>
	</div>
</header>
