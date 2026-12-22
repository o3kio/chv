import { browser } from '$app/env';
import { getStoredToken } from '#lib/api/client.ts';
import { getVmBootLog, getVmConsoleUrl } from '#lib/bff/vms.ts';
import { listVmEvents } from '#lib/bff/events.ts';
import { listVmSnapshots } from '#lib/bff/snapshots.ts';
import { VmBootLogController } from '#lib/webui/vm-boot-log.svelte.ts';
import type { InfrastructureEvent, VmSnapshotItem } from '#lib/bff/types.ts';

/**
 * Owns the VM detail page's lazily-loaded tab data.
 *
 * Each tab keeps the same fetch-on-activation lifecycle it had when the
 * logic lived in `+page.svelte`; the controller only moves that state out
 * of the route component so the page stays within the 300-line guard.
 */
export class VmDetailDataController {
	liveConsoleUrl = $state<string | undefined>(undefined);
	liveConsoleToken = $state<string | undefined>(undefined);
	liveConsoleExpiresAt = $state<string | undefined>(undefined);
	VmConsoleComponent = $state<
		typeof import('#lib/components/vms/VmConsole.svelte').default | null
	>(null);
	consoleLoading = $state(false);
	snapshots = $state<VmSnapshotItem[]>([]);
	snapshotsLoading = $state(false);
	snapshotsError = $state<string | null>(null);
	events = $state<InfrastructureEvent[]>([]);
	eventsLoading = $state(false);
	eventsError = $state<string | null>(null);

	private readonly bootLogController: VmBootLogController;
	private snapshotsContextKey: string | null = null;

	get bootLog() {
		return this.bootLogController.content;
	}

	get bootLogLoading() {
		return this.bootLogController.loading;
	}

	constructor(
		private readonly getVmId: () => string,
		private readonly getCurrentTab: () => string,
		private readonly getVmStarting: () => boolean = () => false
	) {
		this.bootLogController = new VmBootLogController({
			getVmId: () => this.getVmId(),
			getCurrentTab: () => this.getCurrentTab(),
			isVmStarting: () => this.getVmStarting(),
			fetchBootLog: (vmId, signal) =>
				getVmBootLog(vmId, getStoredToken() ?? undefined, signal)
		});
		if (browser) this.bootLogController.start();
		$effect(() => {
			if (this.getCurrentTab() === 'console' && this.getVmId()) {
				void this.ensureVmConsole();
				this.consoleLoading = true;
				getVmConsoleUrl(this.getVmId(), getStoredToken() ?? undefined)
					.then((res) => {
						this.liveConsoleUrl = res.url;
						this.liveConsoleToken = res.token;
						this.liveConsoleExpiresAt = res.expires_at;
					})
					.catch(() => {
						this.liveConsoleUrl = undefined;
						this.liveConsoleToken = undefined;
						this.liveConsoleExpiresAt = undefined;
					})
					.finally(() => {
						this.consoleLoading = false;
					});
			}
		});

		$effect(() => {
			// Track all inputs so the poller re-evaluates on tab, VM, or power-state change.
			this.getVmId();
			this.getCurrentTab();
			this.getVmStarting();
			this.bootLogController.sync();
		});

		$effect(() => {
			const tab = this.getCurrentTab();
			const vmId = this.getVmId();
			const nextKey = tab === 'snapshots' && vmId ? vmId : null;
			if (nextKey === this.snapshotsContextKey) return;
			this.snapshotsContextKey = nextKey;
			if (nextKey) void this.loadSnapshots();
		});

		$effect(() => {
			if (this.getCurrentTab() === 'events' && this.getVmId()) {
				this.eventsLoading = true;
				this.eventsError = null;
				const token = getStoredToken() ?? undefined;
				listVmEvents(this.getVmId(), token)
					.then((res) => {
						this.events = res.items ?? [];
					})
					.catch((err) => {
						this.eventsError =
							err instanceof Error ? err.message : 'Failed to load events';
					})
					.finally(() => {
						this.eventsLoading = false;
					});
			}
		});
	}

	private async ensureVmConsole() {
		if (!browser || this.VmConsoleComponent) return;
		const module = await import('#lib/components/vms/VmConsole.svelte');
		this.VmConsoleComponent = module.default;
	}

	async loadSnapshots() {
		if (!this.getVmId()) return;
		this.snapshotsLoading = true;
		this.snapshotsError = null;
		try {
			const token = getStoredToken() ?? undefined;
			const res = await listVmSnapshots({ vm_id: this.getVmId() }, token);
			this.snapshots = res.items;
		} catch (err: unknown) {
			this.snapshotsError =
				err instanceof Error ? err.message : 'Snapshot registry inaccessible';
		} finally {
			this.snapshotsLoading = false;
		}
	}

	destroy() {
		this.bootLogController.destroy();
	}

	async refreshConsoleConnection() {
		const res = await getVmConsoleUrl(this.getVmId(), getStoredToken() ?? undefined);
		this.liveConsoleUrl = res.url;
		this.liveConsoleToken = res.token;
		this.liveConsoleExpiresAt = res.expires_at;
		return { url: res.url, token: res.token };
	}
}
