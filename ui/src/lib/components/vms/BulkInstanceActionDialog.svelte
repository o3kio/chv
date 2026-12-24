<script lang="ts">
	import Modal from '#lib/components/primitives/Modal.svelte';
	import Button from '#lib/components/primitives/Button.svelte';
	import { AlertTriangle } from 'lucide-svelte';
	import { bulkActionMeta, instanceCountLabel, type VmBulkPreflight } from '#lib/webui/vm-bulk-actions.ts';

	interface Props {
		open: boolean;
		preflight: VmBulkPreflight | null;
		migrateTargetNodeId?: string | null;
		migrateTargetLabel?: string | null;
		snapshotName?: string;
		snapshotNameError?: string | null;
		submitting?: boolean;
		onSnapshotNameChange?: (value: string) => void;
		onConfirm: () => void;
		onCancel: () => void;
	}

	let {
		open,
		preflight,
		migrateTargetNodeId = null,
		migrateTargetLabel = null,
		snapshotName = '',
		snapshotNameError = null,
		submitting = false,
		onSnapshotNameChange = () => {},
		onConfirm,
		onCancel
	}: Props = $props();

	const meta = $derived(preflight ? bulkActionMeta(preflight.action) : null);
	const eligible = $derived(preflight?.eligible ?? []);
	const skipped = $derived(preflight?.skipped ?? []);
	const isSnapshot = $derived(preflight?.action === 'snapshot');
	const isMigrate = $derived(preflight?.action === 'migrate');
	const snapshotNameInvalid = $derived(
		isSnapshot && (Boolean(snapshotNameError) || snapshotName.trim().length === 0)
	);
	const migrateTargetInvalid = $derived(isMigrate && !migrateTargetNodeId?.trim());
	const canSubmit = $derived(
		eligible.length > 0 && !submitting && !snapshotNameInvalid && !migrateTargetInvalid
	);
	const title = $derived(
		preflight && meta
			? `${meta.actionLabel} for ${instanceCountLabel(preflight.selectedCount)}?`
			: 'Confirm bulk instance action'
	);
	const confirmLabel = $derived(
		preflight && meta
			? `${meta.verb} ${instanceCountLabel(eligible.length)}`
			: 'Confirm'
	);
	const targetLabel = $derived(migrateTargetLabel || migrateTargetNodeId || 'Not selected');

	function handleSnapshotInput(event: Event): void {
		const target = event.currentTarget as HTMLInputElement | null;
		onSnapshotNameChange(target?.value ?? '');
	}
</script>

<Modal
	{open}
	width="wide"
	closeDisabled={submitting}
	initialFocus="#bulk-confirm-cancel"
	onClose={onCancel}
