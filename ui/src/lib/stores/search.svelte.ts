import { registerSessionResetListener } from './session-reset.ts';
import { browser } from '$app/env';
import Fuse from 'fuse.js';
import type { FuseResultMatch } from 'fuse.js';
import type { VM, Image, Network, NodeWithResources } from '#lib/api/types.ts';
import { OPERATOR_VOCABULARY, searchSynonymKeys } from '#lib/shell/operator-vocabulary.ts';
import { ROUTE_INTENTS, routeIntentHref } from '#lib/shell/route-intent.ts';

// Types
export type SearchItemType = 'vm' | 'node' | 'image' | 'network' | 'page' | 'action';

export interface SearchItem {
  id: string;
  type: SearchItemType;
  name: string;
  description?: string;
  route?: string;
  keywords?: string;
  /** Stable resource identifier shown separately from the display name. */
  resourceId?: string;
  /** Placement context for resources that live on a host. */
  hostContext?: string;
  /** Operator label key/value tokens for VM label matching. */
  labelTokens?: string;
  meta?: Record<string, unknown>;
}

export interface SearchResult {
  item: SearchItem;
  score: number;
  matches?: readonly FuseResultMatch[];
}

export interface SearchCoverage {
  inventoryLoading: boolean;
  inventoryLoaded: boolean;
  inventoryError: string | null;
  hostsCount: number;
  instancesCount: number;
}

export interface SearchGroup {
  type: SearchItemType;
  results: SearchResult[];
}

function synonymsFor(key: keyof typeof OPERATOR_VOCABULARY): string {
  const term = OPERATOR_VOCABULARY[key];
  return [term.singular, term.plural, ...term.searchSynonyms, ...term.apiIdentifiers].join(' ');
}

// Page definitions for search
const pages: SearchItem[] = [
  { id: 'overview', type: 'page', name: 'Overview', description: 'Cloud, host, and instance health and recent activity', route: '/', keywords: 'dashboard home overview' },
  { id: 'clusters', type: 'page', name: OPERATOR_VOCABULARY.cloud.plural, description: OPERATOR_VOCABULARY.cloud.meaning, route: '/clusters', keywords: synonymsFor('cloud') },
  { id: 'nodes', type: 'page', name: OPERATOR_VOCABULARY.host.plural, description: OPERATOR_VOCABULARY.host.meaning, route: '/nodes', keywords: synonymsFor('host') },
  { id: 'vms', type: 'page', name: OPERATOR_VOCABULARY.instance.plural, description: OPERATOR_VOCABULARY.instance.meaning, route: '/vms', keywords: synonymsFor('instance') },
  { id: 'volumes', type: 'page', name: OPERATOR_VOCABULARY.volume.plural, description: OPERATOR_VOCABULARY.volume.meaning, route: '/volumes', keywords: synonymsFor('volume') },
  { id: 'images', type: 'page', name: OPERATOR_VOCABULARY.image.plural, description: OPERATOR_VOCABULARY.image.meaning, route: '/images', keywords: synonymsFor('image') },
  { id: 'networks', type: 'page', name: OPERATOR_VOCABULARY.network.plural, description: OPERATOR_VOCABULARY.network.meaning, route: '/networks', keywords: synonymsFor('network') },
  { id: 'tasks', type: 'page', name: OPERATOR_VOCABULARY.task.plural, description: OPERATOR_VOCABULARY.task.meaning, route: '/tasks', keywords: synonymsFor('task') },
  { id: 'events', type: 'page', name: OPERATOR_VOCABULARY.event.plural, description: OPERATOR_VOCABULARY.event.meaning, route: '/events', keywords: synonymsFor('event') },
  { id: 'alerts', type: 'page', name: OPERATOR_VOCABULARY.alert.plural, description: OPERATOR_VOCABULARY.alert.meaning, route: '/alerts', keywords: synonymsFor('alert') },
  { id: 'maintenance', type: 'page', name: 'Maintenance', description: 'Maintenance windows and host draining', route: '/maintenance', keywords: 'maintenance drain upgrade' },
  { id: 'settings', type: 'page', name: 'Settings', description: 'Environment, access, hypervisor settings, and quotas', route: '/settings', keywords: 'settings configuration preferences quotas' },
  { id: 'quotas', type: 'page', name: 'Quotas', description: 'Allocated usage against configured quotas', route: '/quotas', keywords: 'quotas quota limits usage vcpu memory storage networks instances' }
];

