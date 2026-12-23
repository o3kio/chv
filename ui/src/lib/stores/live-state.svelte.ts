import { browser } from '$app/env';
import { refreshAll } from '$app/navigation';
import { clearToken, isLoggedIn } from '#lib/api/client.ts';
import type { NodeWithResources, VM } from '#lib/api/types.ts';
import { listNodes } from '#lib/bff/nodes.ts';
import { listVms } from '#lib/bff/vms.ts';
import type { NodeListItem, VmListItem } from '#lib/bff/types.ts';
import { taskStream, type TaskUpdate } from './task-stream.svelte';
import { operationOutcomes } from './operation-outcome.svelte';
import { toast } from './toast.svelte';
import {
	FRESHNESS_POLICY,
	isAuthExpiryError
} from '#lib/webui/freshness.ts';
import { normalizeNodeStatus } from '#lib/webui/node-state.ts';
import { dashboard } from './dashboard.svelte.ts';
import {
	isSessionTerminatingReset,
	registerSessionResetListener,
	type SessionResetOptions
} from './session-reset.ts';

export interface CacheFetchState {
	lastSuccessAt: number | null;
	lastAttemptAt: number | null;
	lastErrorAt: number | null;
	lastError: string | null;
	stale: boolean;
	fallback: boolean;
	failed: boolean;
	inFlightCount: number;
}

/** Truthful scope of the host rows currently held in `nodes`. */
export interface NodeInventoryScope {
	loaded: number;
	total: number | null;
	complete: boolean;
	error: string | null;
}

export const NODE_INVENTORY_PAGE_SIZE = 100;
/** Bound host pagination so a runaway fleet cannot stall inventory forever. */
export const MAX_NODE_INVENTORY_PAGES = 50;

const EMPTY_NODE_INVENTORY_SCOPE: NodeInventoryScope = {
	loaded: 0,
	total: null,
	complete: true,
	error: null
};

function finiteCount(value: unknown): number | null {
	return typeof value === 'number' && Number.isFinite(value) && value >= 0
		? Math.floor(value)
		: null;
}

function createCacheSettlementError(
	message: string,
	code: 'CACHE_INVALIDATED' | 'CACHE_SUPERSEDED',
	cause?: unknown
): Error {
	const error = new Error(message) as Error & { code: string; cause?: unknown };
	error.code = code;
	if (cause !== undefined) error.cause = cause;
	return error;
}

function cacheInvalidatedError(cause?: unknown): Error {
	const base = 'Request was invalidated before it settled';
	const message =
		cause instanceof Error && cause.message ? `${base}: ${cause.message}` : base;
	return createCacheSettlementError(message, 'CACHE_INVALIDATED', cause);
}

function cacheSupersededError(cause?: unknown): Error {
	const base = 'Request was superseded by a newer fetch for this key';
	const message =
		cause instanceof Error && cause.message ? `${base}: ${cause.message}` : base;
	return createCacheSettlementError(message, 'CACHE_SUPERSEDED', cause);
}

export class StaleSessionError extends Error {
	readonly code = 'STALE_SESSION';

	constructor() {
		super('Request completed after the session changed. Response discarded.');
		this.name = 'StaleSessionError';
	}
}

export interface InvalidateOpts {
	patterns?: string[];
	sidebar?: boolean;
	detailId?: string;
	delayMs?: number;
	/** Optional reporter for the delayed refresh pass (e.g. operation context). */
	onDeferredRefreshError?: (error: unknown) => void;
}

