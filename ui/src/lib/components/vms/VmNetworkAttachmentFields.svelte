<script lang="ts">
	import { OPTIONAL_MAC_PLACEHOLDER, type NetworkOption } from '#lib/webui/vm-network.ts';

	interface Props {
		ids: string;
		mode: 'attach' | 'replace';
		networks: NetworkOption[];
		loading: boolean;
		submitting: boolean;
		selectedNetworkId: string;
		macAddress: string;
		explicitAttachmentId: string;
		loadError: string;
		formError: string;
		onNetworkChange: () => void;
	}

	let {
		ids,
		mode,
		networks,
		loading,
		submitting,
		selectedNetworkId = $bindable(),
		macAddress = $bindable(),
		explicitAttachmentId = $bindable(),
		loadError,
		formError,
		onNetworkChange
	}: Props = $props();
</script>

<div class="field">
	<label class="form-label" for={`${ids}-network`}>Network</label>
	<select
		id={`${ids}-network`}
		class="form-input"
		value={selectedNetworkId}
		onchange={(event) => {
			selectedNetworkId = event.currentTarget.value;
			onNetworkChange();
		}}
		disabled={loading || submitting}
	>
		<option value="">{loading ? 'Loading networks…' : 'Select a network'}</option>
		{#each networks as network (network.network_id)}
			<option value={network.network_id}>{network.name}</option>
		{/each}
	</select>
	{#if loadError}
		<p class="form-error" role="alert" data-testid="network-picker-error">{loadError}</p>
	{:else if !loading && networks.length === 0}
		<p class="hint" data-testid="network-picker-empty">No networks are available.</p>
	{/if}
</div>
{#if mode === 'attach'}
	<div class="field">
		<label class="form-label" for={`${ids}-nic-id`}>NIC id (optional)</label>
		<input
			id={`${ids}-nic-id`}
			class="form-input"
			type="text"
			bind:value={explicitAttachmentId}
			placeholder="Leave blank to derive automatically"
			disabled={submitting}
			data-testid="network-attachment-id-input"
		/>
		<p class="hint">
			Enter an explicit safe id if automatic derivation is exhausted or rejected; max 128
			characters.
		</p>
	</div>
{/if}
<div class="field">
	<label class="form-label" for={`${ids}-mac`}>MAC address (optional)</label>
	<input
		id={`${ids}-mac`}
		class="form-input"
		type="text"
		value={macAddress}
		placeholder={OPTIONAL_MAC_PLACEHOLDER}
		oninput={(event) => (macAddress = event.currentTarget.value)}
		disabled={submitting}
	/>
	<p class="hint">
		{mode === 'replace'
			? 'Leave blank to keep the current MAC address.'
			: 'Leave blank to let the server assign a deterministic MAC address.'}
	</p>
</div>
{#if formError}
	<div class="form-error" role="alert" data-testid="network-attachment-error">{formError}</div>
{/if}

<style>
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}
	.form-label {
		display: block;
		font-size: var(--chv-text-sm);
		font-weight: 500;
		color: var(--shell-text);
	}
	.form-input {
		width: 100%;
		padding: 0.5rem 0.75rem;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
		background: var(--content-surface);
		border: 1px solid var(--content-control-border);
		border-radius: 0.35rem;
		outline: none;
	}
	.form-input:focus {
		border-color: var(--content-focus);
		box-shadow: 0 0 0 2px color-mix(in srgb, var(--content-focus) 20%, transparent);
	}
	.hint {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.form-error {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
	}
</style>
