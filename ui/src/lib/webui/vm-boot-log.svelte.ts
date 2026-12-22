/**
 * Boot-log tab loader/poller (day-2 operations A6).
 *
 * Fetches the serial boot log once when the tab becomes active and, while the
 * VM is starting and the document is visible, polls every 3 s. Polling pauses
 * when the document is hidden, stops when the tab/route is left or destroyed,
 * and keeps the last successful content when a later refresh fails.
 */
export const BOOT_LOG_POLL_INTERVAL_MS = 3_000;
export const BOOT_LOG_VACUUM_TEXT = '(LOG_VACUUM)';
export const BOOT_LOG_FAILURE_TEXT = '(LOG_FAILURE)';

type VisibilityDocument = Pick<Document, 'hidden' | 'addEventListener' | 'removeEventListener'>;

export interface VmBootLogControllerOptions {
	getVmId: () => string;
	getCurrentTab: () => string;
	isVmStarting: () => boolean;
	fetchBootLog: (
		vmId: string,
		signal?: AbortSignal
	) => Promise<{ content?: string } | null | undefined>;
	pollIntervalMs?: number;
	visibilityDocument?: VisibilityDocument | null;
}

export class VmBootLogController {
	content = $state('');
	loading = $state(false);

	private readonly options: VmBootLogControllerOptions;
	private readonly pollIntervalMs: number;
	private started = false;
	private destroyed = false;
	private activeVmId: string | null = null;
	private initialPending = false;
	private requesting = false;
	private generation = 0;
	private inFlightController: AbortController | null = null;
	private timer: ReturnType<typeof setTimeout> | null = null;
	private visibilityAttached = false;

	constructor(options: VmBootLogControllerOptions) {
		this.options = options;
		this.pollIntervalMs = options.pollIntervalMs ?? BOOT_LOG_POLL_INTERVAL_MS;
	}

	start(): void {
		if (this.started || this.destroyed) return;
		this.started = true;
		this.attachVisibilityListener();
		this.sync();
	}

	destroy(): void {
		this.destroyed = true;
		this.started = false;
		this.cancelInFlight();
		this.generation += 1;
		this.activeVmId = null;
		this.initialPending = false;
		this.requesting = false;
		this.loading = false;
		this.clearTimer();
		this.detachVisibilityListener();
	}

	/** Re-evaluate tab visibility, VM identity, power state, and document visibility. */
	sync(): void {
		if (this.destroyed) return;
		const vmId = this.options.getVmId();
		const tabActive = this.options.getCurrentTab() === 'boot-log' && Boolean(vmId);
		if (!tabActive) {
			if (this.activeVmId !== null || this.initialPending || this.timer) {
				this.deactivate();
			}
			return;
		}

		if (this.activeVmId !== vmId) {
			this.cancelInFlight();
			this.activeVmId = vmId;
			this.generation += 1;
			this.requesting = false;
			this.initialPending = true;
			this.content = '';
			this.loading = false;
			this.clearTimer();
		}

		if (this.isDocumentHidden()) {
			this.clearTimer();
			if (this.inFlightController) {
				this.cancelInFlight();
				this.generation += 1;
				this.requesting = false;
				this.loading = false;
				if (!this.content) this.initialPending = true;
			}
			return;
		}

		if (this.initialPending) {
			this.initialPending = false;
			void this.load(true);
			return;
		}

		if (!this.options.isVmStarting()) {
			this.clearTimer();
			return;
		}
		if (!this.timer && !this.requesting) this.scheduleNextPoll();
	}

	/** Force one fetch now (used by tests). */
	async refreshNow(): Promise<void> {
		if (this.destroyed || this.activeVmId === null || this.isDocumentHidden()) return;
		await this.load(false);
	}

	private deactivate(): void {
		this.cancelInFlight();
		this.activeVmId = null;
		this.initialPending = false;
		this.requesting = false;
		this.loading = false;
		this.generation += 1;
		this.clearTimer();
	}

	private cancelInFlight(): void {
		const controller = this.inFlightController;
		this.inFlightController = null;
		controller?.abort();
	}

	private async load(initial: boolean): Promise<void> {
		const vmId = this.activeVmId;
		if (this.destroyed || !vmId || this.requesting || this.isDocumentHidden()) return;
		const generation = this.generation;
		const abortController = new AbortController();
		this.inFlightController = abortController;
		this.requesting = true;
		if (initial || !this.content) this.loading = true;
		try {
			const res = await this.options.fetchBootLog(vmId, abortController.signal);
			if (
				abortController.signal.aborted ||
				this.destroyed ||
				generation !== this.generation ||
				vmId !== this.activeVmId
			) {
				return;
			}
			this.content = res?.content || BOOT_LOG_VACUUM_TEXT;
		} catch {
			if (abortController.signal.aborted) return;
			if (this.destroyed || generation !== this.generation || vmId !== this.activeVmId) return;
			// Retain the last successful content on a transient refresh failure.
			if (!this.content) this.content = BOOT_LOG_FAILURE_TEXT;
		} finally {
			if (this.inFlightController === abortController) {
				this.inFlightController = null;
			}
			if (generation === this.generation) {
				this.requesting = false;
				this.loading = false;
				this.clearTimer();
				if (this.activeVmId && this.options.isVmStarting() && !this.isDocumentHidden()) {
					this.scheduleNextPoll();
				}
			}
		}
	}

	private scheduleNextPoll(): void {
		this.clearTimer();
		if (this.destroyed || !this.activeVmId || this.isDocumentHidden()) return;
		if (!this.options.isVmStarting()) return;
		const generation = this.generation;
		this.timer = setTimeout(() => {
			this.timer = null;
			if (this.destroyed || generation !== this.generation) return;
			if (this.options.getCurrentTab() !== 'boot-log') return;
			void this.load(false);
		}, this.pollIntervalMs);
	}

	private clearTimer(): void {
		if (this.timer !== null) {
			clearTimeout(this.timer);
			this.timer = null;
		}
	}

	private visibilityDocument(): VisibilityDocument | null {
		if (this.options.visibilityDocument !== undefined) return this.options.visibilityDocument;
		return typeof document !== 'undefined' ? document : null;
	}

	private isDocumentHidden(): boolean {
		return this.visibilityDocument()?.hidden === true;
	}

	private attachVisibilityListener(): void {
		if (this.visibilityAttached) return;
		const doc = this.visibilityDocument();
		if (!doc) return;
		doc.addEventListener('visibilitychange', this.handleVisibilityChange);
		this.visibilityAttached = true;
	}

	private detachVisibilityListener(): void {
		if (!this.visibilityAttached) return;
		this.visibilityDocument()?.removeEventListener('visibilitychange', this.handleVisibilityChange);
		this.visibilityAttached = false;
	}

	private readonly handleVisibilityChange = (): void => {
		if (!this.started || this.destroyed) return;
		this.sync();
	};
}
