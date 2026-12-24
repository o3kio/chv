import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const xtermMock = vi.hoisted(() => {
	const state = {
		onData: undefined as ((data: string) => void) | undefined,
		bracketedPasteMode: false,
		pasteCalls: [] as string[],
		terminals: [] as Array<{ writeln: ReturnType<typeof vi.fn> }>,
		fitAddons: [] as Array<{ fit: ReturnType<typeof vi.fn> }>
	};

	class MockTerminal {
		buffer = { active: { length: 0, getLine: () => null } };
		writeln = vi.fn();
		write = vi.fn();
		clear = vi.fn();
		loadAddon = vi.fn();
		open = vi.fn();
		dispose = vi.fn();

		constructor() {
			state.terminals.push(this);
		}

		onData(callback: (data: string) => void) {
			state.onData = callback;
			return { dispose: () => {} };
		}

		onResize() {
			return { dispose: () => {} };
		}

		paste(text: string) {
			state.pasteCalls.push(text);
			const prepared = text.replace(/\r?\n/g, '\r');
			const payload = state.bracketedPasteMode
				? `\x1b[200~${prepared}\x1b[201~`
				: prepared;
			state.onData?.(payload);
		}
	}

	class MockFitAddon {
		fit = vi.fn();

		constructor() {
			state.fitAddons.push(this);
		}
	}

	return { state, MockTerminal, MockFitAddon };
});

vi.mock('xterm', () => ({ Terminal: xtermMock.MockTerminal }));
vi.mock('xterm-addon-fit', () => ({ FitAddon: xtermMock.MockFitAddon }));

import { ConsoleSession } from './console-session.svelte.ts';
import VmConsole from './VmConsole.svelte';

class FakeWebSocket {
	static CONNECTING = 0;
	static OPEN = 1;
	static CLOSING = 2;
	static CLOSED = 3;

	readyState = FakeWebSocket.CONNECTING;
	onopen: (() => void) | null = null;
	onmessage: ((event: MessageEvent) => void) | null = null;
	onclose: (() => void) | null = null;
	onerror: (() => void) | null = null;
	sent: string[] = [];

	constructor(
		readonly url: string,
		readonly protocols?: string | string[]
	) {
		webSockets.push(this);
	}

	send(data: string) {
		this.sent.push(data);
	}

	close() {
		this.readyState = FakeWebSocket.CLOSED;
	}

	simulateOpen() {
		this.readyState = FakeWebSocket.OPEN;
		this.onopen?.();
	}
}

let webSockets: FakeWebSocket[] = [];
let fullscreenElement: Element | null = null;
let originalRequestFullscreen: PropertyDescriptor | undefined;
let originalExitFullscreen: PropertyDescriptor | undefined;
let originalFullscreenElement: PropertyDescriptor | undefined;
let originalFullscreenEnabled: PropertyDescriptor | undefined;
let originalClipboard: PropertyDescriptor | undefined;

function setupFullscreen(options: { rejectRequest?: boolean } = {}) {
	Object.defineProperty(document, 'fullscreenElement', {
		configurable: true,
		get: () => fullscreenElement
	});
	Object.defineProperty(document, 'fullscreenEnabled', { configurable: true, value: true });
	const request = options.rejectRequest
		? vi.fn().mockRejectedValue(new Error('blocked'))
		: vi.fn(async function (this: HTMLElement) {
				fullscreenElement = this;
			});
	const exit = vi.fn(async () => {
		fullscreenElement = null;
	});
	Object.defineProperty(HTMLElement.prototype, 'requestFullscreen', {
		configurable: true,
		writable: true,
		value: request
	});
	Object.defineProperty(document, 'exitFullscreen', {
		configurable: true,
		writable: true,
		value: exit
	});
	return { request, exit };
}

function setClipboard(value: unknown) {
	Object.defineProperty(navigator, 'clipboard', {
		configurable: true,
		value
	});
}

async function renderConnectedConsole() {
	const utils = render(VmConsole, {
		props: {
			vmId: 'vm-1',
			consoleUrl: '/ws/console',
			consoleToken: 'short-lived-ticket',
			running: true
		}
	});
	await waitFor(() => expect(webSockets).toHaveLength(1));
	webSockets[0].simulateOpen();
	await tick();
	return utils;
}