class LiveState {
	private readonly taskPatternMap: Record<string, string | string[]> = {
		CreateVm: 'vms:',
		StartVm: 'vms:',
		PauseVm: 'vms:',
		ResumeVm: 'vms:',
		StopVm: 'vms:',
		ForceStopVm: 'vms:',
		RebootVm: 'vms:',
		ShutdownVm: 'vms:',
		PoweroffVm: 'vms:',
		RestartVm: 'vms:',
		DeleteVm: 'vms:',
		ResizeVm: 'vms:',
		UpdateVmMetadata: 'vms:',
		UpdateVm: 'vms:',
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
		// Attach/detach changes the VM's shown disk set (desired state is
		// optimistic until the task settles, and is reverted if it fails).
		AttachVolume: ['volumes:', 'vms:'],
		DetachVolume: ['volumes:', 'vms:'],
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

	private patternsForTask(task: TaskUpdate): string[] | undefined {
		const byOperation = this.taskPatternMap[task.summary];
		if (byOperation) return Array.isArray(byOperation) ? byOperation : [byOperation];
		const kind = task.resource_kind?.trim().toLowerCase();
		const pattern = kind ? this.resourceKindPatternMap[kind] : undefined;
		return pattern ? [pattern] : undefined;
	}

	private handleTaskCompleted(task: TaskUpdate) {
		const sessionEpoch = operationOutcomes.epoch;
		// Terminal evidence flows through the outcome store first so the
		// operation reference retains its target across route changes and
		// duplicate SSE/poll/reconnect events are ignored there too.
		operationOutcomes.recordTerminalTask(task);
		if (operationOutcomes.epoch !== sessionEpoch) return;
		const patterns = this.patternsForTask(task);
		if (!patterns) return;
		const refreshOpts = {
			patterns,
			sidebar: true,
			detailId: task.resource_id
		};
		const refreshScope = {
			patterns,
			sidebar: true,
			...(task.resource_id ? { detailId: task.resource_id } : {})
		};
		this.invalidateAndRefresh(refreshOpts).then(() => {
			if (operationOutcomes.epoch !== sessionEpoch) return;
			operationOutcomes.recordRefreshSuccess(refreshScope);
		}).catch((err) => {
			if (operationOutcomes.epoch !== sessionEpoch) return;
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
			taskStream.onAuthExpired = () => this.markAuthExpired();
		}
	}

	// Inventory state
	nodes = $state<NodeWithResources[]>([]);
	vms = $state<VM[]>([]);
	inventoryLoading = $state(true);
	inventoryLoaded = $state(false);
	inventoryError = $state<string | null>(null);
	/** Last successful inventory acquisition timestamp (acquisition clock). */
	inventoryLastSuccessAt = $state<number | null>(null);
	/** Last inventory attempt timestamp, success or failure. */
	inventoryLastAttemptAt = $state<number | null>(null);
	/** True while an inventory request (initial or refresh) is in flight. */
	inventoryUpdating = $state(false);
	/** Scope of the loaded host rows (all pages vs partial/truncated). */
	nodeInventoryScope = $state<NodeInventoryScope>({ ...EMPTY_NODE_INVENTORY_SCOPE });
	/** True after a 401; polling stops and the shell offers re-login. */
	authExpired = $state(false);
	private inventoryInFlightCount = 0;
	private inventoryInFlight: {
		seq: number;
		generation: number;
		authEpoch: number;
		promise: Promise<void>;
	} | null = null;
	private inventoryRequestSeq = 0;
	private inventoryGeneration = 0;
	/** Bumped on every auth gate transition so late responses from an old session are ignored. */
	private authEpochValue = 0;

	/** Current auth-gate generation; async surfaces capture this before awaiting. */
	get authEpoch(): number {
		return this.authEpochValue;
	}

	// Derived
	pinnedVms = $derived(
		this.vms
			.filter((v) => v.actual_state === 'running')
			.slice(0, 3)
	);

	private normalizeVmState(state: string): string {
		return state.toLowerCase();
	}

	private mapNode(item: NodeListItem, receivedAtMs: number): NodeWithResources {
		return {
			id: item.node_id,
			name: item.name,
			hostname: item.name,
			ip_address: '',
			status: normalizeNodeStatus(
				item.state,
				item.health,
				item.placement,
				item.maintenance,
				receivedAtMs,
				receivedAtMs
			),
			is_local: false,
			resources: { vms: 0, images: 0, storage_pools: 0, networks: 0 },
			capabilities: '',
			last_seen_at: '',
			created_at: '',
			updated_at: '',
			state: item.state,
			health: item.health,
			observation_age_seconds: item.placement ? item.placement.evidence_age_seconds : undefined,
			inventory_age_seconds: item.placement ? item.placement.inventory_age_seconds : undefined,
			metadata_received_at_ms: receivedAtMs,
			maintenance: item.maintenance,
			placement: item.placement,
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
			description: item.description ?? null,
			labels: item.labels ? { ...item.labels } : {},
		};
	}

	/** Clear local auth-expiry gating after a successful re-login. */
	clearAuthExpired() {
		if (this.authExpired) this.authEpochValue += 1;
		this.authExpired = false;
	}

	/** Stop all authorized live acquisition after a 401 and offer re-login. */
	markAuthExpired() {
		if (this.authExpired) return;
		this.authExpired = true;
		this.authEpochValue += 1;
		this.stopInventoryPolling();
		taskStream.markAuthExpired();
		clearToken();
	}

	/**
	 * Fetch fleet inventory. Poll/default callers coalesce onto an in-flight
	 * acquisition; manual refresh callers pass `force: true` to supersede a
	 * prior crawl with a fresh request sequence. Only the latest acquisition
	 * sequence may write inventory state.
	 */
	fetchInventory(options: { force?: boolean } = {}): Promise<void> {
		if (!isLoggedIn() || this.authExpired) {
			this.inventoryLoading = false;
			this.inventoryUpdating = false;
			return Promise.resolve();
		}
		const force = options.force === true;
		const generation = this.inventoryGeneration;
		const authEpoch = this.authEpochValue;
		const existing = this.inventoryInFlight;
		if (
			!force &&
			existing &&
			existing.generation === generation &&
			existing.authEpoch === authEpoch &&
			existing.seq === this.inventoryRequestSeq
		) {
			return existing.promise;
		}
		const seq = ++this.inventoryRequestSeq;
		const promise = this.runInventoryAcquisition(seq, generation, authEpoch);
		const entry = { seq, generation, authEpoch, promise };
		this.inventoryInFlight = entry;
		const clear = () => {
			if (this.inventoryInFlight === entry) this.inventoryInFlight = null;
		};
		void promise.then(clear, clear);
		return promise;
	}

	private async runInventoryAcquisition(
		seq: number,
		generation: number,
		authEpoch: number
	): Promise<void> {
		const attemptAt = Date.now();
		this.inventoryLastAttemptAt = attemptAt;
		this.inventoryInFlightCount = 1;
		this.inventoryUpdating = true;
		if (!this.inventoryLoaded) {
			this.inventoryLoading = true;
		}
		const isCurrent = () =>
			generation === this.inventoryGeneration &&
			authEpoch === this.authEpochValue &&
			!this.authExpired &&
			seq === this.inventoryRequestSeq;
		try {
			const [nodesFirstRes, vmsRes] = await Promise.all([
				listNodes({ page: 1, page_size: NODE_INVENTORY_PAGE_SIZE, filters: {} }),
				listVms({ page: 1, page_size: 100, filters: {} }),
			]);
			// A session reset (logout, 401, password change, account switch)
			// invalidates any request that was already in flight. Never write
			// stale account data back into state after the reset. A superseded
			// crawl (newer manual refresh) must likewise never apply.
			if (!isCurrent()) return;

			const firstItems = Array.isArray(nodesFirstRes?.items) ? nodesFirstRes.items : [];
			const pageSize =
				finiteCount(nodesFirstRes?.page?.page_size) || NODE_INVENTORY_PAGE_SIZE;
			const firstTotal = finiteCount(nodesFirstRes?.page?.total_items);
			let totalNodes = firstTotal ?? firstItems.length;
			const nodesItems = [...firstItems];
			let pageError: string | null = null;
			let truncated = false;
			let page = 1;

			// Fetch remaining host pages sequentially (bounded) so a >100-host
			// fleet is not silently represented by page 1 as if it were global.
			while (nodesItems.length < totalNodes && page < MAX_NODE_INVENTORY_PAGES) {
				if (!isCurrent()) return;
				page += 1;
				try {
					const res = await listNodes({
						page,
						page_size: NODE_INVENTORY_PAGE_SIZE,
						filters: {}
					});
					if (!isCurrent()) return;
					const items = Array.isArray(res?.items) ? res.items : [];
					const reportedTotal = finiteCount(res?.page?.total_items);
					if (reportedTotal !== null) totalNodes = reportedTotal;
					if (items.length === 0) {
						pageError = `Host inventory page ${page} returned no rows`;
						break;
					}
					nodesItems.push(...items);
				} catch (err) {
					if (generation !== this.inventoryGeneration) return;
					if (this.authExpired || authEpoch !== this.authEpochValue) {
						if (isAuthExpiryError(err)) throw err;
						return;
					}
					if (seq !== this.inventoryRequestSeq) return;
					if (isAuthExpiryError(err)) {
						this.markAuthExpired();
						throw err;
					}
					const detail = err instanceof Error && err.message ? `: ${err.message}` : '';
					pageError = `Host inventory page ${page} failed${detail}`;
					break;
				}
			}

			if (!pageError && nodesItems.length < totalNodes) {
				truncated = true;
			}
			if (!isCurrent()) return;

			const receivedAt = Date.now();
			this.nodes = nodesItems.map((item) => this.mapNode(item, receivedAt));
			this.vms = (vmsRes.items || []).map((item) => this.mapVm(item));
			this.inventoryLoaded = true;
			const complete = !pageError && !truncated && nodesItems.length >= totalNodes;
			this.nodeInventoryScope = {
				loaded: nodesItems.length,
				total: totalNodes,
				complete,
				error:
					pageError ??
					(truncated
						? `Loaded ${nodesItems.length} of ${totalNodes} hosts (bounded host pagination)`
						: null)
			};
			if (!complete) {
				// Keep the successfully acquired host rows but pass the failure
				// through the normal error/stale path instead of claiming a
				// complete global inventory.
				const message =
					pageError ??
					`Host inventory incomplete: loaded ${nodesItems.length} of ${totalNodes} hosts`;
				this.inventoryError = message;
				throw new Error(message);
			}
			this.inventoryError = null;
			this.inventoryLastSuccessAt = receivedAt;
			// A successful acquisition makes any failed keys that never retained
			// cached data obsolete; active cached fallbacks remain visible.
			this.pruneObsoleteCacheStates();
		} catch (err) {
			if (generation !== this.inventoryGeneration) return;
			// Preserve the last known inventory rather than pretending it is
			// empty, and propagate the failure so refresh callers can report
			// refresh-unknown instead of swallowing it.
			if (this.authExpired || authEpoch !== this.authEpochValue) {
				// A failure that settled after session expiry or re-login must not
				// leave an error/stale state (or re-expire the new session).
				// Auth failures still reject so callers never record refresh success.
				if (isAuthExpiryError(err)) throw err;
				return;
			}
			if (seq !== this.inventoryRequestSeq) return;
			// TODO: integrate structured logger instead of console
			// eslint-disable-next-line no-console
			console.error('Failed to load inventory:', err);
			if (isAuthExpiryError(err)) {
				this.markAuthExpired();
				// Preserve the rejection contract: callers must record refresh-unknown
				// rather than success when the session expired mid-refresh.
				throw err;
			}
			// Keep the last successfully loaded inventory visible during a
			// failed refresh (#1120); surface the error separately.
			this.inventoryError = err instanceof Error ? err.message : 'Inventory request failed';
			throw err;
		} finally {
			// Requests from a previous session generation or a superseded crawl
			// must not decrement or toggle the latest acquisition's state.
			if (generation === this.inventoryGeneration && seq === this.inventoryRequestSeq) {
				this.inventoryInFlightCount = 0;
				this.inventoryUpdating = false;
				this.inventoryLoading = false;
			}
		}
	}
	/** Drop account-scoped inventory and cached API data on session changes. */
	resetInventory(options?: Pick<SessionResetOptions, 'sessionTerminated'>) {
		// An ordinary per-action 403 clears account-scoped data but leaves the
		// mounted shell's inventory polling alive; only a terminating session
		// reset (logout/401/password change) stops it.
		const restartPolling =
			!isSessionTerminatingReset(options) && this.inventoryPollId !== null;
		const pollIntervalMs = this.inventoryPollIntervalMs;
		this.inventoryGeneration += 1;
		this.inventoryRequestSeq += 1;
		this.inventoryInFlight = null;
		this.authEpochValue += 1;
		this.stopInventoryPolling();
		this.clearCache();
		this.activeRoutePath = null;
		this.activeRouteKey = null;
		this.nodes = [];
		this.vms = [];
		this.inventoryLoaded = false;
		this.inventoryError = null;
		this.inventoryLoading = false;
		this.inventoryLastSuccessAt = null;
		this.inventoryLastAttemptAt = null;
		this.inventoryUpdating = false;
		this.inventoryInFlightCount = 0;
		this.nodeInventoryScope = { ...EMPTY_NODE_INVENTORY_SCOPE };
		if (restartPolling) {
			this.startInventoryPolling(pollIntervalMs);
		}
	}

	// Cache
	private cache = new Map<string, { data: unknown; timestamp: number; ttl: number }>();
	private cacheEpoch = 0;
	private forcedRefreshKeys = new Set<string>();
	private cacheRequestSeq = 0;
	/**
	 * In-flight requests per key: request id -> invalidation epoch captured at
	 * request start. Entries are retained across invalidation/clear until the
	 * request settles so epoch bookkeeping can be pruned safely.
	 */
	private cacheInFlightRequests = new Map<string, Map<number, number>>();
	/** Highest settled request sequence per key; governs out-of-order response writes. */
	private cacheSettlementSeq = new Map<string, number>();
	private cacheSettlementErrors = new Map<string, unknown>();
	/**
	 * Per-key invalidation generation captured when a request begins. Bumped on
	 * single-key/pattern invalidation and global cache clear so older in-flight
	 * requests cannot repopulate or mutate cache state after invalidation.
	 */
	private cacheInvalidationSeq = 0;
	private cacheInvalidationEpochs = new Map<string, number>();
	private activeRoutePath: string | null = null;
	/**
	 * Exact cache key currently loaded by the active route. List keys include
	 * query/page/filter state, so only this key may retain a dead failure record.
	 */
	private activeRouteKey: string | null = null;
	/** In-flight keys that ceased to be active after a route/query change. */
	private obsoleteInFlightKeys = new Set<string>();
	cacheStates = $state<Record<string, CacheFetchState>>({});
	private readonly LIST_TTL = FRESHNESS_POLICY.poll.listCacheTtlMs;

	/** Latest successful acquisition across inventory and cached page fetches. */
	get lastSuccessfulFetchAt(): number | null {
		let latest = this.inventoryLastSuccessAt;
		for (const state of Object.values(this.cacheStates)) {
			if (
				state.lastSuccessAt !== null &&
				(latest === null || state.lastSuccessAt > latest)
			) {
				latest = state.lastSuccessAt;
			}
		}
		return latest;
	}

	/** True when any cached fetch is currently being attempted. */
	get isUpdating(): boolean {
		return (
			this.inventoryUpdating ||
			Object.values(this.cacheStates).some((state) => state.inFlightCount > 0)
		);
	}

	/** True when a cached fetch failed and has not recovered for that key. */
	get hasCacheFailure(): boolean {
		return Object.values(this.cacheStates).some((state) => state.failed);
	}

	/** True when a cached entry was served stale after a failed refresh. */
	get hasCacheFallback(): boolean {
		return Object.values(this.cacheStates).some(
			(state) => state.fallback && state.stale
		);
	}

	/** True when a failed refresh or cached fallback has left stale data visible. */
	get hasStaleData(): boolean {
		return (
			(this.inventoryError !== null && this.inventoryLoaded) ||
			this.hasCacheFallback
		);
	}

	private isCacheFresh(entry: { timestamp: number; ttl: number }) {
		return Date.now() - entry.timestamp < entry.ttl;
	}

	private updateCacheState(key: string, patch: Partial<CacheFetchState>) {
		const previous: CacheFetchState = this.cacheStates[key] ?? {
			lastSuccessAt: null,
			lastAttemptAt: null,
			lastErrorAt: null,
			lastError: null,
			stale: false,
			fallback: false,
			failed: false,
			inFlightCount: 0
		};
		this.cacheStates = {
			...this.cacheStates,
			[key]: { ...previous, ...patch }
		};
	}

	private hasInFlightCacheRequest(key: string): boolean {
		return (this.cacheInFlightRequests.get(key)?.size ?? 0) > 0;
	}

	private activeCacheRequestCount(key: string): number {
		const requests = this.cacheInFlightRequests.get(key);
		if (!requests) return 0;
		const epoch = this.cacheInvalidationEpoch(key);
		let count = 0;
		for (const requestEpoch of requests.values()) {
			if (requestEpoch === epoch) count += 1;
		}
		return count;
	}

	private removeCacheRequestTracking(key: string, requestId: number): boolean {
		const requests = this.cacheInFlightRequests.get(key);
		if (!requests || !requests.delete(requestId)) return false;
		if (requests.size === 0) this.cacheInFlightRequests.delete(key);
		return true;
	}

	private beginCacheRequest(key: string, invalidationEpoch: number): number {
		const requestId = ++this.cacheRequestSeq;
		let requests = this.cacheInFlightRequests.get(key);
		if (!requests) {
			requests = new Map<number, number>();
			this.cacheInFlightRequests.set(key, requests);
		}
		requests.set(requestId, invalidationEpoch);
		this.updateCacheState(key, {
			lastAttemptAt: Date.now(),
			inFlightCount: this.activeCacheRequestCount(key)
		});
		return requestId;
	}

	private endCacheRequest(key: string, requestId: number) {
		if (!this.removeCacheRequestTracking(key, requestId)) return;
		const activeCount = this.activeCacheRequestCount(key);
		if (activeCount > 0 || this.cacheStates[key]) {
			this.updateCacheState(key, { inFlightCount: activeCount });
		}
	}

	private normalizeRoutePath(pathname: string | null): string | null {
		return pathname && pathname !== '/'
			? pathname.replace(/\/+$/, '')
			: pathname === '/'
				? '/'
				: null;
	}

	private markObsoleteInFlightKey(previousKey: string | null, nextKey: string | null) {
		if (!previousKey || previousKey === nextKey) return;
		if ((this.cacheStates[previousKey]?.inFlightCount ?? 0) > 0) {
			this.obsoleteInFlightKeys.add(previousKey);
		}
	}

	/** Record the current browser pathname so route-scoped failures can be pruned. */
	setActiveRoutePath(pathname: string | null) {
		const normalized = this.normalizeRoutePath(pathname);
		if (this.activeRoutePath === normalized) {
			// A cleared route pathname must not leave a previously loaded key
			// active when resetting between routes/tests.
			if (normalized === null && this.activeRouteKey !== null) {
				this.markObsoleteInFlightKey(this.activeRouteKey, null);
				this.activeRouteKey = null;
				this.pruneObsoleteCacheStates();
			}
			return;
		}
		// Route loader and layout synchronization may run in either order; a
		// pathname change invalidates any previously loaded route query key.
		this.markObsoleteInFlightKey(this.activeRouteKey, null);
		this.activeRoutePath = normalized;
		this.activeRouteKey = null;
		this.pruneObsoleteCacheStates();
	}

	/**
	 * Record the exact cache key loaded by the current route. Query/page/filter
	 * changes on list routes produce a new key, pruning the obsolete failed key.
	 */
	setActiveRouteKey(key: string | null, pathname: string | null = null) {
		const normalizedPath =
			pathname === null ? this.activeRoutePath : this.normalizeRoutePath(pathname);
		let changed = false;
		if (pathname !== null && this.activeRoutePath !== normalizedPath) {
			this.activeRoutePath = normalizedPath;
			changed = true;
		}
		if (this.activeRouteKey !== key) {
			this.markObsoleteInFlightKey(this.activeRouteKey, key);
			this.activeRouteKey = key;
			changed = true;
		}
		if (changed) this.pruneObsoleteCacheStates();
	}

	private isActiveRouteKey(key: string): boolean {
		return this.activeRouteKey !== null && key === this.activeRouteKey;
	}

	/**
	 * Remove failure records for keys that never retained cached data. An
	 * unrelated successful fetch must not leave an off-route dead key pinning
	 * the global stale indicator forever; the current route's own failed key is
	 * retained until it recovers/retries, and cached fallbacks are preserved
	 * until their own key recovers.
	 */
	private pruneObsoleteCacheStates() {
		let changed = false;
		const next = { ...this.cacheStates };
		for (const [key, state] of Object.entries(next)) {
			const activeRouteFailure = state.failed && this.isActiveRouteKey(key);
			if (!this.cache.has(key) && state.inFlightCount === 0 && !activeRouteFailure) {
				delete next[key];
				changed = true;
			}
		}
		if (changed) this.cacheStates = next;
		this.pruneCacheBookkeeping();
	}

	/**
	 * Drop per-key bookkeeping that no longer protects any in-flight request or
	 * cache entry. Epoch entries are retained while any request for the key is
	 * in flight (including requests from older epochs); settlement entries are
	 * retained while a request is in flight, cached data exists, or cache state
	 * (including an active-route failure) still exists.
	 */
	private pruneCacheBookkeeping() {
		for (const key of [...this.cacheInvalidationEpochs.keys()]) {
			if (!this.hasInFlightCacheRequest(key)) {
				this.cacheInvalidationEpochs.delete(key);
			}
		}
		const settlementKeys = new Set<string>([
			...this.cacheSettlementSeq.keys(),
			...this.cacheSettlementErrors.keys()
		]);
		for (const key of settlementKeys) {
			if (
				!this.hasInFlightCacheRequest(key) &&
				!this.cache.has(key) &&
				!this.cacheStates[key]
			) {
				this.cacheSettlementSeq.delete(key);
				this.cacheSettlementErrors.delete(key);
			}
		}
	}

	/**
	 * Mirror a failed out-of-band refresh (e.g. dashboard) onto an existing
	 * cached entry so off-route global stale indicators remain honest until
	 * that key recovers. A first-ever failure with no cached data does not
	 * fabricate a fallback/stale entry.
	 */
	recordCacheFallback(key: string, error: string, timestamp = Date.now()) {
		const entry = this.cache.get(key);
		if (!entry) return;
		this.updateCacheState(key, {
			lastSuccessAt: entry.timestamp,
			lastAttemptAt: timestamp,
			lastErrorAt: timestamp,
			lastError: error,
			stale: true,
			fallback: true,
			failed: true
		});
	}

	/** Synchronize a cache key that was refreshed outside cachedFetch (e.g. dashboard). */
	recordCacheSuccess(key: string, data: unknown, timestamp = Date.now(), ttlMs?: number) {
		const previousEntry = this.cache.get(key);
		this.cache.set(key, {
			data,
			timestamp,
			ttl: ttlMs ?? previousEntry?.ttl ?? this.LIST_TTL
		});
		this.updateCacheState(key, {
			lastSuccessAt: timestamp,
			lastAttemptAt: timestamp,
			lastErrorAt: null,
			lastError: null,
			stale: false,
			fallback: false,
			failed: false
		});
		this.pruneObsoleteCacheStates();
	}

	private authExpiredError(): Error {
		return Object.assign(new Error('Session expired. Please log in again.'), {
			status: 401
		});
	}

	private staleSessionError(): Error {
		return new StaleSessionError();
	}

	private isStaleSessionError(error: unknown): boolean {
		return error instanceof StaleSessionError;
	}

	private cacheInvalidationEpoch(key: string): number {
		return this.cacheInvalidationEpochs.get(key) ?? 0;
	}

	private bumpCacheInvalidation(key: string): void {
		this.cacheInvalidationEpochs.set(key, ++this.cacheInvalidationSeq);
	}

	private isCacheRequestInvalidated(key: string, requestEpoch: number): boolean {
		return this.cacheInvalidationEpoch(key) !== requestEpoch;
	}

	private collectMatchingCacheKeys(prefix: string): string[] {
		const keys = new Set<string>();
		for (const k of this.cache.keys()) if (k.startsWith(prefix)) keys.add(k);
		for (const k of this.cacheInFlightRequests.keys()) if (k.startsWith(prefix)) keys.add(k);
		for (const k of Object.keys(this.cacheStates)) if (k.startsWith(prefix)) keys.add(k);
		for (const k of this.forcedRefreshKeys) if (k.startsWith(prefix)) keys.add(k);
		for (const k of this.obsoleteInFlightKeys) if (k.startsWith(prefix)) keys.add(k);
		for (const k of this.cacheSettlementSeq.keys()) if (k.startsWith(prefix)) keys.add(k);
		for (const k of this.cacheSettlementErrors.keys()) if (k.startsWith(prefix)) keys.add(k);
		for (const k of this.cacheInvalidationEpochs.keys()) if (k.startsWith(prefix)) keys.add(k);
		return [...keys];
	}

	private discardCacheRequestTracking(key: string, requestId: number): void {
		this.removeCacheRequestTracking(key, requestId);
	}

	private isSupersededCacheSettlement(key: string, requestId: number): boolean {
		const latestSettled = this.cacheSettlementSeq.get(key) ?? 0;
		return requestId < latestSettled;
	}

	private settleCacheRequest(key: string, requestId: number): void {
		const latestSettled = this.cacheSettlementSeq.get(key) ?? 0;
		if (requestId > latestSettled) this.cacheSettlementSeq.set(key, requestId);
	}

	private latestSettledCacheValue<T>(key: string, fallbackError: unknown): T {
		const cached = this.cache.get(key) as { data: T } | undefined;
		if (cached) return cached.data;
		if (this.cacheSettlementErrors.has(key)) throw this.cacheSettlementErrors.get(key);
		throw fallbackError;
	}

	async cachedFetch<T>(
		key: string,
		fetcher: () => Promise<T>,
		ttlMs?: number,
		options?: { force?: boolean }
	): Promise<T> {
		if (!browser) return fetcher();
		const cacheEpoch = this.cacheEpoch;
		const authEpoch = this.authEpochValue;
		if (this.authExpired) throw this.authExpiredError();
		const entry = this.cache.get(key) as { data: T; timestamp: number; ttl: number } | undefined;
		const forcedRefresh = this.forcedRefreshKeys.has(key);
		if (forcedRefresh) this.forcedRefreshKeys.delete(key);
		const forced = forcedRefresh || options?.force === true;
		const priorState = this.cacheStates[key];
		const degraded = Boolean(priorState?.failed || priorState?.fallback || priorState?.stale);
		if (entry && this.isCacheFresh(entry) && !forced && !degraded) return entry.data;

		const invalidationEpoch = this.cacheInvalidationEpoch(key);
		const requestId = this.beginCacheRequest(key, invalidationEpoch);
		try {
			let fetchResult: { ok: true; value: T } | { ok: false; error: unknown };
			try {
				fetchResult = { ok: true, value: await fetcher() };
			} catch (error) {
				fetchResult = { ok: false, error };
			}
			if (!fetchResult.ok) {
				const err = fetchResult.error;
				if (this.isStaleSessionError(err)) throw err;
				// Session epoch changes take precedence over auth-expired handling:
				// an old-session settlement must reject as stale before any cache-state
				// mutation, including stale/fallback/failed failure records.
				if (cacheEpoch !== this.cacheEpoch || authEpoch !== this.authEpochValue) {
					throw this.staleSessionError();
				}
				if (this.isCacheRequestInvalidated(key, invalidationEpoch)) {
					// An invalidated request may still establish auth expiry, matching
					// superseded settlement behavior, but must not write cache state or
					// stale fallback data from before invalidation. Return a newer
					// post-invalidation cached value/error unchanged if one settled;
					// otherwise reject with a coded invalidation error preserving this
					// request's original error as its cause.
					if (this.authExpired || isAuthExpiryError(err)) {
						if (!this.authExpired) this.markAuthExpired();
						throw isAuthExpiryError(err) ? err : this.authExpiredError();
					}
					return this.latestSettledCacheValue<T>(key, cacheInvalidatedError(err));
				}
				if (this.isSupersededCacheSettlement(key, requestId)) {
					if (this.authExpired || isAuthExpiryError(err)) {
						if (!this.authExpired) this.markAuthExpired();
						throw isAuthExpiryError(err) ? err : this.authExpiredError();
					}
					return this.latestSettledCacheValue<T>(key, cacheSupersededError(err));
				}
				this.settleCacheRequest(key, requestId);
				this.cacheSettlementErrors.set(key, err);
				const now = Date.now();
				const message = err instanceof Error ? err.message : 'Request failed';
				if (this.authExpired) {
					// Never serve cached protected data after session expiry, even if
					// the request failed while another surface established the 401.
					const authErr = isAuthExpiryError(err) ? err : this.authExpiredError();
					this.updateCacheState(key, {
						lastAttemptAt: now,
						lastErrorAt: now,
						lastError: message,
						stale: true,
						fallback: false,
						failed: true
					});
					throw authErr;
				}
				if (isAuthExpiryError(err)) {
					this.markAuthExpired();
				}
				if (this.authExpired) {
					const authErr = isAuthExpiryError(err) ? err : this.authExpiredError();
					this.updateCacheState(key, {
						lastAttemptAt: now,
						lastErrorAt: now,
						lastError: message,
						stale: true,
						fallback: false,
						failed: true
					});
					throw authErr;
				}
				if (entry) {
					// TODO: integrate structured logger instead of console
					// eslint-disable-next-line no-console
					console.warn(`[liveState] fetch error for key "${key}", returning stale data`, err);
					this.updateCacheState(key, {
						lastSuccessAt: entry.timestamp,
						lastAttemptAt: now,
						lastErrorAt: now,
						lastError: message,
						stale: true,
						fallback: true,
						failed: true
					});
					return entry.data;
				}
				this.updateCacheState(key, {
					lastAttemptAt: now,
					lastErrorAt: now,
					lastError: message,
					stale: true,
					fallback: false,
					failed: true
				});
				throw err;
			}

			// Check session epoch before auth-expired handling: a request that
			// began in an old session must reject as stale without entering the
			// auth-expired failure path or mutating cache state.
			if (cacheEpoch !== this.cacheEpoch || authEpoch !== this.authEpochValue) {
				throw this.staleSessionError();
			}
			if (this.authExpired) throw this.authExpiredError();
			if (this.isCacheRequestInvalidated(key, invalidationEpoch)) {
				// Return newer post-invalidation data/error unchanged if one settled;
				// otherwise reject with a coded invalidation error rather than
				// writing stale data.
				return this.latestSettledCacheValue<T>(key, cacheInvalidatedError());
			}
			if (this.isSupersededCacheSettlement(key, requestId)) {
				return this.latestSettledCacheValue<T>(key, cacheSupersededError());
			}
			this.settleCacheRequest(key, requestId);
			this.cacheSettlementErrors.delete(key);
			const data = fetchResult.value;
			const now = Date.now();
			this.cache.set(key, { data, timestamp: now, ttl: ttlMs ?? this.LIST_TTL });
			// Recovery is per key: a success clears only this key's failure/fallback
			// state and never prunes unrelated active or stale cache entries.
			this.updateCacheState(key, {
				lastSuccessAt: now,
				lastAttemptAt: now,
				lastErrorAt: null,
				lastError: null,
				stale: false,
				fallback: false,
				failed: false
			});
			this.pruneObsoleteCacheStates();
			return data;
		} finally {
			if (this.isCacheRequestInvalidated(key, invalidationEpoch)) {
				// Invalidation already dropped this request's cache state; only remove
				// tracking without re-creating cache state or touching newer requests.
				this.discardCacheRequestTracking(key, requestId);
			} else {
				this.endCacheRequest(key, requestId);
				if (cacheEpoch !== this.cacheEpoch || authEpoch !== this.authEpochValue) {
					// A request from an old session must not leave behind an empty
					// placeholder cache state that external reader surfaces treat as
					// current-session state. Only remove a neutral placeholder so a
					// new-session request/failure for the same key is preserved.
					const state = this.cacheStates[key];
					if (
						!this.cache.has(key) &&
						state &&
						state.inFlightCount === 0 &&
						!state.failed &&
						!state.fallback &&
						!state.stale &&
						state.lastSuccessAt === null
					) {
						const next = { ...this.cacheStates };
						delete next[key];
						this.cacheStates = next;
					}
				}
				// An obsolete key whose request just settled must not keep its dead
				// failure record pinning the global stale indicator until some
				// unrelated fetch happens to prune it.
				if (this.obsoleteInFlightKeys.has(key)) {
					if ((this.cacheStates[key]?.inFlightCount ?? 0) === 0) {
						this.obsoleteInFlightKeys.delete(key);
					}
					this.pruneObsoleteCacheStates();
				}
			}
			this.pruneCacheBookkeeping();
		}
	}

	private invalidateCacheKeyState(key: string): void {
		this.cache.delete(key);
		this.forcedRefreshKeys.delete(key);
		this.obsoleteInFlightKeys.delete(key);
		// Keep in-flight request epochs tracked until those requests settle; the
		// epoch bump below ensures they are discarded rather than repopulating.
		this.cacheSettlementSeq.delete(key);
		this.cacheSettlementErrors.delete(key);
		this.bumpCacheInvalidation(key);
		if (key in this.cacheStates) {
			const next = { ...this.cacheStates };
			delete next[key];
			this.cacheStates = next;
		}
	}

	invalidateCache(key: string) {
		if (!browser) return;
		this.invalidateCacheKeyState(key);
		this.pruneCacheBookkeeping();
	}

	invalidateCachePattern(prefix: string) {
		if (!browser) return;
		const matchingKeys = this.collectMatchingCacheKeys(prefix);
		for (const key of matchingKeys) {
			this.invalidateCacheKeyState(key);
		}
		this.pruneCacheBookkeeping();
	}

	clearCache() {
		this.cacheEpoch += 1;
		const inFlightKeys = new Set(this.cacheInFlightRequests.keys());
		for (const key of [...this.cacheInvalidationEpochs.keys()]) {
			if (!inFlightKeys.has(key)) {
				this.cacheInvalidationEpochs.delete(key);
			}
		}
		for (const key of inFlightKeys) {
			this.bumpCacheInvalidation(key);
		}
		this.cache.clear();
		this.forcedRefreshKeys.clear();
		this.cacheSettlementSeq.clear();
		this.cacheSettlementErrors.clear();
		this.obsoleteInFlightKeys.clear();
		this.cacheStates = {};
	}

	// Polling
	private inventoryPollId: ReturnType<typeof setInterval> | null = null;
	private inventoryPollIntervalMs = FRESHNESS_POLICY.poll.inventoryMs;

	startInventoryPolling(intervalMs = FRESHNESS_POLICY.poll.inventoryMs) {
		// Idempotent: repeated mounts/recoveries must not stack pollers.
		if (this.inventoryPollId) return;
		this.inventoryPollIntervalMs = intervalMs;
		this.inventoryPollId = setInterval(() => {
			if (this.authExpired || !isLoggedIn()) return;
			// Coalesce/skip poll ticks while an acquisition is in flight; a slow
			// multi-page crawl must not stack overlapping poller requests.
			if (this.inventoryInFlight || this.inventoryUpdating) return;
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

	/** Accessible shell refresh: drop cached page data, refetch inventory and current route. */
	async refreshNow(): Promise<void> {
		if (!browser || this.authExpired) return;
		// Dead off-route failed keys without cached data cannot be revalidated and
		// must not pin the global stale indicator; the active route's failed key
		// is retained until the refresh retry settles, and cached fallbacks are
		// forced below.
		this.pruneObsoleteCacheStates();
		// Force route data reloads while keeping the existing entries available
		// as stale fallbacks if the refresh cannot reach the control plane.
		for (const key of this.cache.keys()) this.forcedRefreshKeys.add(key);
		const tasks: Promise<unknown>[] = [];
		if (isLoggedIn()) {
			tasks.push(this.fetchInventory({ force: true }));
		} else {
			this.inventoryLoading = false;
		}
		try {
			tasks.push(Promise.resolve(refreshAll()));
		} catch (err) {
			tasks.push(Promise.reject(err));
		}
		// The root universal loader is side-effect-free so hover preloading
		// cannot fetch; the dashboard store owns route-entry and refresh-now
		// overview acquisition.
		tasks.push(dashboard.refresh());
		try {
			await Promise.allSettled(tasks);
		} finally {
			this.forcedRefreshKeys.clear();
		}
	}

	async invalidateAndRefresh(opts: InvalidateOpts = {}) {
		if (!browser) return;
		const sessionEpoch = operationOutcomes.epoch;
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

		try {
			if (opts.sidebar) {
				await this.fetchInventory({ force: true });
				if (operationOutcomes.epoch !== sessionEpoch) return;
			}
			await refreshAll();
		} catch (err) {
			// A refresh failing after the session was cleared must not propagate
			// into stale error/outcome reporting.
			if (operationOutcomes.epoch !== sessionEpoch) return;
			throw err;
		}
		if (operationOutcomes.epoch !== sessionEpoch) return;
		operationOutcomes.recordRefreshSuccess(refreshScope);

		if (opts.delayMs && opts.delayMs > 0) {
			setTimeout(() => {
				if (operationOutcomes.epoch !== sessionEpoch) return;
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
					tasks.push(this.fetchInventory({ force: true }));
				}
				tasks.push(refreshAll());
				Promise.all(tasks)
					.then(() => {
						if (operationOutcomes.epoch !== sessionEpoch) return;
						operationOutcomes.recordRefreshSuccess(refreshScope);
					})
					.catch((err) => {
						if (operationOutcomes.epoch !== sessionEpoch) return;
						if (opts.onDeferredRefreshError) {
							opts.onDeferredRefreshError(err);
						} else {
							const message = err instanceof Error && err.message ? err.message : 'Refresh failed';
							toast.error(
								`State refresh failed: ${message}. Displayed data may be stale, so reconcile before retrying.`,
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
registerSessionResetListener((options) => liveState.resetInventory(options));
