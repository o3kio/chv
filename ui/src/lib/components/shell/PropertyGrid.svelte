<script lang="ts">
	import CopyableId from './CopyableId.svelte';

	interface Property {
		label: string;
		value: string | number;
		subtext?: string;
		tone?: 'healthy' | 'warning' | 'degraded' | 'failed' | 'neutral';
		href?: string;
		copyLabel?: string;
		copyValue?: string;
	}

	interface Props {
		title?: string;
		properties: Property[];
		columns?: number;
	}

	let { title, properties, columns = 2 }: Props = $props();

	const toneClasses: Record<string, string> = {
		healthy: 'text-success',
		warning: 'text-(--color-warning-dark)',
		degraded: 'text-danger',
		failed: 'text-danger',
		neutral: ''
	};
</script>

<section class="flex flex-col gap-3">
	{#if title}<h3 class="text-(length:--chv-text-xs) font-bold uppercase tracking-wider text-(--shell-text-muted) border-b border-(--shell-line) pb-1 m-0">{title}</h3>{/if}

	<div class="grid gap-4 max-[600px]:grid-cols-1!" style="grid-template-columns: repeat({columns}, 1fr);">
		{#each properties as prop}
			<div class="flex flex-col gap-[0.15rem] min-w-0">
				<span class="text-(length:--chv-text-xs) text-(--shell-text-muted) font-medium">{prop.label}</span>
				<div class="flex flex-col gap-[0.15rem] min-w-0">
					<div class="flex flex-wrap items-center gap-1 min-w-0">
						{#if prop.href}
							<a
								href={prop.href}
								class="property-link text-(length:--chv-text-sm) font-semibold text-(--shell-text) underline decoration-(--shell-line) underline-offset-2 hover:decoration-(--shell-accent)"
							>
								{prop.value}
							</a>
						{:else}
							<span class="property-value text-(length:--chv-text-sm) font-semibold text-(--shell-text) {toneClasses[prop.tone ?? 'neutral']}">
								{prop.value}
							</span>
						{/if}
						{#if prop.copyLabel}
							<CopyableId
								value={prop.copyValue ?? String(prop.value)}
								label={prop.copyLabel}
								showValue={false}
							/>
						{/if}
					</div>
					{#if prop.subtext}
						<span class="text-(length:--chv-text-xs) text-(--shell-text-muted)">{prop.subtext}</span>
					{/if}
				</div>
			</div>
		{/each}
	</div>
</section>

<style>
	.property-value,
	.property-link {
		overflow-wrap: anywhere;
	}

	.property-link:focus-visible {
		outline: 2px solid var(--shell-accent);
		outline-offset: 2px;
		border-radius: var(--radius-xs);
	}

	@media (pointer: coarse) {
		.property-link {
			display: inline-flex;
			align-items: center;
			min-width: var(--control-height-comfortable);
			min-height: var(--control-height-comfortable);
		}
	}
</style>
