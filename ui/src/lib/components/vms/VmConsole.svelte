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
		restartEnabled?: boolean;
		restartDisabledReason?: string;
		restartPending?: boolean;
		onRestart?: () => void;
	}

	let {
		vmId,
		consoleUrl,
		consoleToken,
		getConsoleUrl,
		running = true,
		consoleExpiresAt,
		restartEnabled = false,
		restartDisabledReason = '',
		restartPending = false,
		onRestart
	}: Props = $props();

	let terminalEl: HTMLDivElement;
	let consoleWrapper: HTMLDivElement;
	let copied = $state(false);
	let copyTimer: ReturnType<typeof setTimeout> | undefined;
	let actionNotice = $state('');
	let isFullscreen = $state(false);
	let fullscreenAvailable = $state(true);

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

	async function handlePaste() {
		actionNotice = '';
		if (!session.connected) {
			actionNotice = 'Connect to the console before pasting.';
			return;
		}
		const clipboard = typeof navigator !== 'undefined' ? navigator.clipboard : undefined;
		if (!clipboard || typeof clipboard.readText !== 'function') {
			actionNotice = 'Paste failed: clipboard is not available in this browser.';
			return;
		}
		try {
			const text = await clipboard.readText();
			if (!text) {
				actionNotice = 'Paste skipped: clipboard is empty.';
				return;
			}
			if (!session.pasteText(text)) {
				actionNotice = 'Paste failed: console is not connected.';
			}
		} catch {
			actionNotice = 'Paste failed: clipboard access denied or unavailable.';
		}
	}

	async function handleToggleFullscreen() {
		actionNotice = '';
		if (typeof document === 'undefined' || !consoleWrapper) {
			actionNotice = 'Fullscreen is not available.';
			return;
		}
		try {
			if (document.fullscreenElement === consoleWrapper) {
				if (typeof document.exitFullscreen !== 'function') {
					actionNotice = 'Fullscreen is not available.';
					return;
				}
				await document.exitFullscreen();
			} else {
				if (typeof consoleWrapper.requestFullscreen !== 'function') {
					actionNotice = 'Fullscreen is not supported in this browser.';
					return;
				}
				await consoleWrapper.requestFullscreen();
			}
		} catch {
			actionNotice = 'Fullscreen request failed. The browser may have blocked it.';
		}
	}

	function handleFullscreenChange() {
		isFullscreen = typeof document !== 'undefined' && document.fullscreenElement === consoleWrapper;
		session.refit();
	}

	function handleFullscreenError() {
		isFullscreen = false;
		actionNotice = 'Fullscreen request failed. The browser may have blocked it.';
		session.refit();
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
		fullscreenAvailable =
			typeof consoleWrapper?.requestFullscreen === 'function' &&
			document.fullscreenEnabled !== false;
		document.addEventListener('fullscreenchange', handleFullscreenChange);
		document.addEventListener('fullscreenerror', handleFullscreenError);
	});

	onDestroy(() => {
		clearTimeout(copyTimer);
		if (typeof document !== 'undefined') {
			document.removeEventListener('fullscreenchange', handleFullscreenChange);
			document.removeEventListener('fullscreenerror', handleFullscreenError);
		}
		session.dispose();
	});
</script>

<div bind:this={consoleWrapper} class="console-wrapper">
	<VmConsoleToolbar
		{vmId}
		statusText={session.statusText}
		connected={session.connected}
		{copied}
		wsError={session.wsError}
		{actionNotice}
		fullscreen={isFullscreen}
		{fullscreenAvailable}
		{restartEnabled}
		{restartDisabledReason}
		{restartPending}
		onCopy={handleCopy}
		onPaste={handlePaste}
		onDownload={handleDownload}
		onToggleFullscreen={handleToggleFullscreen}
		{onRestart}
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

	.console-wrapper:fullscreen {
		display: flex;
		flex-direction: column;
		width: 100vw;
		height: 100vh;
		background: #000000;
		border: none;
		border-radius: 0;
	}

	.console-wrapper:fullscreen .terminal-container {
		flex: 1;
		height: auto;
		min-height: 0;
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
