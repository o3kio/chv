<script lang="ts">
	import type { InstanceStatus } from '#lib/api/types.ts';
	import { Check, Square, TriangleAlert, Pause, CircleQuestionMark } from 'lucide-svelte';

	interface Props {
		status: InstanceStatus;
		showText?: boolean;
	}

	let { status, showText = true }: Props = $props();

	const config: Record<
		InstanceStatus,
		{ label: string; toneClass: string; dotClass: string; icon: typeof Check }
	> = {
		running: {
			label: 'RUNNING',
			toneClass: 'text-(--status-healthy-text)',
			dotClass: 'bg-success',
			icon: Check
		},
		stopped: {
			label: 'STOPPED',
			toneClass: 'text-(--status-unknown-text)',
			dotClass: 'bg-(--content-muted)',
			icon: Square
		},
		error: {
			label: 'ERROR',
			toneClass: 'text-(--status-failed-text)',
			dotClass: 'bg-danger',
			icon: TriangleAlert
		},
		paused: {
			label: 'PAUSED',
			toneClass: 'text-(--status-warning-text)',
			dotClass: 'bg-warning',
			icon: Pause
		},
		unknown: {
			label: 'UNKNOWN',
			toneClass: 'text-(--status-unknown-text)',
			dotClass: 'bg-(--content-muted)',
			icon: CircleQuestionMark
		}
	};

	const c = $derived(config[status] ?? config.unknown);
</script>

<span class="inline-flex items-center gap-1.5 text-(length:--chv-text-xs) font-medium {c.toneClass}" role="img" aria-label="Status: {c.label}" title={showText ? undefined : c.label}>
	<span class="status-shape {c.dotClass}" aria-hidden="true">
		<c.icon size={showText ? 10 : 12} strokeWidth={2.5} />
	</span>
	{#if showText}
		<span>{c.label}</span>
	{/if}
</span>

<style>
	.status-shape {
		display: inline-grid;
		place-items: center;
		width: 0.875rem;
		height: 0.875rem;
		border-radius: 3px;
		color: var(--content-surface);
		flex-shrink: 0;
	}
</style>
