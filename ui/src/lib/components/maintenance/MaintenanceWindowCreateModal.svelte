<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { getStoredToken } from '#lib/api/client.ts';
	import { createMaintenanceWindow } from '#lib/bff/maintenance.ts';
	import type { CreateMaintenanceWindowResponse } from '#lib/bff/types.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import {
		validateMaintenanceWindowForm,
		type MaintenanceWindowFormErrors
	} from '#lib/webui/maintenance.ts';

	interface HostOption {
		node_id: string;
		name: string;
	}

	interface Props {
		open?: boolean;
		hosts: HostOption[];
		hostsError?: boolean;
		disabled?: boolean;
		disabledReason?: string;
		onCreated?: (result: CreateMaintenanceWindowResponse) => void;
	}

	let {
		open = $bindable(false),
		hosts,
		hostsError = false,
		disabled = false,
		disabledReason = '',
		onCreated
	}: Props = $props();

	let reason = $state('');
	let scopeId = $state('');
	let startsAt = $state('');
	let endsAt = $state('');
	let errors = $state<MaintenanceWindowFormErrors>({});
	let formError = $state('');
	let submitting = $state(false);

	const canSubmit = $derived(!disabled && !submitting && hosts.length > 0);

	function reset() {
		reason = '';
		scopeId = '';
		startsAt = '';
		endsAt = '';
		errors = {};
		formError = '';
	}

	function formatError(err: unknown, fallback: string): string {
		if (!(err instanceof Error)) return fallback;
		const code = 'code' in err && typeof err.code === 'string' ? err.code : '';
		if (code && !err.message.includes(code)) return `${code}: ${err.message}`;
		return err.message || fallback;
	}

	function close() {
		if (submitting) return;
		open = false;
		reset();
	}

	async function handleSubmit(event?: Event) {
		event?.preventDefault();
		if (!canSubmit) return;
		formError = '';
		const validation = validateMaintenanceWindowForm({ reason, scopeId, startsAt, endsAt });
		errors = validation.errors;
		if (!validation.ok || !validation.startsAt || !validation.endsAt) return;

		submitting = true;
		const payload = {
			reason: reason.trim(),
			scope_kind: 'node' as const,
			scope_id: scopeId.trim(),
			starts_at: validation.startsAt,
			ends_at: validation.endsAt
		};
		try {
			const result = await mutateWithRefresh(
				() => createMaintenanceWindow(payload, getStoredToken() ?? undefined),
				{
					patterns: ['maintenance:', 'nodes:'],
					skipOperationNormalization: true,
					throwOnRefreshFailure: true,
					successMessage: 'Maintenance window created',
					errorMessage: 'Failed to create maintenance window',
					operation: {
						action: 'create_maintenance_window',
						actionLabel: 'Create maintenance window',
						targetKind: 'maintenance_window',
						targetId: payload.scope_id,
						targetLabel: payload.reason
					}
				}
			);
			open = false;
			onCreated?.(result);
			reset();
		} catch (err) {
			formError = formatError(err, 'Failed to create maintenance window');
		} finally {
			submitting = false;
		}
	}

	$effect(() => {
		if (!open) reset();
	});
</script>

<Modal
	bind:open
	title="Create maintenance window"
	description="Record planned maintenance for one host."
	width="wide"
	closeDisabled={submitting}
	onClose={close}
>
	<form id="create-maintenance-window-form" onsubmit={handleSubmit} class="window-form">
		<p class="coordination-note">
			Windows are coordination records. Creating or cancelling a window does not put a host into
			maintenance, pause scheduling, drain, stop, or move instances.
		</p>
		{#if disabled && disabledReason}
			<p class="hint" role="status">{disabledReason}</p>
		{/if}
		{#if hostsError}
			<p class="hint" role="alert">Hosts could not be loaded; reload before creating a window.</p>
		{/if}
		{#if formError}
			<div class="form-error" role="alert">{formError}</div>
		{/if}

		<label class="field" for="maintenance-reason">
			<span>Reason / description</span>
			<input
				id="maintenance-reason"
				bind:value={reason}
				placeholder="e.g. kernel upgrade"
				disabled={submitting || disabled}
				aria-invalid={errors.reason ? 'true' : undefined}
			/>
		</label>
		{#if errors.reason}<p class="field-error" role="alert">{errors.reason}</p>{/if}

		<label class="field" for="maintenance-scope">
			<span>Host</span>
			<select
				id="maintenance-scope"
				bind:value={scopeId}
				disabled={submitting || disabled || hosts.length === 0}
				aria-invalid={errors.scopeId ? 'true' : undefined}
			>
				<option value="">
					{hostsError
						? 'Hosts could not be loaded'
						: hosts.length === 0
							? 'No live hosts available'
							: 'Select a host'}
				</option>
				{#each hosts as host (host.node_id)}
					<option value={host.node_id}>{host.name} ({host.node_id})</option>
				{/each}
			</select>
		</label>
		{#if errors.scopeId}<p class="field-error" role="alert">{errors.scopeId}</p>{/if}

		<div class="time-grid">
			<label class="field" for="maintenance-starts-at">
				<span>Start (UTC)</span>
				<input
					id="maintenance-starts-at"
					type="datetime-local"
					step="1"
					bind:value={startsAt}
					disabled={submitting || disabled}
					aria-invalid={errors.startsAt ? 'true' : undefined}
				/>
			</label>
			<label class="field" for="maintenance-ends-at">
				<span>End (UTC)</span>
				<input
					id="maintenance-ends-at"
					type="datetime-local"
					step="1"
					bind:value={endsAt}
					disabled={submitting || disabled}
					aria-invalid={errors.endsAt ? 'true' : undefined}
				/>
			</label>
		</div>
		<p class="hint">Times are interpreted and submitted as UTC.</p>
		{#if errors.startsAt}<p class="field-error" role="alert">{errors.startsAt}</p>{/if}
		{#if errors.endsAt}<p class="field-error" role="alert">{errors.endsAt}</p>{/if}
	</form>

	{#snippet footer()}
		<Button variant="secondary" onclick={close} disabled={submitting}>Cancel</Button>
		<Button
			variant="primary"
			type="submit"
			form="create-maintenance-window-form"
			disabled={!canSubmit}
			loading={submitting}
		>
			{submitting ? 'Creating…' : 'Create window'}
		</Button>
	{/snippet}
</Modal>

<style>
	.window-form {
		display: flex;
		flex-direction: column;
		gap: 0.65rem;
	}
	.coordination-note {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--shell-line);
		border-radius: 0.25rem;
		background: var(--shell-surface-muted);
		font-size: var(--chv-text-xs);
		color: var(--shell-text-secondary);
		line-height: 1.45;
	}
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.field input,
	.field select {
		height: 2.25rem;
		padding: 0 0.5rem;
		border: 1px solid var(--chv-color-neutral-300);
		border-radius: 0.25rem;
		background: var(--bg-surface);
		color: var(--shell-text);
		font-size: var(--chv-text-sm);
	}
	.time-grid {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.65rem;
	}
	.hint,
	.field-error {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	.field-error {
		color: var(--chv-color-danger, #b91c1c);
	}
	.form-error {
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--chv-color-danger, #b91c1c);
		border-radius: 0.25rem;
		color: var(--chv-color-danger, #b91c1c);
		font-size: var(--chv-text-sm);
	}
	@media (max-width: 560px) {
		.time-grid {
			grid-template-columns: 1fr;
		}
	}
</style>
