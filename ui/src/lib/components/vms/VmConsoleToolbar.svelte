<script lang="ts">
	import { PlugZap, Unplug, Copy, Check, Download } from 'lucide-svelte';

	interface Props {
		vmId: string;
		statusText: string;
		connected: boolean;
		copied: boolean;
		wsError: string;
		onCopy: () => void;
		onDownload: () => void;
		onDisconnect: () => void;
		onReconnect: () => void;
	}

	let {
		vmId,
		statusText,
		connected,
		copied,
		wsError,
		onCopy,
		onDownload,
		onDisconnect,
		onReconnect
	}: Props = $props();
</script>

{#if wsError}
	<div class="console-error">{wsError}</div>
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
			title="Download terminal contents"
			aria-label="Download terminal contents"
			onclick={onDownload}
		>
			<Download size={14} />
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

	.toolbar-btn:hover {
		background: var(--shell-accent-soft);
		border-color: var(--shell-accent);
		color: var(--shell-text);
	}

	.console-error {
		padding: 0.5rem 0.75rem;
		background: var(--color-danger-light);
		border-bottom: 1px solid var(--color-danger);
		color: var(--color-danger-dark);
		font-size: var(--chv-text-xs);
	}
</style>
