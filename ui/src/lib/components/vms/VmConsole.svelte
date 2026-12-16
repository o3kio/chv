<script lang="ts">
	import { onMount, onDestroy } from 'svelte';
	import 'xterm/css/xterm.css';
	import VmConsoleToolbar from './VmConsoleToolbar.svelte';
	import { ConsoleSession, type ConsoleConnection } from './console-session.svelte.ts';

	interface Props {
		vmId: string;
		consoleUrl: string;
		/**
		 * Short-lived console ticket issued by the BFF. Passed as the
		 * WebSocket subprotocol (#660), never appended to the URL.
		 */
		consoleToken?: string;
		getConsoleUrl?: () => Promise<ConsoleConnection>;
		running?: boolean;
		consoleExpiresAt?: string;
	}

	let {
		vmId,
		consoleUrl,
		consoleToken,
		getConsoleUrl,
		running = true,
		consoleExpiresAt
	}: Props = $props();

	let terminalEl: HTMLDivElement;
	let copied = $state(false);
	let copyTimer: ReturnType<typeof setTimeout> | undefined;

	const session = new ConsoleSession({
		getVmId: () => vmId,
		getUrl: () => consoleUrl,
		getToken: () => consoleToken,
		getExpiresAt: () => consoleExpiresAt,
		getRunning: () => running,
		getConnection: () => getConsoleUrl
	});

	$effect(() => {
		session.sync();
	});

	async function handleCopy() {
		const text = session.readContent();
		try {
			await navigator.clipboard.writeText(text);
			copied = true;
			clearTimeout(copyTimer);
			copyTimer = setTimeout(() => {
				copied = false;
			}, 2000);
		} catch {
			session.writeLine('\r\n\x1b[33m[Copy failed: clipboard not available]\x1b[0m');
		}
	}

	function handleDownload() {
		const text = session.readContent();
		const timestamp = new Date().toISOString().replace(/[:.]/g, '-');
		const filename = `console-${vmId}-${timestamp}.txt`;
		const blob = new Blob([text], { type: 'text/plain' });
		const url = URL.createObjectURL(blob);
		const a = document.createElement('a');
		a.href = url;
		a.download = filename;
		a.click();
		URL.revokeObjectURL(url);
	}

	onMount(() => {
		session.attach(terminalEl);
	});

	onDestroy(() => {
		clearTimeout(copyTimer);
		session.dispose();
	});
</script>

<div class="console-wrapper">
	<VmConsoleToolbar
		{vmId}
		statusText={session.statusText}
		connected={session.connected}
		{copied}
		wsError={session.wsError}
		onCopy={handleCopy}
		onDownload={handleDownload}
		onDisconnect={() => session.disconnect()}
		onReconnect={() => session.reconnect()}
	/>
	<div bind:this={terminalEl} class="terminal-container"></div>
</div>

<style>
	.console-wrapper {
		width: 100%;
		background: var(--shell-surface);
		border-radius: var(--radius-sm);
		border: 1px solid var(--shell-line);
		overflow: hidden;
	}

	.terminal-container {
		width: 100%;
		height: min(54vh, 34rem);
		min-height: 22rem;
		padding: 0.5rem;
		background: #000000;
	}

	:global(.xterm) {
		height: 100%;
	}

	:global(.xterm-screen) {
		background: transparent !important;
	}

	:global(.xterm-viewport) {
		background: transparent !important;
	}
</style>
