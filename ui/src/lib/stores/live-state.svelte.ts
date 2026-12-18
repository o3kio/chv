import { browser } from '$app/env';
import { refreshAll } from '$app/navigation';
import { isLoggedIn } from '#lib/api/client.ts';
import type { NodeWithResources, VM } from '#lib/api/types.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import { listVms } from '#lib/bff/vms.ts';
import type { NodeListItem, VmListItem } from '#lib/bff/types.ts';
import { taskStream, type TaskUpdate } from './task-stream.svelte';
import { operationOutcomes } from './operation-outcome.svelte';
import { toast } from './toast.svelte';

export interface InvalidateOpts {
	patterns?: string[];
	sidebar?: boolean;
	detailId?: string;
	delayMs?: number;
	/** Optional reporter for the delayed refresh pass (e.g. operation context). */
	onDeferredRefreshError?: (error: unknown) => void;
}

class LiveState {
	private readonly taskPatternMap: Record<string, string> = {
		CreateVm: 'vms:',
		StartVm: 'vms:',
		StopVm: 'vms:',
		ForceStopVm: 'vms:',
		RebootVm: 'vms:',
		ShutdownVm: 'vms:',
		PoweroffVm: 'vms:',
		RestartVm: 'vms:',
		DeleteVm: 'vms:',
		ResizeVm: 'vms:',
		MigrateVm: 'vms:',
		SnapshotVm: 'vms:',
		CreateSnapshot: 'vms:',
		DeleteSnapshot: 'vms:',
		RestoreSnapshot: 'vms:',
		CreateNode: 'nodes:',
		DeleteNode: 'nodes:',
		DrainNode: 'nodes:',
		EnterMaintenance: 'nodes:',
		RemoveNode: 'nodes:',
		PauseNodeScheduling: 'nodes:',
		ResumeNodeScheduling: 'nodes:',
		CreateNetwork: 'networks:',
		DeleteNetwork: 'networks:',
		UpdateNetworkPolicy: 'networks:',
		CreateVolume: 'volumes:',
		DeleteVolume: 'volumes:',
		ResizeVolume: 'volumes:',
		AttachVolume: 'volumes:',
		DetachVolume: 'volumes:',
		ImportImage: 'images:',
		DeleteImage: 'images:',
		CreateVmTemplate: 'templates:',
		DeleteVmTemplate: 'templates:',
	};

	private readonly resourceKindPatternMap: Record<string, string> = {
		vm: 'vms:',
		snapshot: 'vms:',
		node: 'nodes:',
		network: 'networks:',
		volume: 'volumes:',
		image: 'images:',
		template: 'templates:',
		vmtemplate: 'templates:',
	};

	private patternForTask(task: TaskUpdate): string | undefined {
		const byOperation = this.taskPatternMap[task.summary];
		if (byOperation) return byOperation;
		const kind = task.resource_kind?.trim().toLowerCase();
		return kind ? this.resourceKindPatternMap[kind] : undefined;
	}

	private handleTaskCompleted(task: TaskUpdate) {
		// Terminal evidence flows through the outcome store first so the
		// operation reference retains its target across route changes and
		// duplicate SSE/poll/reconnect events are ignored there too.
		operationOutcomes.recordTerminalTask(task);
		const pattern = this.patternForTask(task);
		if (!pattern) return;
		const refreshOpts = {
			patterns: [pattern],
			sidebar: true,
			detailId: task.resource_id
		};
		const refreshScope = {
			patterns: [pattern],
			sidebar: true,
			...(task.resource_id ? { detailId: task.resource_id } : {})
		};
		this.invalidateAndRefresh(refreshOpts).then(() => {
			operationOutcomes.recordRefreshSuccess(refreshScope);
		}).catch((err) => {
			const message = err instanceof Error && err.message ? err.message : 'Refresh failed';
			operationOutcomes.recordRefreshUnknown(
				{
					action: task.summary,
					actionLabel: task.summary,
					targetKind: task.resource_kind,
					targetId: task.resource_id,
					targetLabel: task.resource_id
				},
				task.task_id,
				message,
				undefined,
				undefined,
				refreshScope
			);
			// TODO: integrate structured logger instead of console
			// eslint-disable-next-line no-console
			console.error('[liveState] invalidateAndRefresh failed for completed task:', err);
		});
	}

