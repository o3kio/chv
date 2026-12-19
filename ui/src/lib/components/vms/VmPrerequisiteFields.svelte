<script lang="ts">
	import FormField from '#lib/components/shared/FormField.svelte';
	import { formatBytes } from '#lib/utils/table.svelte.ts';
	import type {
		ImageSelection,
		PlacementAssessment,
		PrerequisiteState,
		ProvisioningImage,
		ProvisioningNetwork,
		ProvisioningNode,
		Step1FieldErrors
	} from '#lib/webui/vm-provisioning.ts';

	interface Props {
		imageId: string;
		networkId: string;
		placementTarget: string;
		errors: Step1FieldErrors;
		imageState: PrerequisiteState<ProvisioningImage>;
		networkState: PrerequisiteState<ProvisioningNetwork>;
		nodeState: PrerequisiteState<ProvisioningNode>;
		imageSelection: ImageSelection;
		imageDetails: string;
		networkInfo: { description: string; warning: string };
		placementAssessment: PlacementAssessment;
		submitting: boolean;
		onRetryImages?: () => void;
		onRetryNetworks?: () => void;
		onRetryNodes?: () => void;
	}

	let {
		imageId = $bindable(),
		networkId = $bindable(),
		placementTarget = $bindable(),
		errors,
		imageState,
		networkState,
		nodeState,
		imageSelection,
		imageDetails,
		networkInfo,
		placementAssessment,
		submitting,
		onRetryImages,
		onRetryNetworks,
		onRetryNodes
	}: Props = $props();

	const ineligibleReasons = $derived(
		new Map(placementAssessment.ineligible.map((item) => [item.node.node_id, item.reasons]))
	);
	const pinnedMissing = $derived(
		placementTarget !== 'auto' &&
			nodeState.status === 'ready' &&
			!nodeState.items.some((node) => node.node_id === placementTarget)
	);
	const imageError = $derived(
		imageState.status === 'ready' && imageSelection.usable.length > 0
			? errors.image
			: undefined
	);
	const networkError = $derived(
		networkState.status === 'ready' && networkState.items.length > 0 ? errors.network : undefined
	);
	const placementError = $derived(
		nodeState.status === 'ready' && nodeState.items.length > 0 ? errors.placement : undefined
	);
</script>

