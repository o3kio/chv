<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import PlanChangeRow from './PlanChangeRow.svelte';
	import PlanReviewMeta from './PlanReviewMeta.svelte';
	import PlanTtlBadge from './PlanTtlBadge.svelte';
	import ApplyConfirmDialog from '#lib/components/architectures/runs/ApplyConfirmDialog.svelte';
	import {
		evaluatePlanApplicability,
		reviewPlanChanges,
		type ReviewedPlanChange
	} from '#lib/architectures/plan-review.ts';
	import type {
		Architecture,
		PlanMode,
		PlanResult
	} from '#lib/bff/architectures.ts';

	interface Props {
		/** Architecture row whose plan is being reviewed. */
		architecture: Architecture;
		/** Latest plan result. `null` means "no plan generated yet". */
		planResult: PlanResult | null;
		/** True while a plan/destroy-plan request is in flight. */
		loading?: boolean;
		/** True while a discard-plan request is in flight. */
		discarding?: boolean;
		/** True while the apply/destroy POST is in flight (Phase 5). */
		applying?: boolean;
		/** Rejection message from a failed apply/destroy request. */
		applyError?: string | null;
		/** Optional shared reactive clock for TTL gating. */
		nowMs?: number;
		/** Click handler for "Generate plan" / "Generate destroy plan". */
		onGenerate: (mode: PlanMode) => void;
		/** Click handler for "Discard plan" — receives the plan_id. */
		onDiscard: (planId: string) => void;
		/**
		 * Phase 5 apply hook. Receives the typed-name (empty string when not
		 * required) and the warning-acknowledgment flag. Parent owns the
		 * BFF call + post-success navigation.
		 */
		onApply?: (
			planId: string,
			mode: PlanMode,
			typedName: string,
			acknowledgedWarnings: boolean
		) => void | Promise<boolean>;
	}

	let {
		architecture,
		planResult,
		loading = false,
		discarding = false,
		applying = false,
		applyError = null,
		nowMs: externalNowMs,
		onGenerate,
		onDiscard,
		onApply
	}: Props = $props();

	// Local fallback clock is only created when no shared clock is supplied.
	let tickMs = $state(Date.now());
	$effect(() => {
		if (externalNowMs !== undefined) return;
		const clock = setInterval(() => {
			tickMs = Date.now();
		}, 1000);
		return () => clearInterval(clock);
	});
	const currentMs = $derived(externalNowMs ?? tickMs);

	const architectureName = $derived(architecture.display_name ?? architecture.name);

	const blocked = $derived(planResult?.status === 'failed_validation');

	const hasDestructiveChanges = $derived(
		planResult?.changes.some((c) => c.requires_confirmation || c.risk === 'destructive') ??
			false
	);

	const applicability = $derived(
		planResult
			? evaluatePlanApplicability(planResult, architecture.version_number, currentMs, architecture.id)
			: null
	);

	let dialogOpen = $state(false);

	/**
	 * Reviewed changes preserve the server's deterministic apply order. We
	 * render the wire list flat (never regroup by type) so the displayed
	 * sequence matches the exact order the backend will execute.
	 */
	const reviewedChanges = $derived.by<ReviewedPlanChange[]>(() =>
		planResult ? reviewPlanChanges(planResult.changes) : []
	);

	const generateLabel = $derived(loading ? 'Generating…' : 'Generate plan');
	const destroyLabel = $derived(loading ? 'Generating…' : 'Generate destroy plan');
	const discardLabel = $derived(discarding ? 'Discarding…' : 'Discard plan');

	/**
	 * Apply is enabled when the plan is in the canonical ready-to-apply
	 * status (or its `requires_confirmation` cousin) and the parent supplied
	 * an onApply handler. Expired/discarded/failed plans must regenerate.
	 */
	const applyEnabled = $derived(
		!!onApply &&
			!!planResult &&
			!blocked &&
			!applying &&
			!!applicability?.applicable &&
			(planResult.status === 'ready_to_apply' ||
				planResult.status === 'requires_confirmation')
	);

	function handleApplyClick() {
		if (!applyEnabled || !planResult) return;
		dialogOpen = true;
	}

	async function handleDialogConfirm(typedName: string, acknowledgedWarnings: boolean) {
		if (!planResult || !onApply) return;
		const outcome = await onApply(
			planResult.plan_id,
			planResult.mode,
			typedName,
			acknowledgedWarnings
		);
		if (outcome !== false) dialogOpen = false;
	}

	function handleDialogCancel() {
		dialogOpen = false;
	}