describe('VmConsole paste and fullscreen ergonomics', () => {
	beforeEach(() => {
		webSockets = [];
		fullscreenElement = null;
		xtermMock.state.onData = undefined;
		xtermMock.state.bracketedPasteMode = false;
		xtermMock.state.pasteCalls = [];
		xtermMock.state.terminals = [];
		xtermMock.state.fitAddons = [];
		originalRequestFullscreen = Object.getOwnPropertyDescriptor(
			HTMLElement.prototype,
			'requestFullscreen'
		);
		originalExitFullscreen = Object.getOwnPropertyDescriptor(document, 'exitFullscreen');
		originalFullscreenElement = Object.getOwnPropertyDescriptor(document, 'fullscreenElement');
		originalFullscreenEnabled = Object.getOwnPropertyDescriptor(document, 'fullscreenEnabled');
		originalClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard');

		vi.stubGlobal('WebSocket', FakeWebSocket);
		vi.stubGlobal(
			'ResizeObserver',
			class {
				observe = vi.fn();
				disconnect = vi.fn();
			}
		);
	});

	afterEach(() => {
		cleanup();
		vi.restoreAllMocks();
		vi.unstubAllGlobals();
		if (originalRequestFullscreen) {
			Object.defineProperty(HTMLElement.prototype, 'requestFullscreen', originalRequestFullscreen);
		} else {
			delete (HTMLElement.prototype as unknown as Record<string, unknown>).requestFullscreen;
		}
		if (originalExitFullscreen) {
			Object.defineProperty(document, 'exitFullscreen', originalExitFullscreen);
		} else {
			delete (document as unknown as Record<string, unknown>).exitFullscreen;
		}
		if (originalFullscreenElement) {
			Object.defineProperty(document, 'fullscreenElement', originalFullscreenElement);
		} else {
			delete (document as unknown as Record<string, unknown>).fullscreenElement;
		}
		if (originalFullscreenEnabled) {
			Object.defineProperty(document, 'fullscreenEnabled', originalFullscreenEnabled);
		} else {
			delete (document as unknown as Record<string, unknown>).fullscreenEnabled;
		}
		if (originalClipboard) {
			Object.defineProperty(navigator, 'clipboard', originalClipboard);
		} else {
			delete (navigator as unknown as Record<string, unknown>).clipboard;
		}
	});

	it('pastes clipboard text through xterm into the active serial socket only', async () => {
		const readText = vi.fn().mockResolvedValue('secret-paste\ntext');
		setClipboard({ readText, writeText: vi.fn() });
		await renderConnectedConsole();
		xtermMock.state.bracketedPasteMode = true;

		const paste = screen.getByRole('button', {
			name: 'Paste from clipboard'
		}) as HTMLButtonElement;
		expect(paste.disabled).toBe(false);
		await fireEvent.click(paste);

		await waitFor(() => expect(webSockets[0].sent).toHaveLength(1));
		expect(xtermMock.state.pasteCalls).toEqual(['secret-paste\ntext']);
		expect(webSockets[0].sent).toEqual(['\x1b[200~secret-paste\rtext\x1b[201~']);
		expect(webSockets[0].readyState).toBe(FakeWebSocket.OPEN);
		expect(webSockets).toHaveLength(1);
		expect(screen.queryByTestId('console-action-notice')).toBeNull();
		expect(
			xtermMock.state.terminals[0].writeln.mock.calls.some(([line]) =>
				String(line).includes('secret-paste')
			)
		).toBe(false);
	});

	it('does not read the clipboard or paste while disconnected', async () => {
		const readText = vi.fn().mockResolvedValue('should not be pasted');
		setClipboard({ readText, writeText: vi.fn() });
		render(VmConsole, {
			props: {
				vmId: 'vm-1',
				consoleUrl: '/ws/console',
				consoleToken: 'short-lived-ticket',
				running: true
			}
		});
		await waitFor(() => expect(webSockets).toHaveLength(1));
		await tick();

		const paste = screen.getByRole('button', {
			name: 'Paste from clipboard'
		}) as HTMLButtonElement;
		expect(paste.disabled).toBe(true);
		await fireEvent.click(paste);

		expect(readText).not.toHaveBeenCalled();
		expect(webSockets[0].sent).toEqual([]);
		expect(xtermMock.state.pasteCalls).toEqual([]);
	});

	it('shows a visible non-destructive message when clipboard access is denied', async () => {
		const readText = vi.fn().mockRejectedValue(new Error('denied'));
		setClipboard({ readText, writeText: vi.fn() });
		await renderConnectedConsole();

		await fireEvent.click(screen.getByRole('button', { name: 'Paste from clipboard' }));

		const notice = await screen.findByTestId('console-action-notice');
		expect(notice.getAttribute('role')).toBe('status');
		expect(notice.textContent).toContain('clipboard access denied or unavailable');
		expect(webSockets[0].sent).toEqual([]);
		expect(xtermMock.state.pasteCalls).toEqual([]);
		expect(webSockets[0].readyState).toBe(FakeWebSocket.OPEN);
	});

	it('shows a visible message when the clipboard API is unavailable', async () => {
		setClipboard(undefined);
		await renderConnectedConsole();

		await fireEvent.click(screen.getByRole('button', { name: 'Paste from clipboard' }));

		const notice = await screen.findByTestId('console-action-notice');
		expect(notice.textContent).toContain('clipboard is not available');
		expect(webSockets[0].sent).toEqual([]);
	});

	it('skips empty clipboard text without writing to the terminal', async () => {
		setClipboard({ readText: vi.fn().mockResolvedValue(''), writeText: vi.fn() });
		await renderConnectedConsole();

		await fireEvent.click(screen.getByRole('button', { name: 'Paste from clipboard' }));

		const notice = await screen.findByTestId('console-action-notice');
		expect(notice.textContent).toContain('clipboard is empty');
		expect(webSockets[0].sent).toEqual([]);
	});

	it('enters and exits fullscreen, refits xterm, and preserves the active connection', async () => {
		const { request, exit } = setupFullscreen();
		const refitSpy = vi.spyOn(ConsoleSession.prototype, 'refit');
		await renderConnectedConsole();

		const enter = screen.getByRole('button', { name: 'Enter fullscreen' }) as HTMLButtonElement;
		expect(enter.disabled).toBe(false);
		await fireEvent.click(enter);
		await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
		document.dispatchEvent(new Event('fullscreenchange'));
		await tick();

		expect(screen.getByRole('button', { name: 'Exit fullscreen' })).toBeTruthy();
		expect(refitSpy).toHaveBeenCalledTimes(1);
		expect(webSockets).toHaveLength(1);
		expect(webSockets[0].readyState).toBe(FakeWebSocket.OPEN);

		await fireEvent.click(screen.getByRole('button', { name: 'Exit fullscreen' }));
		await waitFor(() => expect(exit).toHaveBeenCalledTimes(1));
		document.dispatchEvent(new Event('fullscreenchange'));
		await tick();

		expect(screen.getByRole('button', { name: 'Enter fullscreen' })).toBeTruthy();
		expect(refitSpy).toHaveBeenCalledTimes(2);
		expect(webSockets).toHaveLength(1);
		expect(webSockets[0].readyState).toBe(FakeWebSocket.OPEN);
	});

	it('surfaces fullscreen request failure without dropping the connection', async () => {
		setupFullscreen({ rejectRequest: true });
		await renderConnectedConsole();

		const enter = screen.getByRole('button', { name: 'Enter fullscreen' });
		expect((enter as HTMLButtonElement).disabled).toBe(false);
		await fireEvent.click(enter);

		const notice = await screen.findByTestId('console-action-notice');
		expect(notice.textContent).toContain('Fullscreen request failed');
		expect(screen.getByRole('button', { name: 'Enter fullscreen' })).toBeTruthy();
		expect(webSockets).toHaveLength(1);
		expect(webSockets[0].readyState).toBe(FakeWebSocket.OPEN);
	});

	it('handles fullscreenerror events and refits after the window changes back', async () => {
		setupFullscreen();
		const refitSpy = vi.spyOn(ConsoleSession.prototype, 'refit');
		await renderConnectedConsole();

		fullscreenElement = document.createElement('div');
		document.dispatchEvent(new Event('fullscreenchange'));
		fullscreenElement = null;
		document.dispatchEvent(new Event('fullscreenerror'));
		await tick();

		expect(await screen.findByTestId('console-action-notice')).toHaveProperty(
			'textContent',
			expect.stringContaining('Fullscreen request failed')
		);
		expect(screen.getByRole('button', { name: 'Enter fullscreen' })).toBeTruthy();
		expect(refitSpy).toHaveBeenCalledTimes(2);
	});

	it('disables fullscreen when the browser lacks the Fullscreen API', async () => {
		delete (HTMLElement.prototype as unknown as Record<string, unknown>).requestFullscreen;
		await renderConnectedConsole();

		const enter = screen.getByRole('button', { name: 'Enter fullscreen' }) as HTMLButtonElement;
		expect(enter.disabled).toBe(true);
	});

	it('keeps the console session module free of eager browser globals', async () => {
		vi.resetModules();
		try {
			vi.stubGlobal('window', undefined);
			vi.stubGlobal('document', undefined);
			vi.stubGlobal('navigator', undefined);

			const { ConsoleSession: SessionUnderTest } = await import(
				'./console-session.svelte.ts'
			);
			const session = new SessionUnderTest({
				getVmId: () => 'vm-1',
				getUrl: () => '/ws/console',
				getToken: () => 'short-lived-ticket',
				getExpiresAt: () => undefined,
				getRunning: () => true,
				getConnection: () => undefined
			});
			expect(session.pasteText('guest input')).toBe(false);
			expect(session.readContent()).toBe('');
			session.refit();
			session.disconnect();
			session.dispose();
		} finally {
			vi.unstubAllGlobals();
			vi.resetModules();
		}
	});
});
