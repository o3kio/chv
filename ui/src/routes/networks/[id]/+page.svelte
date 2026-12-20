<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import type { PageData } from './$types';
	import ResourceDetailHeader from '#lib/components/shell/ResourceDetailHeader.svelte';
	import ActionStrip from '#lib/components/shell/ActionStrip.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import DetailTabs from '#lib/components/shared/DetailTabs.svelte';
	import { Shield, ShieldAlert, Activity, Info, Pencil } from 'lucide-svelte';
	import CreateNetworkModal from '#lib/components/networks/CreateNetworkModal.svelte';
	import NetworkDetailContent from '#lib/components/networks/NetworkDetailContent.svelte';
	import NetworkDetailAside from '#lib/components/networks/NetworkDetailAside.svelte';
	import { networkExposureTone } from '#lib/webui/network-detail-view.ts';

	let { data }: { data: PageData } = $props();

	const detail = $derived(data.detail);
	let showEditModal = $state(false);
</script>

<div class="resource-detail">
	{#if detail.state === 'error'}
		<ErrorState
			title={detail.title ?? 'Network details unavailable'}
			description={detail.description ?? 'The control plane could not load this network.'}
		/>
	{:else}
		<ResourceDetailHeader
			title={detail.name || 'Not available'}
			eyebrow={detail.scope || 'Scope not available'}
			statusLabel={detail.exposure || 'Not observed'}
			tone={networkExposureTone(detail.exposure)}
			parentLabel="Networks"
			parentHref="/networks"
			description="Virtual network segment."
		>
			{#snippet actions()}
				<ActionStrip>
					{#if detail.exposure === 'public'}
						<Button variant="secondary" size="sm" disabled title="Not available in this release">
							<ShieldAlert size={14} />
							Withdraw Exposure
						</Button>
					{:else}
						<Button variant="secondary" size="sm" disabled title="Not available in this release">
							<Shield size={14} />
							Expose Publicly
						</Button>
					{/if}
					<Button variant="secondary" size="sm" disabled title="Not available in this release">
						<Activity size={14} />
						Edit Policy
					</Button>
					<Button variant="secondary" size="sm" onclick={() => (showEditModal = true)}>
						<Pencil size={14} />
						Edit
					</Button>
				</ActionStrip>
			{/snippet}
		</ResourceDetailHeader>

		{#if detail.is_default}
			<div class="default-banner">
				<Info size={14} />
				<span>This is the default network for dev-install instances.</span>
			</div>
		{/if}

		<div class="tabs-area">
			<DetailTabs tabs={detail.sections} currentId={detail.currentTab} />
		</div>

		<main class="detail-grid">
			<section class="detail-main-span">
				<NetworkDetailContent {detail} />
			</section>

			<NetworkDetailAside {detail} />
		</main>
	{/if}
</div>

<CreateNetworkModal
	bind:open={showEditModal}
	editMode={true}
	network={detail}
	onSuccess={() => window.location.reload()}
/>

<style>
	.resource-detail {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}

	.default-banner {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		margin-bottom: 1rem;
		background: var(--shell-surface-muted);
		border: 1px solid var(--shell-line);
		border-radius: 0.35rem;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-secondary);
	}

	.tabs-area {
		margin-bottom: 1rem;
	}

	.detail-grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(16rem, 300px);
		gap: 1rem;
		align-items: start;
		min-width: 0;
	}

	.detail-main-span {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	@media (max-width: 1200px) {
		.detail-grid {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