// Navigation and form-opening commands. Selecting an action only navigates;
// it never submits a mutation.
const commandActions: SearchItem[] = [
  { id: 'go-overview', type: 'action', name: 'Go to Overview', description: 'Open fleet overview', route: '/', keywords: 'open navigate view overview dashboard' },
  { id: 'go-clusters', type: 'action', name: 'Go to Clouds', description: 'Open cloud inventory', route: '/clusters', keywords: 'open navigate view clouds clusters' },
  { id: 'go-vms', type: 'action', name: 'Go to Instances', description: 'Open instance inventory', route: '/vms', keywords: 'open navigate view instances vms' },
  { id: 'go-hosts', type: 'action', name: 'Go to Hosts', description: 'Open host inventory', route: '/nodes', keywords: 'open navigate view hosts nodes' },
  { id: 'go-networks', type: 'action', name: 'Go to Networks', description: 'Open network inventory', route: '/networks', keywords: 'open navigate view networks' },
  { id: 'go-volumes', type: 'action', name: 'Go to Volumes', description: 'Open volume inventory', route: '/volumes', keywords: 'open navigate view volumes' },
  { id: 'go-images', type: 'action', name: 'Go to Images', description: 'Open image library', route: '/images', keywords: 'open navigate view images' },
  { id: 'go-settings', type: 'action', name: 'Go to Settings', description: 'Open settings', route: '/settings', keywords: 'open navigate view settings preferences' },
  { id: 'go-alerts', type: 'action', name: 'Go to Alerts', description: 'Open alerts', route: '/alerts', keywords: 'open navigate view alerts incidents' },
  { id: 'create-instance', type: 'action', name: 'Create instance', description: 'Open the create instance form', route: routeIntentHref(ROUTE_INTENTS.createInstance), keywords: 'create new launch instance' },
  { id: 'create-network', type: 'action', name: 'Create network', description: 'Open the create network form', route: routeIntentHref(ROUTE_INTENTS.createNetwork), keywords: 'create new network' },
  { id: 'create-volume', type: 'action', name: 'Create volume', description: 'Open the create volume form', route: routeIntentHref(ROUTE_INTENTS.createVolume), keywords: 'create new allocate volume storage disk' },
  { id: 'import-image', type: 'action', name: 'Import image', description: 'Open the import image form', route: routeIntentHref(ROUTE_INTENTS.importImage), keywords: 'import upload image template iso' }
];

// State
let searchIndex = $state<SearchItem[]>([...pages, ...commandActions]);
let recentSearches = $state<SearchItem[]>([]);
let fuse = $state<Fuse<SearchItem> | null>(null);
let isOpen = $state(false);
let searchQuery = $state('');
let debounceTimer = $state<number | null>(null);
let coverage = $state<SearchCoverage>({
  inventoryLoading: false,
  inventoryLoaded: false,
  inventoryError: null,
  hostsCount: 0,
  instancesCount: 0
});

const RECENT_SEARCHES_KEY = 'chv-recent-searches';
const MAX_RECENT_SEARCHES = 10;
const MAX_RECENT_TEXT_LENGTH = 200;
const DEBOUNCE_MS = 300;

type RecentItemType = 'page' | 'action' | 'vm' | 'node';

/**
 * Minimal metadata persisted for recents. Never store descriptions, host
 * placement, IP/state metadata, keywords, or routes: routes are re-derived
 * from canonical pages/actions or the loaded resource inventory.
 */
