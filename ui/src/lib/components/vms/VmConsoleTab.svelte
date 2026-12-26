<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { Terminal } from 'lucide-svelte';
	import RestartInstanceDialog from './RestartInstanceDialog.svelte';
	import OperationOutcomeNotice from './OperationOutcomeNotice.svelte';
	import { operationOutcomes } from '#lib/stores/operation-outcome.svelte.ts';
	import type { InstanceActionDefinition } from '#lib/api/types.ts';
	import type { VmLifecycleActionResult } from '#lib/webui/vm-detail-actions.ts';

	interface ConsoleConnection {
		url: string;
		token: string;
	}

	interface Props {
		vmId: string;
		vmName?: string;
		consoleLoading: boolean;
		liveConsoleUrl: string | undefined;
		liveConsoleToken: string | undefined;
		VmConsoleComponent: typeof import('#lib/components/vms/VmConsole.svelte').default | null;
		running: boolean;
		getConsoleUrl: () => Promise<ConsoleConnection>;
		consoleExpiresAt?: string;
		restartAction?: InstanceActionDefinition | null;
		onRestart?: () => Promise<VmLifecycleActionResult>;
	}

	let {
		vmId,
		vmName = '',
		consoleLoading,
		liveConsoleUrl,
		liveConsoleToken,
		VmConsoleComponent,
		running,
		getConsoleUrl,
		consoleExpiresAt,
		restartAction = null,
		onRestart
	}: Props = $props();

	let restartDialogOpen = $state(false);
	let restartSubmitting = $state(false);
	let restartOpening = false;
	let restartOutcomeKey = $state<string | null>(null);
	let restartOutcomeOperationId = $state<string | null>(null);
	let restartError = $state('');

	const restartInstanceName = $derived(vmName || vmId);
	const restartOutcome = $derived(
		restartOutcomeOperationId
			? operationOutcomes.byOperationId(restartOutcomeOperationId)
			: restartOutcomeKey
				? operationOutcomes.byKey(restartOutcomeKey)
				: undefined
	);
	const canRestart = $derived(Boolean(restartAction?.enabled) && !restartSubmitting);
	const restartDisabledReason = $derived(
		restartAction?.disabledReason ?? (restartAction ? '' : 'Restart is unavailable')
	);
	const restartPending = $derived(restartSubmitting || Boolean(restartAction?.pending));

	async function openRestartDialog() {
		if (restartOpening || !canRestart || !onRestart) return;
		restartOpening = true;
		try {
			if (
				typeof document !== 'undefined' &&
				document.fullscreenElement &&
				typeof document.exitFullscreen === 'function'
			) {
				try {
					await document.exitFullscreen();
				} catch {
					// Never open a modal outside an active fullscreen element.
				}
				if (document.fullscreenElement) return;
			}
			if (!canRestart || !onRestart) return;
			restartError = '';
			restartOutcomeKey = null;
			restartOutcomeOperationId = null;
			restartDialogOpen = true;
		} finally {
			restartOpening = false;
		}
	}

	function cancelRestartDialog() {
		restartDialogOpen = false;
		if (!restartSubmitting) restartError = '';
	}

	async function handleRestartConfirm(): Promise<boolean> {
		if (restartSubmitting || !onRestart || !canRestart) return false;
		restartSubmitting = true;
		restartError = '';
		restartOutcomeKey = null;
		restartOutcomeOperationId = null;
		try {
			const result = await onRestart();
			if (result.outcomeKey) restartOutcomeKey = result.outcomeKey;
			if (result.taskId) restartOutcomeOperationId = result.taskId;
			if (result.ok) {
				restartDialogOpen = false;
				return true;
			}
			if (!result.outcomeKey && !result.taskId) {
				restartError =
					'Restart failed before a task could be confirmed. Check instance state and task history before retrying.';
			}
			return false;
		} catch (err) {
			restartError =
				err instanceof Error && err.message
					? err.message
					: 'Restart request failed before a task could be confirmed.';
			return false;
		} finally {
			restartSubmitting = false;
		}
	}
</script>

<SectionCard title="Serial console" icon={Terminal}>
	{#if restartOutcome && !restartDialogOpen}
		<OperationOutcomeNotice entry={restartOutcome} fallbackTarget={restartInstanceName} />
	{/if}
	{#if restartError && !restartDialogOpen}
		<div class="console-restart-error" role="alert" data-testid="console-restart-error">
			{restartError}
		</div>
	{/if}
	{#if consoleLoading}
		<p class="empty-hint">Connecting to the serial console...</p>
	{:else if liveConsoleUrl && VmConsoleComponent}
		<VmConsoleComponent
			{vmId}
			consoleUrl={liveConsoleUrl}
			consoleToken={liveConsoleToken}
			{running}
			{getConsoleUrl}
			consoleExpiresAt={consoleExpiresAt}
			restartEnabled={canRestart}
			{restartDisabledReason}
			{restartPending}
			onRestart={onRestart ? () => void openRestartDialog() : undefined}
		/>
	{:else if liveConsoleUrl}
		<p class="empty-hint">Loading console workspace...</p>
	{:else}
		<p class="empty-hint">Console is unavailable. The instance state may prevent access.</p>
	{/if}
</SectionCard>

<RestartInstanceDialog
	bind:open={restartDialogOpen}
	instanceName={restartInstanceName}
	instanceId={vmId}
	outcome={restartOutcome ?? null}
	error={restartError}
	pending={restartPending}
	disabledReason={restartDisabledReason}
	onConfirm={handleRestartConfirm}
	onCancel={cancelRestartDialog}
/>

<style>
	.empty-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		text-align: center;
		padding: 1rem 0;
	}

	.console-restart-error {
		margin-bottom: 0.5rem;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: var(--radius-xs);
		background: var(--color-danger-light);
		color: var(--color-danger-dark);
		font-size: var(--chv-text-xs);
	}
</style>
