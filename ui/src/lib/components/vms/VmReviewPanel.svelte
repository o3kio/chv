<script lang="ts">
	import { ChevronRight } from 'lucide-svelte';
	import type { ProvisioningReview } from '#lib/webui/vm-provisioning.ts';

	interface Props { review: ProvisioningReview; }
	let { review }: Props = $props();
</script>

<div class="review-panel">
	<header class="review-header">
		<h3>Review configuration</h3>
		<p>Confirm the exact placement, resources, network exposure, and guest access before creating the instance.</p>
	</header>

	<section aria-label="Instance and placement review">
		<dl class="review-grid">
			<div><dt>Name</dt><dd>{review.name}</dd></div>
			<div><dt>Image</dt><dd>{review.imageDetails || review.imageName}</dd></div>
			<div><dt>Network</dt><dd>{review.networkName}</dd></div>
			<div><dt>Placement</dt><dd>{review.placementSummary}</dd></div>
			<div><dt>Resources</dt><dd>{review.vcpu} vCPUs · {review.memoryLabel} ({review.memoryMb} MB) allocated memory</dd></div>
			<div><dt>Boot volume</dt><dd>{review.volumeSizeGb} GB · storage class: {review.storageClassLabel}</dd></div>
		</dl>
		<div class:review-warning={Boolean(review.networkWarning)} class="review-context">
			<span><strong>Network exposure and context:</strong> {review.networkDescription}</span>
			{#if review.networkWarning}<span class="review-warning__text" role="status">{review.networkWarning}</span>{/if}
		</div>
		<p class="review-placement-detail">{review.placementDetail}</p>
	</section>

	<section aria-labelledby="guest-access-review-heading">
		<h4 id="guest-access-review-heading">Guest access</h4>
		<dl class="review-grid review-grid--guest">
			<div>
				<dt>Login</dt>
				<dd>
					{review.username} via cloud-init
					<p>{review.accessMethod}</p>
				</dd>
			</div>
			<div>
				<dt>SSH keys</dt>
				<dd>
					{review.sshKeyCount === 0 ? 'None configured' : `${review.sshKeyCount} public key${review.sshKeyCount === 1 ? '' : 's'}`}
					{#if review.sshKeySummaries.length > 0}
						<ul>{#each review.sshKeySummaries as summary}<li>{summary}</li>{/each}</ul>
					{/if}
				</dd>
			</div>
			<div class="review-grid__wide">
				<dt>Cloud-init</dt>
				<dd>
					{review.cloudInitSummary}
					{#if review.cloudInitPreview}
						<details class="review-code-disclosure"><summary><ChevronRight size={13} aria-hidden="true" /> View cloud-init content</summary><pre>{review.cloudInitPreview}</pre></details>
					{/if}
				</dd>
			</div>
		</dl>
	</section>

	<section aria-labelledby="advanced-review-heading">
		<h4 id="advanced-review-heading">Advanced options</h4>
		<p class="review-override-summary">{review.overrideSummary}</p>
		{#if review.overrides.length > 0}
			<ul class="review-overrides">
				{#each review.overrides as row}
					<li><span><strong>{row.label}: {row.value}</strong> · {row.source === 'instance' ? 'instance override' : row.inherited}{row.source === 'instance' ? ` · ${row.inherited}` : ''}</span><span>{row.consequence}</span></li>
				{/each}
			</ul>
		{/if}
		<dl class="review-grid review-grid--single"><div><dt>Vsock monitoring</dt><dd>{review.vsockEnabled ? 'Enabled' : 'Off'}</dd></div></dl>
	</section>
</div>

<style>
	.review-panel { display: flex; flex-direction: column; gap: 0.7rem; min-width: 0; color: var(--content-text); font-size: var(--chv-text-sm); }
	.review-header h3 { margin: 0; font-size: var(--chv-text-base); font-weight: 600; }
	.review-header p { margin: 0.2rem 0 0; color: var(--content-muted); font-size: var(--chv-text-xs); }
	.review-panel section { display: flex; flex-direction: column; gap: 0.35rem; min-width: 0; }
	.review-panel h4 { margin: 0; color: var(--content-muted); font-size: var(--chv-text-xs); font-weight: 600; }
	.review-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 0.4rem 1rem; margin: 0; }
	.review-grid > div { min-width: 0; padding-bottom: 0.35rem; border-bottom: 1px solid var(--content-border); }
	.review-grid dt { color: var(--content-muted); font-size: var(--chv-text-xs); }
	.review-grid dd { margin: 0.1rem 0 0; font-size: var(--chv-text-sm); font-weight: 550; overflow-wrap: anywhere; }
	.review-grid p, .review-grid ul { margin: 0.2rem 0 0; color: var(--content-muted); font-size: var(--chv-text-xs); font-weight: 400; }
	.review-grid ul { padding-left: 1rem; }
	.review-grid__wide { grid-column: 1 / -1; }
	.review-grid--single { grid-template-columns: 1fr; }
	.review-context, .review-placement-detail { margin: 0; color: var(--content-muted); font-size: var(--chv-text-xs); line-height: 1.4; }
	.review-context { display: flex; flex-direction: column; gap: 0.25rem; margin-top: 0.35rem; padding: 0.45rem 0.55rem; border: 1px solid var(--content-border); border-radius: var(--radius-xs); background: var(--content-surface-muted); }
	.review-context.review-warning { border-color: var(--status-warning-border); background: var(--status-warning-bg); color: var(--status-warning-text); }
	.review-warning__text { font-weight: 600; }
	.review-placement-detail { margin-top: 0.25rem; }
	.review-code-disclosure summary { display: inline-flex; align-items: center; gap: 0.25rem; margin-top: 0.25rem; color: var(--shell-accent); cursor: pointer; font-size: var(--chv-text-xs); list-style: none; }
	.review-code-disclosure summary::-webkit-details-marker { display: none; }
	.review-code-disclosure[open] summary :global(svg) { transform: rotate(90deg); }
	.review-code-disclosure pre { max-height: 10rem; overflow: auto; margin: 0.35rem 0 0; padding: 0.5rem; border: 1px solid var(--content-border); border-radius: var(--radius-xs); background: var(--content-surface-muted); color: var(--content-text); font-size: var(--chv-text-xs); white-space: pre-wrap; overflow-wrap: anywhere; }
	.review-override-summary { margin: 0; color: var(--content-text); font-size: var(--chv-text-xs); }
	.review-overrides { display: flex; flex-direction: column; gap: 0.35rem; margin: 0; padding-left: 1rem; font-size: var(--chv-text-xs); }
	.review-overrides li span { display: block; }
	.review-overrides li span + span { color: var(--content-muted); }
	@media (max-width: 640px) { .review-grid { grid-template-columns: 1fr; } .review-grid__wide { grid-column: auto; } }
	@media (pointer: coarse) { .review-code-disclosure summary { min-height: var(--control-height-comfortable, 2.5rem); } }
</style>