>
	{#snippet header({ titleId })}
		<div class="flex items-center gap-3">
			<AlertTriangle class="h-5 w-5 shrink-0 text-warning" aria-hidden="true" />
			<h2 id={titleId} class="text-base font-semibold text-(--shell-text)">{title}</h2>
		</div>
	{/snippet}

	{#if preflight && meta}
		<div class="space-y-3 text-(length:--chv-text-sm) text-(--shell-text-secondary)" data-testid="bulk-action-dialog">
			<div class="rounded-sm border border-(--color-warning, #b45309) bg-(--content-surface-muted) p-3">
				<p class="m-0 font-medium text-(--shell-text)">Review before submitting</p>
				<p class="m-0 mt-1" data-testid="bulk-dialog-warning">{meta.warning}</p>
			</div>

			<p class="m-0" data-testid="bulk-dialog-scope">
				Page scope: only the {instanceCountLabel(preflight.selectedCount)} explicitly selected on this
				page. Unselected instances, other pages, and all matching instances are not affected.
			</p>

			{#if isMigrate}
				<div
					class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-3"
					data-testid="bulk-migrate-target-summary"
				>
					<p class="m-0 font-semibold text-(--shell-text)">Target host</p>
					<p class="m-0 mt-1 break-words">{targetLabel}</p>
					<p class="m-0 mt-1 text-(length:--chv-text-xs) text-(--shell-text-muted)">
						The selected target is used for every eligible instance. There is no fallback to another
						host and no live migration.
					</p>
				</div>
			{/if}

			{#if isSnapshot}
				<div class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-3">
					<label for="bulk-snapshot-name" class="block text-(length:--chv-text-sm) font-medium text-(--shell-text)">
						Snapshot name (shared by every target)
					</label>
					<input
						id="bulk-snapshot-name"
						type="text"
						class="mt-1 w-full rounded-sm border border-(--shell-line) bg-(--shell-surface) px-2 py-1.5 text-(length:--chv-text-sm) text-(--shell-text)"
						value={snapshotName}
						disabled={submitting}
						aria-invalid={Boolean(snapshotNameError)}
						aria-describedby={snapshotNameError
							? 'bulk-snapshot-name-hint bulk-snapshot-name-error'
							: 'bulk-snapshot-name-hint'}
						oninput={handleSnapshotInput}
						data-testid="bulk-snapshot-name-input"
					/>
					<p id="bulk-snapshot-name-hint" class="m-0 mt-1 text-(length:--chv-text-xs) text-(--shell-text-muted)">
						The same explicit name is sent to every eligible instance. No per-instance suffix,
						description, or include-memory option is added.
					</p>
					{#if snapshotNameError}
						<p
							id="bulk-snapshot-name-error"
							class="m-0 mt-1 text-(length:--chv-text-xs) text-danger"
							role="alert"
							data-testid="bulk-snapshot-name-error"
						>
							{snapshotNameError}
						</p>
					{/if}
				</div>
			{/if}

			<div class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-3">
				<p class="m-0 font-semibold text-(--shell-text)">
					Eligible — {instanceCountLabel(eligible.length)} will receive one request each
				</p>
				{#if eligible.length > 0}
					<ul class="m-0 mt-1 list-disc space-y-1 pl-5" data-testid="bulk-dialog-eligible">
						{#each eligible as item (item.vmId)}
							<li class="break-words">
								{item.name}
								<code class="text-(length:--chv-text-xs) text-(--shell-text-muted)">{item.vmId}</code>
							</li>
						{/each}
					</ul>
				{:else}
					<p class="m-0 mt-1 text-(length:--chv-text-xs)" data-testid="bulk-dialog-no-eligible">
						No selected instance is eligible for {meta.actionLabel.toLowerCase()}.
					</p>
				{/if}
			</div>

			{#if skipped.length > 0}
				<div class="rounded-sm border border-(--shell-line) bg-(--shell-surface-muted) p-3">
					<p class="m-0 font-semibold text-(--shell-text)">
						Skipped — {instanceCountLabel(skipped.length)} will not be submitted
					</p>
					<ul class="m-0 mt-1 list-disc space-y-1 pl-5" data-testid="bulk-dialog-skipped">
						{#each skipped as item (item.vmId)}
							<li class="break-words">
								{item.name}
								<code class="text-(length:--chv-text-xs) text-(--shell-text-muted)">{item.vmId}</code>
								— {item.reason}
							</li>
						{/each}
					</ul>
				</div>
			{/if}

			<p class="m-0 text-(length:--chv-text-xs) text-(--shell-text-muted)" data-testid="bulk-dialog-stop-note">
				Stopping submissions prevents queued requests from being sent. In-flight requests and accepted
				tasks continue and are not cancelled by this action. Accepted work is not complete until its task
				reaches a terminal state.
			</p>
		</div>
	{:else}
		<p class="text-(length:--chv-text-sm) text-(--shell-text-secondary)">
			The selection changed. Review the selected instances before submitting.
		</p>
	{/if}

	{#snippet footer()}
		<Button
			id="bulk-confirm-cancel"
			variant="secondary"
			size="sm"
			disabled={submitting}
			onclick={onCancel}
			data-testid="bulk-confirm-cancel"
		>
			Cancel
		</Button>
		<Button
			variant={preflight?.action === 'shutdown' || preflight?.action === 'delete' ? 'danger' : 'primary'}
			size="sm"
			disabled={!canSubmit}
			onclick={onConfirm}
			data-testid="bulk-confirm-submit"
		>
			{confirmLabel}
		</Button>
	{/snippet}
</Modal>
