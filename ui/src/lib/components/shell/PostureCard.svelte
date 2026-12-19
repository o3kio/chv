<script lang="ts">
	import { ShieldCheck, AlertTriangle } from 'lucide-svelte';

	interface ObservationSummary {
		level: string;
		stale: boolean;
		label: string;
		ageSeconds: number | null;
	}

	interface Props {
		status: string;
		actual_state?: string;
		observation?: ObservationSummary | null;
	}

	let { status, actual_state, observation }: Props = $props();

	const isStale = $derived(Boolean(observation?.stale));
	const isAging = $derived(!isStale && observation?.level === 'aging');
	const isHealthy = $derived(
		!isStale && !isAging && (status === 'online' || actual_state === 'running')
	);
	const isUnknown = $derived.by(() => {
		const value = (status || actual_state || '').trim().toLowerCase();
		return value === '' || value === 'unknown' || value === 'not observed';
	});
	const statusLabel = $derived.by(() => {
		const base = (status || actual_state || 'unknown').toUpperCase();
		return isStale ? `${base} · STALE` : base;
	});
	const observationNote = $derived.by(() => {
		if (isStale) {
			return `Stale observation${observation?.label ? `: ${observation.label}` : ''}. Status is not confirmed while the observation is stale.`;
		}
		if (isAging) {
			return `Observation is aging${observation?.label ? `: ${observation.label}` : ''}. Status is not confirmed until a fresh observation arrives.`;
		}
		if (isUnknown) return 'No observation is available for this resource.';
		return 'The inspected record is not reporting a healthy/running state.';
	});
</script>

<div class="flex items-center gap-3 p-3 rounded-xs {isHealthy ? 'border-l-2 border-success' : 'border-l-2 border-warning'}" style={isHealthy ? 'background: rgba(var(--color-success-rgb), 0.08)' : 'background: rgba(var(--color-warning-rgb), 0.08)'}>
	{#if isHealthy}
		<ShieldCheck size={14} class="text-success" />
		<div class="flex flex-col gap-0.5">
			<span class="text-[10px] font-extrabold text-(--content-text)">Status: {statusLabel}</span>
			<span class="text-[10px] text-(--content-muted)">Reported by the inspected resource record.</span>
		</div>
	{:else}
		<AlertTriangle size={14} class="text-warning" />
		<div class="flex flex-col gap-0.5">
			<span class="text-[10px] font-extrabold text-(--content-text)">Status: {statusLabel}</span>
			<span
				class="text-[10px] text-(--content-muted)"
				data-testid={isStale ? 'posture-stale' : isAging ? 'posture-aging' : undefined}
			>
				{observationNote}
			</span>
		</div>
	{/if}
</div>