interface PersistedRecentSearch {
  id: string;
  type: RecentItemType;
  name: string;
}

const RECENT_ITEM_TYPES = new Set<RecentItemType>(['page', 'action', 'vm', 'node']);

// Initialize fuse
function initFuse() {
  fuse = new Fuse(searchIndex, {
    // Prose descriptions/meanings are display copy, not search vocabulary.
    // Index only explicit names, IDs, and keyword tokens so incidental
    // substrings in sentences never surface unrelated pages.
    keys: [
      { name: 'name', weight: 0.55 },
      { name: 'id', weight: 0.25 },
      { name: 'keywords', weight: 0.2 }
    ],
    threshold: 0.2,
    includeScore: true,
    includeMatches: true
  });
}

function sanitizeRecentText(value: unknown): string | null {
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  if (!trimmed || trimmed.length > MAX_RECENT_TEXT_LENGTH) return null;
  if (/[\u0000-\u001f\u007f]/.test(trimmed)) return null;
  return trimmed;
}

function parsePersistedRecent(value: unknown): PersistedRecentSearch | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const raw = value as Record<string, unknown>;
  const id = sanitizeRecentText(raw.id);
  const name = sanitizeRecentText(raw.name);
  if (!id || !name || typeof raw.type !== 'string') return null;
  if (!RECENT_ITEM_TYPES.has(raw.type as RecentItemType)) return null;
  return { id, type: raw.type as RecentItemType, name };
}

function toPersistedRecent(item: SearchItem): PersistedRecentSearch | null {
  return parsePersistedRecent({ id: item.id, type: item.type, name: item.name });
}

function findCanonicalItem(type: SearchItemType, id: string): SearchItem | undefined {
  return (
    searchIndex.find((item) => item.type === type && item.id === id) ??
    (type === 'page'
      ? pages.find((item) => item.id === id)
      : type === 'action'
        ? commandActions.find((item) => item.id === id)
        : undefined)
  );
}

function defaultResourceRoute(type: 'vm' | 'node', id: string): string {
  return `/${type === 'vm' ? 'vms' : 'nodes'}/${encodeURIComponent(id)}`;
}

function sanitizeRecentItem(item: SearchItem): SearchItem | null {
  const id = sanitizeRecentText(item.id);
  const name = sanitizeRecentText(item.name);
  if (!id || !name || !RECENT_ITEM_TYPES.has(item.type as RecentItemType)) return null;

  const canonical = findCanonicalItem(item.type, id);
  if (item.type === 'page' || item.type === 'action') {
    if (!canonical?.route) return null;
    return { ...item, id, name, route: canonical.route, resourceId: undefined };
  }

  return {
    ...item,
    id,
    name,
    route: canonical?.route ?? defaultResourceRoute(item.type as 'vm' | 'node', id),
    resourceId: item.resourceId ?? id
  };
}

function recentItemFromPersisted(record: PersistedRecentSearch): SearchItem | null {
  const canonical = findCanonicalItem(record.type, record.id);
  if (canonical) return canonical;
  if (record.type === 'vm' || record.type === 'node') {
    return {
      id: record.id,
      type: record.type,
      name: record.name,
      route: defaultResourceRoute(record.type, record.id),
      resourceId: record.id
    };
  }
  return null;
}

// Load recent searches from localStorage
export function loadRecentSearches() {
  if (!browser) return;

  try {
    const stored = localStorage.getItem(RECENT_SEARCHES_KEY);
    if (!stored) {
      recentSearches = [];
      return;
    }
    const parsed = JSON.parse(stored);
    const records = Array.isArray(parsed)
      ? parsed
          .map(parsePersistedRecent)
          .filter((record): record is PersistedRecentSearch => record !== null)
      : [];
    const seen = new Set<string>();
    const next: SearchItem[] = [];
    for (const record of records) {
      const key = `${record.type}:${record.id}`;
      if (seen.has(key)) continue;
      const item = recentItemFromPersisted(record);
      if (!item) continue;
      seen.add(key);
      next.push(item);
      if (next.length >= MAX_RECENT_SEARCHES) break;
    }
    recentSearches = next;
    // Rewrite any legacy/invalid payload as minimal validated metadata.
    saveRecentSearches();
  } catch {
    recentSearches = [];
    try {
      localStorage.removeItem(RECENT_SEARCHES_KEY);
    } catch {
      // Ignore storage errors
    }
  }
}

