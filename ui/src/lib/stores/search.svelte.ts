import { browser } from '$app/env';
import Fuse from 'fuse.js';
import type { FuseResultMatch } from 'fuse.js';
import type { VM, Image, Network } from '#lib/api/types.ts';
import { OPERATOR_VOCABULARY, searchSynonymKeys } from '#lib/shell/operator-vocabulary.ts';

// Types
export type SearchItemType = 'vm' | 'image' | 'network' | 'page';

export interface SearchItem {
  id: string;
  type: SearchItemType;
  name: string;
  description?: string;
  route?: string;
  keywords?: string;
  meta?: Record<string, unknown>;
}

export interface SearchResult {
  item: SearchItem;
  score: number;
  matches?: readonly FuseResultMatch[];
}

// State
let searchIndex = $state<SearchItem[]>([]);
let recentSearches = $state<SearchItem[]>([]);
let fuse = $state<Fuse<SearchItem> | null>(null);
let isOpen = $state(false);
let searchQuery = $state('');
let debounceTimer = $state<number | null>(null);

const RECENT_SEARCHES_KEY = 'chv-recent-searches';
const MAX_RECENT_SEARCHES = 10;
const DEBOUNCE_MS = 300;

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
    threshold: 0.3,
    includeScore: true,
    includeMatches: true
  });
}

// Load recent searches from localStorage
export function loadRecentSearches() {
  if (!browser) return;
  
  try {
    const stored = localStorage.getItem(RECENT_SEARCHES_KEY);
    if (stored) {
      recentSearches = JSON.parse(stored);
    }
  } catch {
    recentSearches = [];
  }
}

// Save recent searches to localStorage
function saveRecentSearches() {
  if (!browser) return;
  
  try {
    localStorage.setItem(RECENT_SEARCHES_KEY, JSON.stringify(recentSearches.slice(0, MAX_RECENT_SEARCHES)));
  } catch {
    // Ignore storage errors
  }
}

// Add to recent searches
export function addToRecentSearches(item: SearchItem) {
  // Remove if already exists
  recentSearches = recentSearches.filter(r => r.id !== item.id || r.type !== item.type);
  // Add to front
  recentSearches = [item, ...recentSearches].slice(0, MAX_RECENT_SEARCHES);
  saveRecentSearches();
}

// Clear recent searches
export function clearRecentSearches() {
  recentSearches = [];
  saveRecentSearches();
}

// Build search index from data
export function buildSearchIndex(data: {
  vms?: VM[];
  images?: Image[];
  networks?: Network[];
}) {
  const items: SearchItem[] = [...pages];
  
  // Add VMs
  if (data.vms) {
    for (const vm of data.vms) {
      items.push({
        id: vm.id,
        type: 'vm',
        name: vm.name,
        description: `State: ${vm.actual_state}${vm.ip_address ? ` | IP: ${vm.ip_address}` : ''}`,
        route: `/vms/${vm.id}`,
        keywords: `${OPERATOR_VOCABULARY.instance.singular} ${OPERATOR_VOCABULARY.instance.plural} ${vm.name} ${vm.actual_state} ${vm.ip_address ?? ''}`,
        meta: {
          state: vm.actual_state,
          ip: vm.ip_address,
          vcpu: vm.vcpu,
          memory: vm.memory_mb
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
        keywords: `${OPERATOR_VOCABULARY.image.singular} ${OPERATOR_VOCABULARY.image.plural} ${img.os_family} ${img.architecture} ${img.format}`,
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
        keywords: `${OPERATOR_VOCABULARY.network.singular} ${OPERATOR_VOCABULARY.network.plural} ${net.mode} ${net.bridge_name ?? ''} ${net.cidr ?? ''}`,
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
}

function itemTokenMatches(item: SearchItem, normalized: string): boolean {
  const fields = [item.name, item.id, item.keywords ?? ''];
  return fields.some((field) => {
    const lower = field.trim().toLowerCase();
    if (lower === normalized) return true;
    return lower
      .split(/[^a-z0-9]+/)
      .filter(Boolean)
      .includes(normalized);
  });
}

// Search function with debounce
export function search(query: string): SearchResult[] {
  searchQuery = query;

  if (!fuse || !query.trim()) {
    return [];
  }

  const normalized = query.trim().toLowerCase();
  const merged = new Map<string, SearchResult>();
  const collect = (searchTerm: string) => {
    for (const r of fuse!.search(searchTerm)) {
      const key = `${r.item.type}:${r.item.id}`;
      const existing = merged.get(key);
      const score = r.score ?? 1;
      if (!existing || score < existing.score) {
        merged.set(key, { item: r.item, score, matches: r.matches });
      }
    }
  };

  if (normalized.length >= 3) {
    collect(query);
  } else if (normalized.length === 2) {
    // Two-character queries must match a whole token/field exactly; fuzzy
    // expansion at this length turns almost any pair of letters into noise.
    for (const item of searchIndex) {
      if (itemTokenMatches(item, normalized)) {
        merged.set(`${item.type}:${item.id}`, { item, score: 0.1 });
      }
    }
  } else {
    // One-character queries only match an exact indexed name or ID.
    for (const item of searchIndex) {
      if (item.name.trim().toLowerCase() === normalized || item.id.trim().toLowerCase() === normalized) {
        merged.set(`${item.type}:${item.id}`, { item, score: 0 });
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
    callback(search(query));
  }, DEBOUNCE_MS);
}

// Get grouped results
export function getGroupedResults(results: SearchResult[]): Map<SearchItemType, SearchResult[]> {
  const grouped = new Map<SearchItemType, SearchResult[]>();
  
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
  vm: 'Instances',
  image: 'Images',
  network: 'Networks',
  page: 'Pages'
};

// Type icons (using simple identifiers that components can map to icons)
export const typeIcons: Record<SearchItemType, string> = {
  vm: 'server',
  image: 'image',
  network: 'network',
  page: 'file'
};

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
