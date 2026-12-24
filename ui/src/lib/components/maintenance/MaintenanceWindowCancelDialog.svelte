<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { cancelMaintenanceWindow } from '#lib/bff/maintenance.ts';
	import type { CancelMaintenanceWindowResponse } from '#lib/bff/types.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import type { MaintenanceWindowView } from '#lib/webui/maintenance.ts';

	interface Props {
		open?: boolean;
		window: MaintenanceWindowView | null;
		disabled?: boolean;
		disabledReason?: string;
		onCancelled?: (result: CancelMaintenanceWindowResponse) => void;
	}

	let {
		open = $bindable(false),
		window,
		disabled = false,
		disabledReason = '',
		onCancelled
	}: Props = $props();

	let submitting = $state(false);
	let error = $state('');

	function formatError(err: unknown, fallback: string): string {
		if (!(err instanceof Error)) return fallback;
		const code = 'code' in err && typeof err.code === 'string' ? err.code : '';
		if (code && !err.message.includes(code)) return `${code}: ${err.message}`;
		return err.message || fallback;
	}

	function close() {
		if (submitting) return;
		open = false;
		error = '';
	}

	async function confirm() {
		if (!window || submitting || disabled) return;
		submitting = true;
		error = '';
		const windowId = window.window_id;
		const label = window.reason || windowId;
		try {
			const result = await mutateWithRefresh(
				() => cancelMaintenanceWindow({ window_id: windowId }, getStoredToken() ?? undefined),
				{
					patterns: ['maintenance:', 'nodes:'],
					skipOperationNormalization: true,
					throwOnRefreshFailure: true,
					successMessage: 'Maintenance window cancelled',
					errorMessage: 'Failed to cancel maintenance window',
					operation: {
						action: 'cancel_maintenance_window',
						actionLabel: 'Cancel maintenance window',
						targetKind: 'maintenance_window',
						targetId: windowId,
						targetLabel: label
					}
				}
			);
			open = false;
			onCancelled?.(result);
		} catch (err) {
			error = formatError(err, 'Failed to cancel maintenance window');
		} finally {
			submitting = false;
		}
	}

	$effect(() => {
		if (!open) error = '';
	});
</script>

<Modal
	bind:open
	title="Cancel maintenance window?"
	description="The window stays visible with its terminal cancelled status."
	closeDisabled={submitting}
	onClose={close}
>
	<div class="cancel-body">
		{#if window}
			<div class="window-summary">
				<p class="summary-title">{window.reason || window.window_id}</p>
				<p class="summary-meta">
					Scope: {window.scopeKind || 'unknown'} · {window.scopeLabel}
				</p>
				<p class="summary-meta">Starts: {window.startsAt} · Ends: {window.endsAt}</p>
				<p class="summary-meta">Status: {window.status}</p>
			</div>
		{/if}
		<p class="record-note">
			Cancelling changes only this window record. It does not exit maintenance, resume scheduling,
			cancel a re-home plan, stop or restart instances, or change any host or workload state.
		</p>
		{#if disabled && disabledReason}
			<p class="hint" role="status">{disabledReason}</p>
		{/if}
		{#if error}
			<div class="form-error" role="alert">{error}</div>
		{/if}
	</div>

	{#snippet footer()}
		<Button variant="secondary" onclick={close} disabled={submitting}>Keep window</Button>
		<Button
			variant="danger"
			onclick={confirm}
			disabled={!window || disabled || submitting}
			loading={submitting}
		>
			{submitting ? 'Cancelling…' : 'Cancel window'}
		</Button>
	{/snippet}
</Modal>

<style>
	.cancel-body {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}
	.window-summary {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--shell-line);
		border-radius: 0.25rem;
		background: var(--shell-surface-muted);
	}
	.summary-title {
		margin: 0 0 0.25rem;
		font-size: var(--chv-text-sm);
		font-weight: 600;
		color: var(--shell-text);
	}
	.summary-meta,
	.record-note,
	.hint {
		margin: 0.15rem 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		line-height: 1.45;
	}
	.hint {
		color: var(--shell-text-muted);
	}
	.form-error {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--chv-color-danger, #b91c1c);
		border-radius: 0.25rem;
		color: var(--chv-color-danger, #b91c1c);
		font-size: var(--chv-text-sm);
	}
</style>