// Save recent searches to localStorage
function saveRecentSearches() {
  if (!browser) return;

  try {
    const records = recentSearches
      .slice(0, MAX_RECENT_SEARCHES)
      .map(toPersistedRecent)
      .filter((record): record is PersistedRecentSearch => record !== null);
    if (records.length === 0) {
      localStorage.removeItem(RECENT_SEARCHES_KEY);
    } else {
      localStorage.setItem(RECENT_SEARCHES_KEY, JSON.stringify(records));
    }
  } catch {
    // Ignore storage errors
  }
}

function persistRecentSearches() {
  recentSearches = recentSearches.slice(0, MAX_RECENT_SEARCHES);
  saveRecentSearches();
}

// Add to recent searches
export function addToRecentSearches(item: SearchItem) {
  const sanitized = sanitizeRecentItem(item);
  if (!sanitized) return;
  recentSearches = recentSearches.filter(
    (r) => r.id !== sanitized.id || r.type !== sanitized.type
  );
  recentSearches = [sanitized, ...recentSearches].slice(0, MAX_RECENT_SEARCHES);
  persistRecentSearches();
}

export function removeFromRecentSearches(item: SearchItem) {
  const next = recentSearches.filter(r => r.id !== item.id || r.type !== item.type);
  if (next.length !== recentSearches.length) {
    recentSearches = next;
    persistRecentSearches();
  }
}

// Clear recent searches
export function clearRecentSearches() {
  recentSearches = [];
  if (!browser) return;
  try {
    localStorage.removeItem(RECENT_SEARCHES_KEY);
  } catch {
    // Ignore storage errors
  }
}

/** Clear session-scoped search state when logging out or switching accounts. */
export function resetSearchSession() {
  clearRecentSearches();
  closeSearch();
  searchIndex = [...pages, ...commandActions];
  coverage = {
    inventoryLoading: false,
    inventoryLoaded: false,
    inventoryError: null,
    hostsCount: 0,
    instancesCount: 0
  };
  initFuse();
}

function searchKey(item: SearchItem): string {
  return `${item.type}:${item.id}`;
}

function isResourceType(type: SearchItemType): boolean {
  return type === 'vm' || type === 'node' || type === 'image' || type === 'network';
}

function isIndexedResourceType(type: SearchItemType): boolean {
  return type === 'vm' || type === 'node';
}

function pruneStaleRecentResources() {
  // Once the authorized loaded inventory is available, recents may only point
  // at resource kinds the palette actually indexed from that inventory.
  // Unsupported/unindexed resource kinds and removed resources are dropped
  // instead of being offered as dead or falsely "deleted" targets.
  if (!coverage.inventoryLoaded) return;
  const available = new Set(searchIndex.map(searchKey));
  const next = recentSearches.filter((item) => {
    if (!isResourceType(item.type)) return true;
    if (!isIndexedResourceType(item.type)) return false;
    return available.has(searchKey(item));
  });
  if (next.length !== recentSearches.length) {
    recentSearches = next;
    persistRecentSearches();
  }
}