	constructor() {
		if (browser) {
			taskStream.onTaskCompleted = (task) => this.handleTaskCompleted(task);
		}
	}

	// Inventory state
	nodes = $state<NodeWithResources[]>([]);
	vms = $state<VM[]>([]);
	inventoryLoading = $state(true);
	inventoryLoaded = $state(false);
	inventoryError = $state<string | null>(null);

	// Derived
	pinnedVms = $derived(
		this.vms
			.filter((v) => v.actual_state === 'running')
			.slice(0, 3)
	);

	private normalizeNodeStatus(state: string): NodeWithResources['status'] {
		const s = state.toLowerCase();
		if (s.includes('ready') || s.includes('online') || s.includes('active')) return 'online';
		if (s.includes('error') || s.includes('fail')) return 'error';
		if (s.includes('maint')) return 'maintenance';
		return 'offline';
	}

	private normalizeVmState(state: string): string {
		return state.toLowerCase();
	}

	private mapNode(item: NodeListItem): NodeWithResources {
		return {
			id: item.node_id,
			name: item.name,
			hostname: item.name,
			ip_address: '',
			status: this.normalizeNodeStatus(item.state),
			is_local: false,
			resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 },
			capabilities: '',
			last_seen_at: '',
			created_at: '',
			updated_at: '',
		};
	}

	private mapVm(item: VmListItem): VM {
		// #799: `power_state` is the CP projection; only
		// `observed_power_state` is a real observation.
		const desired_state = this.normalizeVmState(
			item.desired_power_state ?? item.power_state
		);
		const actual_state = item.observed_power_state
			? this.normalizeVmState(item.observed_power_state)
			: item.power_state_source === 'authority'
				? this.normalizeVmState(item.power_state)
				: 'unknown';
		return {
			id: item.vm_id,
			name: item.name,
			node_id: item.node_id,
			image_id: '',
			storage_pool_id: '',
			network_id: '',
			desired_state,
			actual_state,
			vcpu: 0,
			memory_mb: 0,
			disk_path: '',
			seed_iso_path: '',
			workspace_path: '',
			ip_address: '',
			mac_address: '',
			console_type: 'serial',
		};
	}

	private inventoryGeneration = 0;

	async fetchInventory() {
		if (!isLoggedIn()) {
			this.inventoryLoading = false;
			return;
		}
		const generation = this.inventoryGeneration;
		if (!this.inventoryLoaded) {
			this.inventoryLoading = true;
		}
		try {
			const [nodesRes, vmsRes] = await Promise.all([
				listNodes({ page: 1, page_size: 100, filters: {} }),
				listVms({ page: 1, page_size: 100, filters: {} }),
			]);
			// A session reset (logout, 401, password change, account switch)
			// invalidates any request that was already in flight. Never write
			// stale account data back into state after the reset.
			if (generation !== this.inventoryGeneration) return;
			this.nodes = (nodesRes.items || []).map((item) => this.mapNode(item));
			this.vms = (vmsRes.items || []).map((item) => this.mapVm(item));
			this.inventoryLoaded = true;
			this.inventoryError = null;
		} catch (err) {
			if (generation !== this.inventoryGeneration) return;
			// Preserve the last known inventory rather than pretending it is
			// empty, and propagate the failure so refresh callers can report
			// refresh-unknown instead of swallowing it.
			// TODO: integrate structured logger instead of console
			// eslint-disable-next-line no-console
			console.error('Failed to load inventory:', err);
			// Keep the last successfully loaded inventory visible during a
			// failed refresh (#1120); surface the error separately.
			this.inventoryError = err instanceof Error ? err.message : 'Inventory request failed';
			throw err;
		} finally {
			if (generation === this.inventoryGeneration) {
				this.inventoryLoading = false;
			}
		}
	}

	/** Drop account-scoped inventory and cached API data on session changes. */
	resetInventory() {
		this.inventoryGeneration += 1;
		this.stopInventoryPolling();
		this.clearCache();
		this.nodes = [];
		this.vms = [];
		this.inventoryLoaded = false;
		this.inventoryError = null;
		this.inventoryLoading = false;
	}

	// Cache
	private cache = new Map<string, { data: unknown; timestamp: number; ttl: number }>();
	private cacheEpoch = 0;
	private readonly LIST_TTL = 30_000;

	private isCacheFresh(entry: { timestamp: number; ttl: number }) {
		return Date.now() - entry.timestamp < entry.ttl;
	}

	async cachedFetch<T>(key: string, fetcher: () => Promise<T>, ttlMs?: number): Promise<T> {
		if (!browser) return fetcher();
		const epoch = this.cacheEpoch;
		const entry = this.cache.get(key) as { data: T; timestamp: number; ttl: number } | undefined;
		if (entry && this.isCacheFresh(entry)) return entry.data;

		try {
			const data = await fetcher();
			// Do not re-populate an account-scoped cache with a response that
			// belonged to a session cleared while the request was in flight.
			if (epoch === this.cacheEpoch) {
				this.cache.set(key, { data, timestamp: Date.now(), ttl: ttlMs ?? this.LIST_TTL });
			}
			return data;
		} catch (err) {
			if (epoch !== this.cacheEpoch) throw err;
			if (entry) {
				// TODO: integrate structured logger instead of console
				// eslint-disable-next-line no-console
				console.warn(`[liveState] fetch error for key "${key}", returning stale data`, err);
				return entry.data;
			}
			throw err;
		}
	}

	invalidateCache(key: string) {
		if (!browser) return;
		this.cache.delete(key);
	}

	invalidateCachePattern(prefix: string) {
		if (!browser) return;
		for (const k of this.cache.keys()) {
			if (k.startsWith(prefix)) this.cache.delete(k);
		}
	}

	clearCache() {
		this.cacheEpoch += 1;
		this.cache.clear();
	}

	// Polling
	private inventoryPollId: ReturnType<typeof setInterval> | null = null;

	startInventoryPolling(intervalMs = 10_000) {
		this.stopInventoryPolling();
		this.inventoryPollId = setInterval(() => {
			this.fetchInventory().catch(() => {
				// Polling failures are logged by fetchInventory; the next tick retries.
			});
		}, intervalMs);
	}

	stopInventoryPolling() {
		if (this.inventoryPollId) {
			clearInterval(this.inventoryPollId);
			this.inventoryPollId = null;
		}
	}

	async invalidateAndRefresh(opts: InvalidateOpts = {}) {
		if (!browser) return;
		const refreshScope = {
			patterns: opts.patterns,
			sidebar: opts.sidebar === true,
			detailId: opts.detailId
		};

		if (opts.patterns) {
			for (const p of opts.patterns) {
				this.invalidateCachePattern(p);
				// When a specific resource id is provided, also drop the
				// per-resource cache key (e.g. "vms:abc-123") so the detail
				// view picks up the post-mutation state on next read.
				if (opts.detailId) {
					this.invalidateCache(`${p}${opts.detailId}`);
				}
			}
		}

		if (opts.sidebar) {
			await this.fetchInventory();
		}

		await refreshAll();
		operationOutcomes.recordRefreshSuccess(refreshScope);

		if (opts.delayMs && opts.delayMs > 0) {
			setTimeout(() => {
				const tasks: Promise<unknown>[] = [];
				if (opts.patterns) {
					for (const p of opts.patterns) {
						this.invalidateCachePattern(p);
						if (opts.detailId) {
							this.invalidateCache(`${p}${opts.detailId}`);
						}
					}
				}
				if (opts.sidebar) {
					tasks.push(this.fetchInventory());
				}
				tasks.push(refreshAll());
				Promise.all(tasks)
					.then(() => {
						operationOutcomes.recordRefreshSuccess(refreshScope);
					})
					.catch((err) => {
						if (opts.onDeferredRefreshError) {
							opts.onDeferredRefreshError(err);
						} else {
							const message = err instanceof Error && err.message ? err.message : 'Refresh failed';
							toast.error(
								`State refresh failed: ${message}. Displayed data may be stale; reconcile before retrying.`,
								{ action: { label: 'Inspect tasks', href: '/tasks', ariaLabel: 'Inspect task history before retrying' }, duration: undefined }
							);
						}
						// TODO: integrate structured logger instead of console
						// eslint-disable-next-line no-console
						console.warn('[liveState] deferred invalidateAndRefresh failed:', err);
					});
			}, opts.delayMs);
		}
	}
}

export const liveState = new LiveState();
