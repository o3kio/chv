<script lang="ts">
	import type { DriftStatus } from '#lib/bff/architectures.ts';

	interface Props {
		status: DriftStatus;
	}

	let { status }: Props = $props();

	const guidance = $derived.by(() => {
		if (status === 'drifted') {
			return {
				title: 'Reconcile drift manually — never auto-applied.',
				text:
					'Drift compares the applied desired configuration (baseline) with observed runtime inventory. Review each difference, investigate the runtime, then edit the architecture and generate a new plan. Apply only after review and confirmation; destructive changes always require typed confirmation and are never applied automatically.'
			};
		}
		if (status === 'check_failed') {
			return {
				title: 'Drift check could not complete.',
				text:
					'Refresh drift to capture a fresh inventory snapshot. Until a check succeeds, observed runtime state is unknown and no reconciliation is attempted automatically.'
			};
		}
		if (status === 'no_drift') {
			return {
				title: 'Observed runtime matches applied desired configuration.',
				text:
					'Drift is observational only. Refresh again after runtime changes; CHV never auto-applies or auto-deletes resources based on drift.'
			};
		}
		return {
			title: 'Desired configuration vs observed runtime',
			text:
				'Desired configuration is the applied architecture baseline; observed runtime is captured from live fleet inventory. Drift guidance is advisory and never auto-applies destructive changes.'
		};
	});
</script>

<section class="guidance" aria-label="Drift guidance" data-testid="drift-guidance">
	<p class="scope" data-testid="drift-desired-observed">
		<strong>Desired (applied):</strong> architecture baseline.
		<strong>Observed (runtime):</strong> live inventory snapshot.
	</p>
	<p class="title" data-testid="drift-guidance-title">{guidance.title}</p>
	<p class="text" data-testid="drift-manual-guidance">{guidance.text}</p>
</section>

<style>
	.guidance {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.55rem 0.75rem;
		background: rgba(59, 130, 246, 0.05);
		border: 1px solid rgba(59, 130, 246, 0.3);
		border-radius: var(--radius-xs);
		font-size: 12px;
	}
	.scope { margin: 0; color: var(--chv-color-neutral-600); }
	.title { margin: 0; font-weight: 700; color: var(--chv-color-neutral-800); }
	.text { margin: 0; color: var(--chv-color-neutral-600); line-height: 1.4; }
</style>
