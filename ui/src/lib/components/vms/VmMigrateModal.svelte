<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { listNodes } from '#lib/bff/nodes.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import type { NodeListItem } from '#lib/bff/types.ts';
	import { AlertCircle } from 'lucide-svelte';

	interface Props {
		open: boolean;
		vmId: string;
		vmName?: string;
		currentNodeId: string;
		submitting?: boolean;
		onmigrate?: (targetNodeId: string, pauseFirst: boolean) => void;
		onclose?: () => void;
	}

	let {
		open = $bindable(false),
		vmId,
		vmName,
		currentNodeId,
		submitting = false,
		onmigrate,
		onclose
	}: Props = $props();

	let nodes = $state<NodeListItem[]>([]);
	let loading = $state(false);
	let error = $state<string | null>(null);
	let selectedNodeId = $state('');
	// Live/concurrent-write migration is not offered in this release:
	// pause-first (stop-the-world) is mandatory, not an opt-in toggle.
	let pauseFirst = $state(true);

	const eligibleNodes = $derived(
		nodes.filter((n) => n.node_id !== currentNodeId && n.schedulable === true)
	);
	const disabledReason = $derived(
		submitting
			? 'Migration request is in progress.'
			: loading
				? 'Loading eligible target hosts.'
				: !selectedNodeId
					? 'Select a target host to enable Migrate.'
					: null
	);

	$effect(() => {
		if (open) {
			selectedNodeId = '';
			pauseFirst = true;
			error = null;
			fetchNodes();
		}
	});

	async function fetchNodes() {
		loading = true;
		error = null;
		try {
			const token = getStoredToken() ?? undefined;
			const res = await listNodes({ page: 1, page_size: 100, filters: {} }, token);
			nodes = res.items;
		} catch (err: unknown) {
			const message = err instanceof Error ? err.message : 'Failed to load hosts';
			error = message;
		} finally {
			loading = false;
		}
	}

	function handleMigrate() {
		if (!selectedNodeId || submitting || loading) return;
		onmigrate?.(selectedNodeId, pauseFirst);
	}

	function handleClose() {
		if (submitting) return;
		onclose?.();
	}
</script>

<Modal bind:open title="Migrate instance" closeDisabled={submitting} onClose={handleClose}>
{#snippet children()}
	<div class="form-fields">
		<p class="description">
			Migrate instance <strong>{vmName ? `${vmName} (${vmId})` : vmId}</strong> from host
			<code>{currentNodeId}</code> to another host. The instance is paused first and stays paused
			for the full disk and memory transfer, so it is unreachable until the transfer finishes.
			Stop-the-world migration is the only mode available in this release; live migration is not
			available.
		</p>
		<p class="docs-hint">
			Operator guidance: <code>docs/OPERATIONS.md</code> → Maintenance Windows.
			<a
				href="https://github.com/o3kio/chv/blob/main/docs/OPERATIONS.md#maintenance-windows"
				target="_blank"
				rel="noopener noreferrer">Read migration guidance</a
			>
		</p>

		{#if loading}
			<p class="loading-hint">Loading available hosts…</p>
		{:else if error}
			<div class="form-error">
				<AlertCircle size={14} />
				<span>{error}</span>
			</div>
		{:else if eligibleNodes.length === 0}
			<div class="form-error">
				No eligible target hosts available. Target hosts must be schedulable and ready to accept
				tenant workloads, and cannot be the current host ({currentNodeId}).
			</div>
		{:else}
			<div class="field">
				<label for="migrate-target-node">Target host</label>
				<select id="migrate-target-node" bind:value={selectedNodeId}>
					<option value="" disabled>Select a host…</option>
					{#each eligibleNodes as host (host.node_id)}
						<option value={host.node_id}>{host.name} ({host.node_id})</option>
					{/each}
				</select>
				<p class="field-hint">
					Only schedulable hosts ready to accept tenant workloads and other than the current host
					({currentNodeId}) are eligible.
				</p>
			</div>
			<div class="field">
				<label for="migrate-pause-first" class="checkbox-label">
					<input
						id="migrate-pause-first"
						type="checkbox"
						checked={pauseFirst}
						disabled
						aria-describedby="migrate-pause-first-warning"
					/>
					Pause-first (stop-the-world, required)
				</label>
				<div class="downtime-warning" id="migrate-pause-first-warning" role="alert">
					<AlertCircle size={14} />
					<span>
						Full-transfer downtime: during migration the instance is paused for the full disk
						and memory transfer and is unreachable for the entire migration.
					</span>
				</div>
			</div>
		{/if}
		{#if disabledReason}
			<p class="action-hint" role="status">{disabledReason}</p>
		{/if}
	</div>
{/snippet}
{#snippet footer()}
	<Button type="button" onclick={handleClose} disabled={submitting} variant="secondary">Cancel</Button>
	<Button
		type="button"
		onclick={handleMigrate}
		disabled={submitting || !selectedNodeId || loading}
		variant="primary"
	>
		{submitting ? 'Migrating…' : 'Migrate instance'}
	</Button>
{/snippet}
</Modal>

<style>
	.form-fields {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.description {
		font-size: var(--chv-text-sm);
		color: var(--shell-text-muted);
		line-height: 1.5;
		margin: 0;
	}

	.docs-hint,
	.field-hint,
	.action-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		margin: 0;
	}

	.docs-hint a {
		color: var(--shell-accent);
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.375rem;
	}

	.field label {
		font-size: var(--chv-text-xs);
		font-weight: 600;
		color: var(--shell-text-muted);
		text-transform: uppercase;
		letter-spacing: 0.06em;
	}

	.field select {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--shell-line-strong);
		border-radius: 0.25rem;
		background: var(--shell-surface);
		color: var(--shell-text);
		font-size: var(--chv-text-sm);
		outline: none;
		transition: border-color 0.15s;
	}

	.field select:focus {
		border-color: var(--shell-accent);
	}

	.loading-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
		padding: 1rem 0;
		margin: 0;
	}

	.form-error {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		background: var(--status-failed-bg);
		border: 1px solid var(--status-failed-border);
		border-radius: 0.25rem;
		color: var(--status-failed-text);
		font-size: var(--chv-text-sm);
	}

	.field .checkbox-label {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-size: var(--chv-text-sm);
		font-weight: 500;
		color: var(--shell-text);
		text-transform: none;
		letter-spacing: normal;
		cursor: pointer;
	}

	.checkbox-label input[type='checkbox'] {
		width: 1rem;
		height: 1rem;
		accent-color: var(--shell-accent);
		cursor: pointer;
	}

	.downtime-warning {
		display: flex;
		align-items: flex-start;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		background: var(--status-warning-bg);
		border: 1px solid var(--status-warning-border);
		border-radius: 0.25rem;
		color: var(--status-warning-text);
		font-size: var(--chv-text-xs);
		line-height: 1.5;
	}

	.downtime-warning :global(svg) {
		flex-shrink: 0;
		margin-top: 1px;
	}
</style>
