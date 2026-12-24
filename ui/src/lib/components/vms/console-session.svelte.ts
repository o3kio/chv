import { Terminal } from 'xterm';
	import { FitAddon } from 'xterm-addon-fit';

	export interface ConsoleConnection {
		url: string;
		token: string;
	}

	export interface ConsoleSessionOptions {
		getVmId: () => string;
		getUrl: () => string;
		getToken: () => string | undefined;
		getExpiresAt: () => string | undefined;
		getRunning: () => boolean;
		getConnection: () => (() => Promise<ConsoleConnection>) | undefined;
	}

	const MAX_RECONNECT_DELAY = 30000;
	const MAX_TOKEN_REFRESH_FAILURES = 3;

	/**
	 * Owns the xterm.js instance and the console WebSocket lifecycle.
	 *
	 * The Svelte component stays a thin view over this controller so the
	 * connection state machine (token refresh, reconnect backoff, origin
	 * validation, resize/fit handling) can be read and reviewed in isolation.
	 * All browser globals are touched lazily from `attach()` / `reconnect()` /
	 * `sync()`, which run only after mount, keeping SSR safe.
	 */
	export class ConsoleSession {
		connected = $state(false);
		statusText = $state('Disconnected');
		wsError = $state('');
		terminalReady = $state(false);
		manualDisconnect = $state(false);

		private terminal: Terminal | undefined;
		private terminalEl: HTMLDivElement | undefined;
		private fitAddon: FitAddon | undefined;
		private socket: WebSocket | undefined;
		private reconnectTimer: ReturnType<typeof setTimeout> | undefined;
		private resizeObserver: ResizeObserver | undefined;
		private activeSocketUrl = '';
		private reconnecting = false;
		private reconnectDelay = 1500;
		private tokenRefreshFailures = 0;

		constructor(private readonly options: ConsoleSessionOptions) {}

		private validateWsUrl(url: string): boolean {
			// Allow relative paths (starting with /) — they're always same-origin
			if (url.startsWith('/')) return true;
			// Allow ws:// or wss:// only if they target the same host
			if (url.startsWith('ws://') || url.startsWith('wss://')) {
				try {
					const parsed = new URL(url);
					return parsed.host === window.location.host;
				} catch {
					return false;
				}
			}
			return false;
		}

		private buildWsUrl(url: string): string {
			return url.startsWith('ws')
				? url
				: `${window.location.protocol === 'https:' ? 'wss:' : 'ws:'}//${window.location.host}${url}`;
		}

		private clearReconnectTimer() {
			if (this.reconnectTimer) {
				clearTimeout(this.reconnectTimer);
				this.reconnectTimer = undefined;
			}
		}

		private scheduleReconnect() {
			if (
				this.manualDisconnect ||
				!this.options.getRunning() ||
				!this.options.getUrl() ||
				!this.terminalReady
			) {
				return;
			}
			this.clearReconnectTimer();
			this.statusText = 'Reconnecting';
			this.reconnectTimer = setTimeout(() => {
				this.reconnect(false);
			}, this.reconnectDelay);
			this.reconnectDelay = Math.min(this.reconnectDelay * 2, MAX_RECONNECT_DELAY);
		}

		private connectWith(url: string, token: string | undefined) {
			if (!this.terminal) return;
			if (this.socket?.readyState === WebSocket.CONNECTING) return;
			if (!token) {
				this.wsError = 'Console ticket missing. Please reconnect.';
				this.statusText = 'Token missing';
				this.terminal.writeln('\r\n\x1b[31m[Console ticket missing — please reconnect]\x1b[0m');
				return;
			}
			if (!this.validateWsUrl(url)) {
				this.wsError = `Refused to connect: WebSocket URL does not match the application origin.`;
				this.statusText = 'Connection blocked';
				this.terminal.writeln('\r\n\x1b[31m[Connection blocked: invalid WebSocket origin]\x1b[0m');
				return;
			}
			this.wsError = '';
			this.clearReconnectTimer();
			const wsUrl = this.buildWsUrl(url);
			if (
				this.socket &&
				this.activeSocketUrl === wsUrl &&
				// `CONNECTING` is unreachable here: connectWith returns early above
				// when the existing socket is still connecting.
				this.socket.readyState === WebSocket.OPEN
			) {
				return;
			}

			if (this.socket) {
				this.socket.onopen = null;
				this.socket.onmessage = null;
				this.socket.onerror = null;
				this.socket.onclose = null;
				this.socket.close();
				// Clear terminal on reconnect so scrollback isn't duplicated
				this.terminal.clear();
			}
			this.activeSocketUrl = wsUrl;
			this.statusText = 'Connecting';
			// The ticket travels as the WebSocket subprotocol, not in the URL
			// (#660), so it never reaches access logs or browser history.
			this.socket = new WebSocket(wsUrl, [token]);
			this.socket.binaryType = 'arraybuffer';

			this.socket.onopen = () => {
				this.connected = true;
				this.statusText = 'Connected';
				this.reconnectDelay = 1500;
				this.tokenRefreshFailures = 0;
				this.terminal?.writeln('\r\n\x1b[32m[Connected to serial console]\x1b[0m\r\n');
			};

			this.socket.onmessage = (event) => {
				if (event.data instanceof ArrayBuffer) {
					const data = new Uint8Array(event.data);
					this.terminal?.write(data);
				} else if (typeof event.data === 'string') {
					this.terminal?.write(event.data);
				}
			};

			this.socket.onclose = () => {
				this.connected = false;
				this.statusText = 'Disconnected';
				this.terminal?.writeln('\r\n\x1b[31m[Disconnected]\x1b[0m');
				this.scheduleReconnect();
			};

			this.socket.onerror = () => {
				this.connected = false;
				this.statusText = 'Connection error';
				this.terminal?.writeln('\r\n\x1b[31m[Connection error]\x1b[0m');
			};
		}

		/** Reconcile the socket with the current props (called from a runes effect). */
		sync() {
			if (!this.terminalReady) return;
			const running = this.options.getRunning();
			const url = this.options.getUrl();
			if (running && url && !this.manualDisconnect) {
				this.connectWith(url, this.options.getToken());
			} else {
				if (this.socket) {
					this.socket.onopen = null;
					this.socket.onmessage = null;
					this.socket.onerror = null;
					this.socket.onclose = null;
					this.socket.close();
					this.socket = undefined;
				}
				this.clearReconnectTimer();
				this.connected = false;
				this.statusText = running ? 'Disconnected' : 'Instance not running';
				if (!running) this.showNotRunning();
			}
		}

		async reconnect(userInitiated = true) {
			if (this.reconnecting) return;
			this.reconnecting = true;
			try {
				if (userInitiated) {
					this.manualDisconnect = false;
					this.reconnectDelay = 1500;
					this.tokenRefreshFailures = 0;
				}
				let urlToUse = this.options.getUrl();
				let tokenToUse = this.options.getToken();

				const getConnection = this.options.getConnection();
				if (getConnection) {
					this.statusText = 'Refreshing token...';
					try {
						const connection = await getConnection();
						urlToUse = connection.url;
						tokenToUse = connection.token;
						this.tokenRefreshFailures = 0;
					} catch {
						this.tokenRefreshFailures++;
						const expiresAt = this.options.getExpiresAt();
						const isExpired =
							expiresAt && Date.now() > new Date(expiresAt).getTime() - 10000;
						if (isExpired || this.tokenRefreshFailures >= MAX_TOKEN_REFRESH_FAILURES) {
							this.wsError = 'Console token expired. Please reconnect manually.';
							this.statusText = 'Token expired';
							this.terminal?.writeln(
								'\r\n\x1b[31m[Console token expired — please reconnect manually]\x1b[0m'
							);
							return;
						}
						this.terminal?.writeln('\r\n\x1b[33m[Token refresh failed, will retry]\x1b[0m');
						this.scheduleReconnect();
						return;
					}
				}

				this.connectWith(urlToUse, tokenToUse);
			} finally {
				this.reconnecting = false;
			}
		}

		disconnect() {
			this.manualDisconnect = true;
			this.clearReconnectTimer();
			if (this.socket) {
				this.socket.onclose = () => {
					this.connected = false;
					this.statusText = 'Disconnected';
					this.terminal?.writeln('\r\n\x1b[31m[Disconnected]\x1b[0m');
				};
				this.socket.close();
			}
		}

		writeLine(line: string) {
			this.terminal?.writeln(line);
		}

		/**
		 * Route pasted text through xterm's own paste pipeline so line-ending
		 * normalization and bracketed-paste mode are preserved, and only when
		 * the active serial socket is open.
		 */
		pasteText(text: string): boolean {
			if (!text) return false;
			if (!this.connected || !this.terminal) return false;
			if (this.socket?.readyState !== WebSocket.OPEN) return false;
			this.terminal.paste(text);
			return true;
		}

		/** Refit xterm after a layout change such as entering/exiting fullscreen. */
		refit() {
			this.safeFit();
		}

		readContent(): string {
			if (!this.terminal) return '';
			const buffer = this.terminal.buffer.active;
			const lines: string[] = [];
			for (let i = 0; i < buffer.length; i++) {
				const line = buffer.getLine(i);
				if (line) lines.push(line.translateToString(true));
			}
			return lines.join('\n');
		}

		private showNotRunning() {
			if (!this.terminal) return;
			this.terminal.clear();
			this.terminal.write('\r\n');
			this.terminal.writeln('\x1b[33m╔════════════════════════════════════════╗\x1b[0m');
			this.terminal.writeln('\x1b[33m║                                        ║\x1b[0m');
			this.terminal.writeln(
				'\x1b[33m║\x1b[0m  \x1b[1mInstance is not running\x1b[0m             \x1b[33m║\x1b[0m'
			);
			this.terminal.writeln(
				'\x1b[33m║\x1b[0m  Start the instance to access the console.  \x1b[33m║\x1b[0m'
			);
			this.terminal.writeln('\x1b[33m║                                        ║\x1b[0m');
			this.terminal.writeln('\x1b[33m╚════════════════════════════════════════╝\x1b[0m');
			this.terminal.write('\r\n');
		}

		private safeFit() {
			if (!this.terminalEl || !this.fitAddon) return;
			// offsetParent is null when the element (or an ancestor) is display:none.
			// Calling fit() in that state crashes xterm.js because dimensions are undefined.
			if (this.terminalEl.offsetParent === null) return;
			try {
				this.fitAddon.fit();
			} catch {
				// Silently ignore transient dimension errors
			}
		}

		attach(terminalEl: HTMLDivElement) {
			this.terminalEl = terminalEl;
			const rootStyle = getComputedStyle(document.documentElement);
			this.terminal = new Terminal({
				cursorBlink: true,
				fontSize: 13,
				fontFamily: rootStyle.getPropertyValue('--chv-font-mono').trim() || 'monospace',
				allowProposedApi: true,
				scrollback: 10000,
				theme: {
					background: '#000000',
					foreground: '#e0e0e0',
					cursor: rootStyle.getPropertyValue('--shell-accent').trim() || '#8f5a2a',
					selectionBackground: 'rgba(143, 90, 42, 0.22)'
				}
			});
			this.fitAddon = new FitAddon();
			this.terminal.loadAddon(this.fitAddon);
			this.terminal.open(terminalEl);
			this.safeFit();

			this.terminal.onData((data) => {
				if (this.socket?.readyState === WebSocket.OPEN) {
					this.socket.send(data);
				}
			});

			this.terminal.onResize(({ cols, rows }) => {
				if (this.socket?.readyState === WebSocket.OPEN) {
					this.socket.send(JSON.stringify({ type: 'resize', cols, rows }));
				}
			});

			this.resizeObserver = new ResizeObserver(() => {
				this.safeFit();
			});
			this.resizeObserver.observe(terminalEl);

			if (!this.options.getRunning()) {
				this.showNotRunning();
			}
			this.terminalReady = true;
		}

		dispose() {
			this.clearReconnectTimer();
			this.resizeObserver?.disconnect();
			if (this.socket) {
				this.socket.onopen = null;
				this.socket.onmessage = null;
				this.socket.onerror = null;
				this.socket.onclose = null;
				this.socket.close();
				this.socket = undefined;
			}
			this.terminal?.dispose();
			this.terminal = undefined;
			this.terminalEl = undefined;
		}
	}