</script>

<section class="panel" aria-label="Plan review" data-testid="plan-review-panel">
	<header class="hdr">
		<div class="hl">
			<h2 class="title">Plan</h2>
			{#if planResult}
				<span
					class="mode mode-{planResult.mode}"
					data-testid="plan-mode-badge"
					aria-label={`Plan mode: ${planResult.mode}`}
				>{planResult.mode}</span>
				<PlanTtlBadge expiresAt={planResult.expires_at} status={planResult.status} {applicability} nowMs={currentMs} />
			{/if}
		</div>
		<div class="hr">
			<Button
				variant="secondary"
				size="sm"
				loading={loading}
				onclick={() => onGenerate('apply')}
				ariaLabel={generateLabel}
				data-testid="plan-generate-button"
			>{generateLabel}</Button>
			<Button
				variant="danger"
				size="sm"
				loading={loading}
				onclick={() => onGenerate('destroy')}
				ariaLabel={destroyLabel}
				data-testid="plan-destroy-button"
			>{destroyLabel}</Button>
		</div>
	</header>

	{#if planResult === null && !loading}
		<div class="empty" role="status" data-testid="plan-empty">
			<p class="et">No plan has been generated yet.</p>
			<p class="ex">Click <strong>Generate plan</strong> to compute desired changes against current inventory.</p>
		</div>
	{:else if loading && planResult === null}
		<div class="empty" role="status" data-testid="plan-loading">
			<p class="et">Computing plan…</p>
		</div>
	{:else if planResult !== null}
		{#if blocked}
			<div class="blocked" role="alert" data-testid="plan-blocked-banner">
				<strong>Plan blocked by validation findings.</strong>
				<span>Resolve before generating an apply plan.</span>
				{#if planResult.warnings.length > 0}
					<ul class="wl" data-testid="plan-blocked-warnings">
						{#each planResult.warnings as warning, i (i)}
							<li data-testid="plan-blocked-warning">{warning}</li>
						{/each}
					</ul>
				{/if}
			</div>
		{/if}

		<PlanReviewMeta {planResult} architectureVersion={architecture.version_number} architectureId={architecture.id} {applyError} nowMs={currentMs} />

		<div class="sum" aria-label="Plan summary" data-testid="plan-summary">
			<span class="chip cc" data-testid="plan-summary-create">Create {planResult.summary.create}</span>
			<span class="chip cu" data-testid="plan-summary-update">Update {planResult.summary.update}</span>
			<span class="chip cr" data-testid="plan-summary-replace">Replace {planResult.summary.replace}</span>
			<span class="chip cd" data-testid="plan-summary-delete">Delete {planResult.summary.delete}</span>
			<span class="chip cw" data-testid="plan-summary-warnings">Warnings {planResult.summary.warnings}</span>
		</div>

		{#if planResult.changes.length === 0 && !blocked}
			<div class="empty" role="status" data-testid="plan-no-changes">
				<p class="et">No changes — the topology already matches current inventory.</p>
			</div>
		{:else if planResult.changes.length > 0}
			<div class="changes" data-testid="plan-changes">
			<ul class="cl">
				{#each reviewedChanges as reviewed (reviewed.change.resource_ref + reviewed.change.action + reviewed.sequence)}
					<PlanChangeRow change={reviewed.change} {reviewed} />
				{/each}
			</ul>
		</div>
		{/if}

		<footer class="ft">
			<Button
				variant={planResult.mode === 'destroy' ? 'danger' : 'primary'}
				size="sm"
				disabled={!applyEnabled}
				loading={applying}
				onclick={handleApplyClick}
				ariaLabel={planResult.mode === 'destroy' ? 'Apply destroy plan' : 'Apply plan'}
				data-testid="plan-apply-button"
				title={!applyEnabled && !blocked ? (applicability && !applicability.applicable ? applicability.message : 'Plan is not in a ready-to-apply state') : undefined}
			>{planResult.mode === 'destroy' ? 'Apply destroy' : 'Apply plan'}</Button>
			<Button
				variant="ghost"
				size="sm"
				loading={discarding}
				disabled={discarding}
				onclick={() => onDiscard(planResult.plan_id)}
				ariaLabel="Discard plan"
				data-testid="plan-discard-button"
			>{discardLabel}</Button>
		</footer>
	{/if}
</section>

{#if planResult}
	<ApplyConfirmDialog
		bind:open={dialogOpen}
		architectureName={architectureName}
		planMode={planResult.mode}
		warnings={planResult.warnings}
		hasDestructiveChanges={hasDestructiveChanges}
		submitting={applying}
		errorMessage={applyError}
		onConfirm={handleDialogConfirm}
		onCancel={handleDialogCancel}
	/>
{/if}

<style>
	.panel { display: flex; flex-direction: column; gap: 0.5rem; padding: 0.65rem;
		background: var(--shell-surface); border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs); color: var(--shell-text); }
	.hdr { display: flex; justify-content: space-between; align-items: center;
		gap: 0.5rem; flex-wrap: wrap; }
	.hl, .hr { display: flex; align-items: center; gap: 0.35rem; flex-wrap: wrap; }
	.title { font-size: var(--chv-text-sm); font-weight: 700; margin: 0;
		color: var(--shell-text-secondary); text-transform: uppercase; letter-spacing: 0.04em; }
	.mode { display: inline-block; padding: 0.1rem 0.4rem; font-size: var(--chv-text-xs);
		font-weight: 700; text-transform: uppercase; letter-spacing: 0.04em;
		border-radius: var(--radius-xs); border: 1px solid transparent; }
	.mode-apply { background: var(--status-degraded-bg); border-color: var(--status-degraded-border); color: var(--status-degraded-text); }
	.mode-destroy { background: var(--status-failed-bg); border-color: var(--status-failed-border); color: var(--status-failed-text); }
	.blocked { display: flex; flex-direction: column; gap: 0.25rem;
		padding: 0.5rem 0.65rem; background: var(--status-failed-bg);
		border: 1px solid var(--status-failed-border); border-radius: var(--radius-xs);
		color: var(--status-failed-text); font-size: var(--chv-text-sm); }
	.wl { margin: 0.25rem 0 0 0; padding-left: 1.1rem; font-size: var(--chv-text-xs); }
	.sum { display: flex; flex-wrap: wrap; gap: 0.3rem; font-size: var(--chv-text-xs); }
	.chip { display: inline-block; padding: 0.12rem 0.4rem;
		border: 1px solid transparent; border-radius: var(--radius-xs); font-weight: 600;
		letter-spacing: 0.02em; }
	.cc { background: var(--status-healthy-bg); border-color: var(--status-healthy-border); color: var(--status-healthy-text); }
	.cu, .cr { background: var(--status-warning-bg); border-color: var(--status-warning-border); color: var(--status-warning-text); }
	.cd { background: var(--status-failed-bg); border-color: var(--status-failed-border); color: var(--status-failed-text); }
	.cw { background: var(--status-unknown-bg); border-color: var(--status-unknown-border); color: var(--status-unknown-text); }
	.empty { padding: 0.65rem; border: 1px dashed var(--shell-line-strong);
		border-radius: var(--radius-xs); text-align: center;
		background: var(--shell-surface-muted); }
	.et { margin: 0; font-size: var(--chv-text-sm); font-weight: 600; color: var(--shell-text); }
	.ex { margin: 0.25rem 0 0 0; font-size: var(--chv-text-xs); color: var(--shell-text-secondary); }
	.changes { display: flex; flex-direction: column; gap: 0.4rem; }
	.cg { display: flex; flex-direction: column; gap: 0.25rem; }
	.gt { margin: 0; font-size: var(--chv-text-xs); font-weight: 700; text-transform: uppercase;
		letter-spacing: 0.04em; color: var(--shell-text-secondary); }
	.cl { list-style: none; margin: 0; padding: 0; display: flex;
		flex-direction: column; gap: 0.2rem; }
	.ft { display: flex; align-items: center; gap: 0.35rem; flex-wrap: wrap; }
</style>
