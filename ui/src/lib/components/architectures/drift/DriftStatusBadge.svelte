<script lang="ts">
	import type { DriftStatus } from '#lib/bff/architectures.ts';

	interface Props {
		status: DriftStatus;
		/** When true, render a smaller pill (used inside dashboard cards). */
		compact?: boolean;
	}

	let { status, compact = false }: Props = $props();

	const labels: Record<DriftStatus, string> = {
		unknown: 'Drift unknown',
		no_drift: 'No drift',
		drifted: 'Drifted',
		check_failed: 'Check failed'
	};

	// Phase-6 status colors: green / amber / red / neutral. Tokens come from
	// global CSS variables — no Tailwind classes here so the badge stays
	// usable in non-Tailwind contexts (panel header, dashboard card).
	const statusClass = $derived(`status-${status}`);
	const ariaLabel = $derived(`Drift status: ${labels[status]}`);
</script>

<span
	class="badge {statusClass}"
	class:compact
	role="status"
	aria-label={ariaLabel}
	data-testid="drift-status-badge"
	data-drift-status={status}
>
	{labels[status]}
</span>

<style>
	.badge {
		display: inline-block;
		padding: 0.12rem 0.4rem;
		font-size: var(--chv-text-xs);
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		border-radius: var(--radius-xs);
		border: 1px solid transparent;
		white-space: nowrap;
	}

	.badge.compact {
		font-size: var(--chv-text-xs);
		padding: 0.08rem 0.35rem;
	}

	.status-unknown {
		background: var(--status-unknown-bg); border-color: var(--status-unknown-border); color: var(--status-unknown-text);
	}

	.status-no_drift {
		background: var(--status-healthy-bg); border-color: var(--status-healthy-border); color: var(--status-healthy-text);
	}

	.status-drifted {
		background: var(--status-warning-bg); border-color: var(--status-warning-border); color: var(--status-warning-text);
	}

	.status-check_failed {
		background: var(--status-failed-bg); border-color: var(--status-failed-border); color: var(--status-failed-text);
	}

	@media (prefers-contrast: more) {
		.badge {
			outline: 1px solid currentColor;
			outline-offset: -1px;
		}
	}
</style>