// Build search index from data. Resources come only from the caller's already
// authorized inventory payload; buildSearchIndex never performs a fetch.
export function buildSearchIndex(data: {
  nodes?: NodeWithResources[];
  vms?: VM[];
  images?: Image[];
  networks?: Network[];
  includeActions?: boolean;
}) {
  const items: SearchItem[] = data.includeActions
    ? [...pages, ...commandActions]
    : [...pages];
  const nodeById = new Map<string, NodeWithResources>();
  for (const node of data.nodes ?? []) {
    nodeById.set(node.id, node);
  }

  // Add Hosts (API identifier: nodes)
  if (data.nodes) {
    for (const node of data.nodes) {
      const displayName = node.name || node.hostname || node.id;
      items.push({
        id: node.id,
        type: 'node',
        name: displayName,
        description: `Status: ${node.status}`,
        route: `/nodes/${node.id}`,
        keywords: `${synonymsFor('host')} ${displayName} ${node.id} ${node.status}`,
        resourceId: node.id,
        meta: {
          status: node.status
        }
      });
    }
  }

  // Add Instances (API identifier: vms)
  if (data.vms) {
    for (const vm of data.vms) {
      const hostId = vm.node_id ?? '';
      const host = hostId ? nodeById.get(hostId) : undefined;
      const hostContext = host
        ? `Host ${host.name || host.hostname || host.id} (${host.id})`
        : hostId
          ? `Host ${hostId}`
          : 'Host unassigned';
      const labelTokens = Object.entries(vm.labels ?? {})
        .map(([key, value]) => `${key}=${value} ${key} ${value}`)
        .join(' ');
      items.push({
        id: vm.id,
        type: 'vm',
        name: vm.name,
        description: `State: ${vm.actual_state}${vm.ip_address ? ` · IP: ${vm.ip_address}` : ''}`,
        route: `/vms/${vm.id}`,
        keywords: `${synonymsFor('instance')} ${vm.name} ${vm.id} ${vm.actual_state} ${hostId} ${host?.name ?? ''} ${vm.ip_address ?? ''} ${labelTokens}`.trim(),
        resourceId: vm.id,
        hostContext,
        labelTokens,
        meta: {
          state: vm.actual_state,
          ip: vm.ip_address,
          hostId,
          hostName: host?.name
        }
      });
    }
  }

  // Add Images
  if (data.images) {
    for (const img of data.images) {
      items.push({
        id: img.id,
        type: 'image',
        name: img.name,
        description: `${img.os_family} | ${img.architecture}`,
        route: '/images',
        keywords: `${synonymsFor('image')} ${img.name} ${img.id} ${img.os_family} ${img.architecture} ${img.format}`,
        resourceId: img.id,
        meta: {
          osFamily: img.os_family,
          arch: img.architecture,
          format: img.format
        }
      });
    }
  }

  // Add Networks
  if (data.networks) {
    for (const net of data.networks) {
      items.push({
        id: net.id,
        type: 'network',
        name: net.name,
        description: `${net.mode}${net.bridge_name ? ` | ${net.bridge_name}` : ''}${net.cidr ? ` | ${net.cidr}` : ''}`,
        route: '/networks',
        keywords: `${synonymsFor('network')} ${net.name} ${net.id} ${net.mode} ${net.bridge_name ?? ''} ${net.cidr ?? ''}`,
        resourceId: net.id,
        meta: {
          mode: net.mode,
          bridge: net.bridge_name,
          cidr: net.cidr
        }
      });
    }
  }

  searchIndex = items;
  initFuse();
  pruneStaleRecentResources();
}

export function getSearchCoverage(): SearchCoverage {
  return coverage;
}

export function setSearchCoverage(next: SearchCoverage) {
  coverage = next;
  pruneStaleRecentResources();
}

export function getCommandActions(): SearchItem[] {
  return commandActions;
}

export function findIndexedItem(type: SearchItemType, id: string): SearchItem | undefined {
  return searchIndex.find((item) => item.type === type && item.id === id);
}

function itemTokenMatches(item: SearchItem, normalized: string): boolean {
  const fields = [item.name, item.id, item.resourceId ?? '', item.keywords ?? ''];
  return fields.some((field) => {
    const lower = field.trim().toLowerCase();
    if (lower === normalized) return true;
    return lower
      .split(/[^a-z0-9]+/)
      .filter(Boolean)
      .includes(normalized);
  });
}

