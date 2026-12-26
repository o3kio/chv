<script lang="ts">
	import {
		PlugZap,
		Unplug,
		Copy,
		Check,
		Download,
		ClipboardPaste,
		Maximize,
		Minimize,
		RotateCcw
	} from 'lucide-svelte';

	const RESTART_SCOPE_NOTE =
		'VMM-level restart (RebootVm). May interrupt a running guest. Not Ctrl-Alt-Del.';

	interface Props {
		vmId: string;
		statusText: string;
		connected: boolean;
		copied: boolean;
		wsError: string;
		actionNotice?: string;
		fullscreen?: boolean;
		fullscreenAvailable?: boolean;
		restartEnabled?: boolean;
		restartDisabledReason?: string;
		restartPending?: boolean;
		onCopy: () => void;
		onDownload: () => void;
		onPaste?: () => void;
		onToggleFullscreen?: () => void;
		onRestart?: () => void;
		onDisconnect: () => void;
		onReconnect: () => void;
	}

	let {
		vmId,
		statusText,
		connected,
		copied,
		wsError,
		actionNotice = '',
		fullscreen = false,
		fullscreenAvailable = true,
		restartEnabled = false,
		restartDisabledReason = '',
		restartPending = false,
		onCopy,
		onDownload,
		onPaste,
		onToggleFullscreen,
		onRestart,
		onDisconnect,
		onReconnect
	}: Props = $props();

	const restartTitle = $derived(
		restartPending
			? `Restart in progress. ${RESTART_SCOPE_NOTE}`
			: restartDisabledReason
				? `${restartDisabledReason}. ${RESTART_SCOPE_NOTE}`
				: RESTART_SCOPE_NOTE
	);
</script>

{#if wsError}
	<div class="console-error">{wsError}</div>
{/if}
{#if actionNotice}
	<div class="console-notice" role="status" aria-live="polite" data-testid="console-action-notice">
		{actionNotice}
	</div>
{/if}
<div class="console-toolbar">
	<div class="toolbar-left">
		<span class="console-status">
			<span class="status-dot" class:connected></span>
			{statusText}
		</span>
		<span class="console-meta">Instance {vmId}</span>
	</div>
	<div class="toolbar-right">
		{#if onRestart}
			<button
				type="button"
				class="toolbar-btn restart-btn"
				title={restartTitle}
				aria-label="Restart instance"
				disabled={!restartEnabled || restartPending}
				onclick={() => {
					if (restartEnabled && !restartPending) onRestart?.();
				}}
				data-testid="console-restart-button"
			>
				<RotateCcw size={14} aria-hidden="true" />
				<span>{restartPending ? 'Restarting…' : 'Restart instance'}</span>
			</button>
		{/if}
		<button
			type="button"
			class="toolbar-btn"
			title="Copy terminal contents"
			aria-label={copied ? 'Terminal contents copied' : 'Copy terminal contents'}
			onclick={onCopy}
		>
			{#if copied}
				<Check size={14} />
			{:else}
				<Copy size={14} />
			{/if}
		</button>
		<button
			type="button"
			class="toolbar-btn"
			title={connected ? 'Paste from clipboard' : 'Connect to paste from clipboard'}
			aria-label="Paste from clipboard"
			disabled={!connected}
			onclick={onPaste}
		>
			<ClipboardPaste size={14} />
		</button>
		<button
			type="button"
			class="toolbar-btn"
			title="Download terminal contents"
			aria-label="Download terminal contents"
			onclick={onDownload}
		>
			<Download size={14} />
		</button>
		<button
			type="button"
			class="toolbar-btn"
			title={!fullscreenAvailable
				? 'Fullscreen is not supported in this browser'
				: fullscreen
					? 'Exit fullscreen'
					: 'Enter fullscreen'}
			aria-label={fullscreen ? 'Exit fullscreen' : 'Enter fullscreen'}
			disabled={!fullscreenAvailable}
			onclick={onToggleFullscreen}
		>
			{#if fullscreen}
				<Minimize size={14} />
			{:else}
				<Maximize size={14} />
			{/if}
		</button>
		{#if statusText !== 'Refreshing token...'}
			{#if connected}
				<button
					type="button"
					class="toolbar-btn"
					title="Disconnect"
					aria-label="Disconnect from console"
					onclick={onDisconnect}
				>
					<Unplug size={14} />
				</button>
			{:else}
				<button
					type="button"
					class="toolbar-btn"
					title="Reconnect"
					aria-label="Reconnect to console"
					onclick={onReconnect}
				>
					<PlugZap size={14} />
				</button>
			{/if}
		{/if}
	</div>
</div>

<style>
	.console-toolbar {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding: 0.45rem 0.65rem;
		background: var(--shell-surface-muted);
		border-bottom: 1px solid var(--shell-line);
		font-size: var(--chv-text-xs);
	}

	.toolbar-left {
		display: flex;
		align-items: center;
		gap: 0.6rem;
	}

	.toolbar-right {
		display: flex;
		align-items: center;
		gap: 0.2rem;
	}

	.console-status {
		display: flex;
		align-items: center;
		gap: 0.4rem;
		color: var(--shell-text-secondary);
	}

	.status-dot {
		width: 8px;
		height: 8px;
		border-radius: 50%;
		background: var(--color-danger);
	}

	.status-dot.connected {
		background: var(--color-success);
	}

	.console-meta {
		color: var(--shell-text-muted);
		font-family: var(--chv-font-mono);
	}

	.toolbar-btn {
		display: flex;
		align-items: center;
		justify-content: center;
		width: 1.75rem;
		height: 1.75rem;
		padding: 0;
		background: transparent;
		border: 1px solid transparent;
		border-radius: var(--radius-xs);
		color: var(--shell-text-secondary);
		cursor: pointer;
		transition:
			background 120ms ease,
			border-color 120ms ease,
			color 120ms ease;
	}

	.restart-btn {
		gap: 0.3rem;
		width: auto;
		padding: 0 0.5rem;
		white-space: nowrap;
	}

	.toolbar-btn:hover:not(:disabled) {
		background: var(--shell-accent-soft);
		border-color: var(--shell-accent);
		color: var(--shell-text);
	}

	.toolbar-btn:disabled {
		opacity: 0.45;
		cursor: not-allowed;
	}

	.console-error {
		padding: 0.5rem 0.75rem;
		background: var(--color-danger-light);
		border-bottom: 1px solid var(--color-danger);
		color: var(--color-danger-dark);
		font-size: var(--chv-text-xs);
	}

	.console-notice {
		padding: 0.5rem 0.75rem;
		background: var(--shell-surface-muted);
		border-bottom: 1px solid var(--shell-line);
		color: var(--shell-text-secondary);
		font-size: var(--chv-text-xs);
	}
</style>
