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
		buffer = {
			active: {
				length: 0,
				getLine: () => null
			}
		};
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

import { ConsoleSession, type ConsoleSessionOptions } from './console-session.svelte.ts';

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

function makeOptions(overrides: Partial<ConsoleSessionOptions> = {}): ConsoleSessionOptions {
	return {
		getVmId: () => 'vm-1',
		getUrl: () => '/ws/console',
		getToken: () => 'short-lived-ticket',
		getExpiresAt: () => undefined,
		getRunning: () => true,
		getConnection: () => undefined,
		...overrides
	};
}

function attachSession(options: Partial<ConsoleSessionOptions> = {}) {
	const session = new ConsoleSession(makeOptions(options));
	const el = document.createElement('div');
	document.body.appendChild(el);
	Object.defineProperty(el, 'offsetParent', { configurable: true, value: document.body });
	session.attach(el);
	return { session, el };
}

describe('ConsoleSession paste and refit', () => {
	beforeEach(() => {
		webSockets = [];
		xtermMock.state.onData = undefined;
		xtermMock.state.bracketedPasteMode = false;
		xtermMock.state.pasteCalls = [];
		xtermMock.state.terminals = [];
		xtermMock.state.fitAddons = [];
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
		vi.unstubAllGlobals();
		document.body.innerHTML = '';
	});

	function connectedSession() {
		const { session, el } = attachSession();
		session.sync();
		const socket = webSockets[0];
		socket.simulateOpen();
		expect(session.connected).toBe(true);
		return { session, el, socket };
	}

	it('routes paste through terminal.paste and the open socket, preserving bracketed paste', () => {
		const { session, socket } = connectedSession();
		xtermMock.state.bracketedPasteMode = true;

		expect(session.pasteText('hello\nworld')).toBe(true);

		expect(xtermMock.state.pasteCalls).toEqual(['hello\nworld']);
		expect(socket.sent).toEqual(['\x1b[200~hello\rworld\x1b[201~']);
	});

	it('uses the terminal input path without bracketed markers when the guest disabled the mode', () => {
		const { session, socket } = connectedSession();

		expect(session.pasteText('echo ok\n')).toBe(true);

		expect(xtermMock.state.pasteCalls).toEqual(['echo ok\n']);
		expect(socket.sent).toEqual(['echo ok\r']);
	});

	it('does not paste or send input when disconnected', () => {
		const { session } = attachSession();

		expect(session.pasteText('guest input')).toBe(false);
		expect(xtermMock.state.pasteCalls).toEqual([]);
		expect(session.connected).toBe(false);
	});

	it('does not paste once the socket is no longer open', () => {
		const { session, socket } = connectedSession();
		socket.readyState = FakeWebSocket.CLOSED;

		expect(session.pasteText('guest input')).toBe(false);
		expect(xtermMock.state.pasteCalls).toEqual([]);
		expect(socket.sent).toEqual([]);
	});

	it('ignores empty pasted text', () => {
		const { session, socket } = connectedSession();

		expect(session.pasteText('')).toBe(false);
		expect(xtermMock.state.pasteCalls).toEqual([]);
		expect(socket.sent).toEqual([]);
	});

	it('refits xterm only when the terminal is visible', () => {
		const { session, el } = attachSession();
		const fit = xtermMock.state.fitAddons[0].fit;
		fit.mockClear();

		session.refit();
		expect(fit).toHaveBeenCalledTimes(1);

		Object.defineProperty(el, 'offsetParent', { configurable: true, value: null });
		session.refit();
		expect(fit).toHaveBeenCalledTimes(1);
	});

	it('keeps origin validation and ticket-as-subprotocol behavior intact', () => {
		const { session } = attachSession({
			getUrl: () => 'wss://evil.example/ws/console'
		});
		session.sync();

		expect(webSockets).toHaveLength(0);
		expect(session.statusText).toBe('Connection blocked');
		expect(session.wsError).toContain('does not match the application origin');
	});

	it('sends the short-lived ticket as the WebSocket subprotocol', () => {
		const { session } = attachSession();
		session.sync();

		expect(webSockets).toHaveLength(1);
		expect(webSockets[0].protocols).toEqual(['short-lived-ticket']);
	});
});