function normalizePhrase(value: string): string {
  return value
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, ' ')
    .trim();
}

function itemSearchText(item: SearchItem): string {
  if (isResourceType(item.type)) {
    return [
      item.name,
      item.id,
      item.resourceId ?? '',
      item.keywords ?? '',
      item.hostContext ?? ''
    ].join(' ');
  }
  return [item.name, item.id, item.keywords ?? ''].join(' ');
}

function itemMatchesQuery(item: SearchItem, normalizedQuery: string): boolean {
  if (!normalizedQuery) return false;
  const searchable = normalizePhrase(itemSearchText(item));
  if (isResourceType(item.type)) {
    // Resources match identity, placement, and their own type vocabulary
    // (Instances/VMs, Hosts/Nodes) as a normalized phrase. This keeps fuzzy
    // matches from surfacing sibling resources (for example, web-server vs
    // db-server) while making synonyms behave consistently at every length.
    return searchable.includes(normalizedQuery);
  }
  const tokens = normalizedQuery.split(' ').filter(Boolean);
  return tokens.every((token) => searchable.includes(token));
}

function exactMatchScore(item: SearchItem, normalizedQuery: string): number | null {
  const identityFields = [item.name, item.id, item.resourceId ?? '']
    .map(normalizePhrase)
    .filter(Boolean);
  if (identityFields.some((field) => field === normalizedQuery)) return -2;
  if (identityFields.some((field) => field.includes(normalizedQuery))) return -1;
  if (isResourceType(item.type)) {
    // Only operator labels (not host/placement keywords) receive the
    // resource match boost; keyword-only hits remain Fuse-scored.
    const labelText = normalizePhrase(item.labelTokens ?? '');
    if (labelText && labelText.includes(normalizedQuery)) return -1;
  }
  if (!isResourceType(item.type)) {
    const keywordTokens = normalizePhrase(item.keywords ?? '').split(' ');
    if (keywordTokens.includes(normalizedQuery)) return -1;
    const searchable = normalizePhrase(itemSearchText(item));
    const tokens = normalizedQuery.split(' ').filter(Boolean);
    if (tokens.length > 1 && tokens.every((token) => searchable.includes(token))) return -1;
  }
  return null;
}

// Search function with debounce
export function search(query: string): SearchResult[] {
  if (!query.trim()) {
    return [];
  }
  if (!fuse) initFuse();

  const normalized = query.trim().toLowerCase();
  const normalizedPhrase = normalizePhrase(query);
  if (!normalizedPhrase) {
    return [];
  }
  const merged = new Map<string, SearchResult>();
  const merge = (
    item: SearchItem,
    score: number,
    matches?: readonly FuseResultMatch[]
  ) => {
    if (!itemMatchesQuery(item, normalizedPhrase)) return;
    const key = searchKey(item);
    const existing = merged.get(key);
    if (!existing || score < existing.score) {
      merged.set(key, { item, score, matches: matches ?? existing?.matches });
    }
  };
  const collect = (searchTerm: string) => {
    for (const r of fuse!.search(searchTerm)) {
      merge(r.item, r.score ?? 1, r.matches);
    }
  };

  if (normalized.length >= 3) {
    collect(query);
    for (const item of searchIndex) {
      const score = exactMatchScore(item, normalizedPhrase);
      if (score !== null) merge(item, score);
    }
  } else if (normalized.length === 2) {
    // Two-character queries must match a whole token/field exactly; fuzzy
    // expansion at this length turns almost any pair of letters into noise.
    for (const item of searchIndex) {
      if (itemTokenMatches(item, normalized)) {
        merged.set(searchKey(item), { item, score: 0.1 });
      }
    }
  } else {
    // One-character queries only match an exact indexed name or ID.
    for (const item of searchIndex) {
      if (item.name.trim().toLowerCase() === normalized || item.id.trim().toLowerCase() === normalized) {
        merged.set(searchKey(item), { item, score: 0 });
      }
    }
  }

  // Accept familiar and legacy synonyms (VM -> Instances, node -> Hosts)
  // without changing route identifiers. Only inject canonical terms when the
  // original query actually matched a glossary token/synonym.
  for (const key of searchSynonymKeys(normalized)) {
    const term = OPERATOR_VOCABULARY[key];
    collect(term.plural);
    collect(term.singular);
  }
  return Array.from(merged.values()).sort((a, b) => a.score - b.score);
}

