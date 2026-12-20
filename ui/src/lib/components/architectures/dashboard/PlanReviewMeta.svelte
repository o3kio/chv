<script lang="ts">
	import {
		evaluatePlanApplicability,
		planDependencySummary,
		planSchemaEvidence
	} from '#lib/architectures/plan-review.ts';
	import { formatSchemaEvidence } from '#lib/architectures/finding-diagnosis.ts';
	import type { PlanResult } from '#lib/bff/architectures.ts';

	interface Props {
		planResult: PlanResult;
		architectureVersion: number;
		architectureId?: string;
		applyError?: string | null;
		/** Reactive clock for TTL expiry gating (defaults to Date.now()). */
		nowMs?: number;
	}

	let {
		planResult,
		architectureVersion,
		architectureId,
		applyError,
		nowMs = Date.now()
	}: Props = $props();

	const applicability = $derived(
		evaluatePlanApplicability(planResult, architectureVersion, nowMs, architectureId)
	);
	const schemaText = $derived(formatSchemaEvidence(planSchemaEvidence(planResult)));
	const dependencySummary = $derived(planDependencySummary(planResult.changes, planResult.mode));
	const expiryText = $derived.by(() => {
		const ms = Date.parse(planResult.expires_at);
		return Number.isFinite(ms) ? new Date(ms).toLocaleString() : planResult.expires_at;
	});
</script>

{#if !applicability.applicable && applicability.reason !== 'blocked'}
	<div
		class="banner banner-warn"
		role="alert"
		data-testid="plan-applicability-banner"
		data-reason={applicability.reason}
	>
		<strong>
			{applicability.reason === 'expired'
				? 'Plan expired.'
				: applicability.reason === 'stale'
					? 'Plan is stale.'
					: applicability.reason === 'mismatch'
						? 'Plan belongs to another architecture.'
						: 'Plan cannot be applied.'}
		</strong>
		<span>{applicability.message}</span>
	</div>
{/if}

{#if applyError}
	<div class="banner banner-error" role="alert" data-testid="plan-apply-error">
		<strong>Apply was rejected.</strong>
		<span>{applyError}</span>
	</div>
{/if}

<dl class="meta" data-testid="plan-review-meta">
	<div>
		<dt>Schema / version</dt>
		<dd data-testid="plan-schema-evidence">{schemaText}</dd>
	</div>
	<div>
		<dt>Plan version</dt>
		<dd data-testid="plan-version">
			Plan v{planResult.architecture_version} · architecture v{architectureVersion}
		</dd>
	</div>
	<div>
		<dt>Expiry</dt>
		<dd data-testid="plan-expiry">{expiryText}</dd>
	</div>
</dl>

<p class="deps" data-testid="plan-dependency-summary">{dependencySummary}</p>

{#if planResult.warnings.length > 0 && planResult.status !== 'failed_validation'}
	<section class="warnings" aria-labelledby="plan-warnings-heading" data-testid="plan-warnings">
		<h3 id="plan-warnings-heading" class="warnings-title">
			Warnings ({planResult.warnings.length})
		</h3>
		<ul class="warnings-list">
			{#each planResult.warnings as warning, i (i)}
				<li data-testid="plan-warning">{warning}</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	.banner {
		display: flex; flex-direction: column; gap: 0.15rem;
		padding: 0.55rem 0.8rem; border-radius: var(--radius-xs);
		font-size: var(--chv-text-sm);
	}
	.banner-warn {
		background: rgba(245, 158, 11, 0.1);
		border: 1px solid rgba(245, 158, 11, 0.4);
		color: rgb(120, 53, 15);
	}
	.banner-error {
		background: rgba(220, 38, 38, 0.08);
		border: 1px solid rgba(220, 38, 38, 0.4);
		color: rgb(153, 27, 27);
	}
	.meta {
		display: grid; grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
		gap: 0.4rem 0.8rem; margin: 0;
	}
	.meta > div { display: flex; flex-direction: column; gap: 0.1rem; }
	.meta dt {
		font-size: 10px; font-weight: 700; text-transform: uppercase;
		letter-spacing: 0.04em; color: var(--chv-color-neutral-500);
	}
	.meta dd {
		margin: 0; font-size: 12px; color: var(--chv-color-neutral-700);
		overflow-wrap: anywhere;
	}
	.deps { margin: 0; font-size: 12px; color: var(--chv-color-neutral-600); }
	.warnings {
		display: flex; flex-direction: column; gap: 0.25rem;
		padding: 0.55rem 0.75rem; border: 1px solid rgba(245, 158, 11, 0.4);
		border-radius: var(--radius-xs); background: rgba(245, 158, 11, 0.08);
	}
	.warnings-title {
		margin: 0; font-size: 12px; font-weight: 700;
		color: var(--chv-color-neutral-700);
	}
	.warnings-list {
		margin: 0; padding-left: 1.1rem; font-size: 12px;
		color: var(--chv-color-neutral-700);
	}
</style>
