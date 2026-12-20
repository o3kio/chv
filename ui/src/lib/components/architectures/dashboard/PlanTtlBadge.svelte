<script lang="ts">
	import type { PlanApplicability } from '#lib/architectures/plan-review.ts';
	import type { PlanResult } from '#lib/bff/architectures.ts';

	interface Props {
		/** ISO 8601 string from `PlanResult.expires_at`. */
		expiresAt: string;
		/** Optional plan status so status-expired plans render expired immediately. */
		status?: PlanResult['status'];
		/** Optional shared applicability from the parent panel. */
		applicability?: PlanApplicability | null;
		/** Optional shared reactive clock from the parent panel. */
		nowMs?: number;
	}

	let { expiresAt, status, applicability, nowMs }: Props = $props();

	// Local fallback clock is only created when no shared clock is supplied.
	let localNow = $state(Date.now());
	$effect(() => {
		if (nowMs !== undefined) return;
		const interval = setInterval(() => {
			localNow = Date.now();
		}, 1000);
		return () => clearInterval(interval);
	});

	const currentMs = $derived(nowMs ?? localNow);
	const expiresAtMs = $derived(Date.parse(expiresAt));
	const expired = $derived(
		(applicability !== null &&
			applicability !== undefined &&
			!applicability.applicable &&
			applicability.reason === 'expired') ||
			status === 'expired' ||
			!Number.isFinite(expiresAtMs) ||
			currentMs >= expiresAtMs
	);
	const remainingMs = $derived(expiresAtMs - currentMs);

	function formatCountdown(ms: number): string {
		if (!Number.isFinite(ms) || ms <= 0) return '0:00';
		const totalSec = Math.max(0, Math.floor(ms / 1000));
		const min = Math.floor(totalSec / 60);
		const sec = totalSec % 60;
		return `${min}:${sec.toString().padStart(2, '0')}`;
	}
</script>

{#if expired}
	<span class="ttl ttl-exp" role="status" data-testid="plan-ttl-expired">
		expired — regenerate
	</span>
{:else}
	<span class="ttl" aria-live="polite" data-testid="plan-ttl-countdown">
		expires in {formatCountdown(remainingMs)}
	</span>
{/if}

<style>
	.ttl {
		font-size: 12px;
		color: var(--chv-color-neutral-600);
		padding: 0.1rem 0.5rem;
		background: var(--chv-color-neutral-50, #f8fafc);
		border: 1px solid var(--chv-color-neutral-200);
		border-radius: var(--radius-xs);
	}
	.ttl-exp {
		color: rgb(153, 27, 27);
		background: rgba(220, 38, 38, 0.08);
		border-color: rgba(220, 38, 38, 0.4);
		font-weight: 600;
	}
</style>