// Debounced search
export function searchDebounced(query: string, callback: (results: SearchResult[]) => void) {
  if (debounceTimer) {
    clearTimeout(debounceTimer);
  }

  debounceTimer = window.setTimeout(() => {
    searchQuery = query;
    callback(search(query));
  }, DEBOUNCE_MS);
}

const GROUP_ORDER: SearchItemType[] = ['action', 'page', 'vm', 'node', 'image', 'network'];

// Get grouped results in a stable presentation order.
export function getGroupedResults(results: SearchResult[]): Map<SearchItemType, SearchResult[]> {
  const grouped = new Map<SearchItemType, SearchResult[]>();
  for (const type of GROUP_ORDER) {
    if (results.some((result) => result.item.type === type)) {
      grouped.set(type, []);
    }
  }
  for (const result of results) {
    const type = result.item.type;
    if (!grouped.has(type)) {
      grouped.set(type, []);
    }
    grouped.get(type)!.push(result);
  }
  return grouped;
}

// Type labels for display
export const typeLabels: Record<SearchItemType, string> = {
  action: 'Actions',
  page: 'Pages',
  vm: 'Instances',
  node: 'Hosts',
  image: 'Images',
  network: 'Networks'
};

export const typeSingularLabels: Record<SearchItemType, string> = {
  action: 'Action',
  page: 'Page',
  vm: 'Instance',
  node: 'Host',
  image: 'Image',
  network: 'Network'
};

// Type icons (using simple identifiers that components can map to icons)
export const typeIcons: Record<SearchItemType, string> = {
  action: 'command',
  vm: 'server',
  node: 'server',
  image: 'image',
  network: 'network',
  page: 'file'
};

export function isResourceSearchItem(item: SearchItem): boolean {
  // Only vm/node are indexed from the shell's loaded authorized inventory;
  // image/network items are never presented as live indexed resources.
  return isIndexedResourceType(item.type);
}

// Modal state
export function openSearch() {
  isOpen = true;
  // Load recent searches if not loaded
  if (recentSearches.length === 0) {
    loadRecentSearches();
  }
}

export function closeSearch() {
  isOpen = false;
  searchQuery = '';
  if (debounceTimer) {
    clearTimeout(debounceTimer);
    debounceTimer = null;
  }
}

// Getters for state
export function getIsOpen(): boolean {
  return isOpen;
}

export function getSearchQuery(): string {
  return searchQuery;
}

export function getRecentSearches(): SearchItem[] {
  return recentSearches;
}

export function setSearchQuery(query: string) {
  searchQuery = query;
}

// Escape HTML entities to prevent XSS
function escapeHtml(str: string): string {
  return str
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

// Highlight matches in text
export function highlightMatches(text: string, matches: readonly FuseResultMatch[] | undefined, key: string): string {
  if (!matches) return escapeHtml(text);

  const match = matches.find(m => m.key === key);
  if (!match) return escapeHtml(text);

  let result = '';
  let lastIndex = 0;

  // Sort indices by start position
  const indices = [...match.indices].sort((a, b) => a[0] - b[0]);

  for (const [start, end] of indices) {
    result += escapeHtml(text.slice(lastIndex, start));
    result += `<mark class="search-highlight">${escapeHtml(text.slice(start, end + 1))}</mark>`;
    lastIndex = end + 1;
  }

  result += escapeHtml(text.slice(lastIndex));
  return result;
}

registerSessionResetListener(resetSearchSession);
