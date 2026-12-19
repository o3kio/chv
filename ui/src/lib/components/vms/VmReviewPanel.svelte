<script lang="ts">
	import type { ProvisioningReview } from '#lib/webui/vm-provisioning.ts';

	interface Props {
		review: ProvisioningReview;
	}

	let { review }: Props = $props();
</script>

<div class="space-y-5">
	<div>
		<h3 class="text-base font-semibold text-ink">Review configuration</h3>
		<p class="text-xs text-muted mt-1">
			These are the exact values that will be sent to the control plane. Back returns to edit
			Guest access or Basics; no request has been submitted yet.
		</p>
	</div>

	<section class="space-y-2 text-sm" aria-label="Instance and placement review">
		<div class="flex justify-between gap-4 border-b border-line pb-2">
			<span class="text-muted">Name</span>
			<span class="font-medium text-ink text-right">{review.name}</span>
		</div>
		<div class="flex justify-between gap-4 border-b border-line pb-2">
			<span class="text-muted">Image</span>
			<span class="font-medium text-ink text-right">{review.imageDetails || review.imageName}</span>
		</div>
		<div class="flex justify-between gap-4 border-b border-line pb-2">
			<span class="text-muted">Network</span>
			<span class="font-medium text-ink text-right">{review.networkName}</span>
		</div>
		<div class="border-b border-line pb-2 text-xs text-muted">
			Network exposure and context: {review.networkDescription}
			{#if review.networkWarning}
				<span class="block text-warning mt-1">{review.networkWarning}</span>
			{/if}
		</div>
		<div class="border-b border-line pb-2">
			<div class="flex justify-between gap-4">
				<span class="text-muted">Placement</span>
				<span class="font-medium text-ink text-right">{review.placementSummary}</span>
			</div>
			<p class="text-xs text-muted mt-1">{review.placementDetail}</p>
		</div>
		<div class="flex justify-between gap-4 border-b border-line pb-2">
			<span class="text-muted">Resources</span>
			<span class="font-medium text-ink text-right">
				{review.vcpu} vCPUs, {review.memoryLabel} ({review.memoryMb} MB) allocated memory
			</span>
		</div>
		<div class="flex justify-between gap-4 border-b border-line pb-2">
			<span class="text-muted">Boot volume</span>
			<span class="font-medium text-ink text-right">
				{review.volumeSizeGb} GB · storage class: {review.storageClassLabel}
			</span>
		</div>
	</section>

	<section class="space-y-2 text-sm" aria-label="Guest access review">
		<h4 class="text-xs font-semibold uppercase tracking-wide text-muted">Guest access</h4>
		<div class="border-b border-line pb-2">
			<div class="flex justify-between gap-4">
				<span class="text-muted">Access method</span>
				<span class="font-medium text-ink text-right">{review.username} via cloud-init</span>
			</div>
			<p class="text-xs text-muted mt-1">{review.accessMethod}</p>
		</div>
		<div class="border-b border-line pb-2">
			<div class="flex justify-between gap-4">
				<span class="text-muted">SSH keys</span>
				<span class="font-medium text-ink text-right">
					{review.sshKeyCount === 0 ? 'None configured' : `${review.sshKeyCount} public key${review.sshKeyCount === 1 ? '' : 's'}`}
				</span>
			</div>
			{#if review.sshKeySummaries.length > 0}
				<ul class="mt-1 list-disc pl-4 text-xs text-muted space-y-0.5">
					{#each review.sshKeySummaries as summary}
						<li>{summary}</li>
					{/each}
				</ul>
			{/if}
		</div>
		<div class="border-b border-line pb-2">
			<p class="text-muted">Cloud-init</p>
			<p class="mt-1 text-xs text-ink">{review.cloudInitSummary}</p>
			{#if review.cloudInitPreview}
				<pre class="mt-2 max-h-48 overflow-auto rounded-sm bg-(--sidebar-bg) p-3 font-mono text-xs whitespace-pre-wrap text-(--sidebar-text)">{review.cloudInitPreview}</pre>
			{/if}
		</div>
	</section>

	<section class="space-y-2 text-sm" aria-label="Advanced options review">
		<h4 class="text-xs font-semibold uppercase tracking-wide text-muted">Advanced options</h4>
		<p class="text-xs text-ink">{review.overrideSummary}</p>
		{#if review.overrides.length > 0}
			<ul class="space-y-1 text-xs">
				{#each review.overrides as row}
					<li class="border-b border-line pb-1">
						<span class="font-medium text-ink">{row.label}: {row.value}</span>
						<span class="text-muted"> ({row.source === 'instance' ? 'instance override' : row.inherited})</span>
						{#if row.source === 'instance'}
							<span class="text-muted"> · {row.inherited}</span>
						{/if}
						<span class="block text-muted">{row.consequence}</span>
					</li>
				{/each}
			</ul>
		{/if}
		<div class="flex justify-between gap-4 border-b border-line pb-2">
			<span class="text-muted">Vsock monitoring</span>
			<span class="font-medium text-ink text-right">
				{review.vsockEnabled ? 'Enabled' : 'Off'}
			</span>
		</div>
	</section>

	<div class="rounded-sm bg-chrome p-4 text-xs text-muted">
		<p class="font-medium mb-2">This will create:</p>
		<ul class="ml-4 list-disc space-y-1">
			<li>Instance {review.name} with {review.vcpu} vCPUs and {review.memoryLabel} allocated memory</li>
			<li>{review.volumeSizeGb} GB boot volume using {review.storageClassLabel}</li>
			<li>Network interface on {review.networkName}</li>
			<li>Placement: {review.placementSummary}</li>
		</ul>
	</div>
</div>