<FormField label="Image" required labelFor="vm-image" error={imageError}>
	{#if imageState.status === 'loading' || imageState.status === 'idle'}
		<p class="text-sm text-muted" role="status">Loading images…</p>
	{:else if imageState.status === 'error'}
		<div class="rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger" role="alert">
			<p>Images could not be loaded: {imageState.error}</p>
			<div class="mt-1 flex gap-3 text-xs">
				{#if onRetryImages}<button type="button" class="underline" onclick={onRetryImages}>Retry images</button>{/if}
				<a href="/images" class="underline" target="_blank" rel="noopener">Open Images</a>
			</div>
		</div>
	{:else if imageSelection.usable.length === 0}
		<div class="rounded-sm border border-warning/30 bg-warning/10 px-3 py-2 text-sm text-warning" role="alert">
			<p>No ready images are available. Import or finish preparing an image, then retry; your entered values are kept.</p>
			{#if imageSelection.unusable.length > 0}
				<p class="mt-1 text-xs">
					Not ready: {imageSelection.unusable.map((image) => `${image.name} (${image.status || 'unknown'})`).join(', ')}
				</p>
			{/if}
			<div class="mt-1 flex gap-3 text-xs">
				{#if onRetryImages}<button type="button" class="underline" onclick={onRetryImages}>Retry images</button>{/if}
				<a href="/images" class="underline" target="_blank" rel="noopener">Go to Images</a>
			</div>
		</div>
	{:else}
		<select
			id="vm-image"
			bind:value={imageId}
			class="h-9 w-full rounded-sm border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm"
			disabled={submitting}
		>
			<option value="">Select an image deliberately…</option>
			{#each imageSelection.usable as img}
				<option value={img.image_id}>{img.name}</option>
			{/each}
		</select>
		{#if imageSelection.note}
			<p class="text-xs text-muted mt-1">{imageSelection.note}</p>
		{/if}
		{#if imageId}
			<p class="text-xs text-muted mt-1">Selected image: {imageDetails}</p>
		{/if}
	{/if}
</FormField>

<FormField label="Network" required labelFor="vm-network" error={networkError}>
	{#if networkState.status === 'loading' || networkState.status === 'idle'}
		<p class="text-sm text-muted" role="status">Loading networks…</p>
	{:else if networkState.status === 'error'}
		<div class="rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger" role="alert">
			<p>Networks could not be loaded: {networkState.error}</p>
			<div class="mt-1 flex gap-3 text-xs">
				{#if onRetryNetworks}<button type="button" class="underline" onclick={onRetryNetworks}>Retry networks</button>{/if}
				<a href="/networks" class="underline" target="_blank" rel="noopener">Open Networks</a>
			</div>
		</div>
	{:else}
		<select
			id="vm-network"
			bind:value={networkId}
			class="h-9 w-full rounded-sm border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm"
			disabled={submitting}
		>
			<option value="">Select a network deliberately…</option>
			{#each networkState.items as net}
				<option value={net.network_id}>
					{net.name}{net.is_default ? ' (default)' : ''} · {net.exposure || 'unknown'} exposure · {net.health || 'unknown'} health
				</option>
			{/each}
			<option value="default">default (auto-create by control plane)</option>
		</select>
		{#if networkInfo.description}
			<p class="text-xs text-muted mt-1">{networkInfo.description}</p>
		{/if}
		{#if networkInfo.warning}
			<p class="text-xs text-warning mt-1" role="status">{networkInfo.warning}</p>
		{/if}
		{#if networkState.items.length === 0}
			<div class="mt-2 rounded-sm border border-warning/30 bg-warning/10 px-3 py-2 text-xs text-warning" role="status">
				<p>No networks exist. Create one in Networks, or explicitly select the control-plane default (auto-create) option above; your entered values are kept.</p>
				<div class="mt-1 flex gap-3">
					{#if onRetryNetworks}<button type="button" class="underline" onclick={onRetryNetworks}>Retry networks</button>{/if}
					<a href="/networks" class="underline" target="_blank" rel="noopener">Open Networks</a>
				</div>
			</div>
		{/if}
	{/if}
</FormField>

<FormField label="Placement" labelFor="vm-placement" error={placementError}>
	{#if nodeState.status === 'loading' || nodeState.status === 'idle'}
		<p class="text-sm text-muted" role="status">Loading host placement data…</p>
	{:else if nodeState.status === 'error'}
		<div class="rounded-sm border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger" role="alert">
			<p>Host placement data could not be loaded: {nodeState.error}</p>
			<div class="mt-1 flex gap-3 text-xs">
				{#if onRetryNodes}<button type="button" class="underline" onclick={onRetryNodes}>Retry hosts</button>{/if}
				<a href="/nodes" class="underline" target="_blank" rel="noopener">Open Nodes</a>
			</div>
		</div>
	{:else if nodeState.items.length === 0}
		<div class="rounded-sm border border-warning/30 bg-warning/10 px-3 py-2 text-sm text-warning" role="alert">
			<p>No hosts are enrolled for placement. Enroll or recover a host before creating an instance.</p>
			<div class="mt-1 flex gap-3 text-xs">
				{#if onRetryNodes}<button type="button" class="underline" onclick={onRetryNodes}>Retry hosts</button>{/if}
				<a href="/nodes" class="underline" target="_blank" rel="noopener">Open Nodes</a>
			</div>
		</div>
	{:else}
		<select
			id="vm-placement"
			bind:value={placementTarget}
			class="h-9 w-full rounded-sm border border-(--content-control-border) bg-(--content-surface) px-3 py-2 text-sm"
			disabled={submitting}
		>
			<option value="auto">Automatic — least allocated</option>
			{#if pinnedMissing}
				<option value={placementTarget} disabled>
					{placementTarget} (not in the current host list)
				</option>
			{/if}
			{#each nodeState.items as node}
				{@const reasons = ineligibleReasons.get(node.node_id)}
				{#if reasons}
					<option value={node.node_id} disabled>
						{node.name} (unavailable: {reasons.join('; ')})
					</option>
				{:else}
					<option value={node.node_id}>
						{node.name} ({node.cpu_free} free vCPUs, {formatBytes(node.memory_free)} free memory)
					</option>
				{/if}
			{/each}
		</select>
		<p class="text-xs text-muted mt-1">
			Placement effect: {placementAssessment.summary}. {placementAssessment.detail}
		</p>
		{#if placementAssessment.ineligible.length > 0}
			<div class="mt-2 rounded-sm border border-line bg-chrome/40 p-2 text-xs text-muted">
				<p class="font-medium text-ink">Unavailable or incompatible hosts</p>
				<ul class="mt-1 list-disc pl-4 space-y-0.5">
					{#each placementAssessment.ineligible as item}
						<li>{item.node.name} ({item.node.node_id}): {item.reasons.join('; ')}</li>
					{/each}
				</ul>
			</div>
		{/if}
	{/if}
</FormField>
