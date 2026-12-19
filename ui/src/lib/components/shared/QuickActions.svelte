<script lang="ts">
  import { tick } from 'svelte';
  import { Zap, X } from 'lucide-svelte';
  import Fuse from 'fuse.js';
  import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
  import { buildQuickActions, type QuickAction } from './quick-actions-data';
  import QuickActionsResults from './QuickActionsResults.svelte';
  import QuickActionsFooter from './QuickActionsFooter.svelte';

  // Props
  interface Props {
    open?: boolean;
    onClose?: () => void;
  }

  let { open = $bindable(false), onClose }: Props = $props();

  // Local state
  let query = $state('');
  let selectedIndex = $state(0);
  let inputRef = $state<HTMLInputElement | null>(null);
  let resultsContainerRef = $state<HTMLDivElement | null>(null);
  let recentlyUsed = $state<string[]>([]);

  const RECENT_ACTIONS_KEY = 'chv-recent-actions';
  const MAX_RECENT = 5;

  // All available actions
  const allActions: QuickAction[] = buildQuickActions(() => close());

  // Fuse for fuzzy search
  const fuse = new Fuse(allActions, {
    keys: [
      { name: 'title', weight: 0.5 },
      { name: 'description', weight: 0.3 },
      { name: 'keywords', weight: 0.2 }
    ],
    threshold: 0.4
  });

  // Filtered results
  let filteredActions = $derived(getFilteredActions());

  function getFilteredActions(): QuickAction[] {
    if (!query.trim()) {
      const recent = recentlyUsed
        .map(id => allActions.find(a => a.id === id))
        .filter(Boolean) as QuickAction[];
      const others = allActions.filter(a => !recentlyUsed.includes(a.id));
      return [...recent, ...others];
    }
    const results = fuse.search(query);
    return results.map(r => r.item);
  }

  let groupedActions = $derived(getGroupedActions(filteredActions));

  function getGroupedActions(actions: QuickAction[]): Map<string, QuickAction[]> {
    const grouped = new Map<string, QuickAction[]>();
    for (const action of actions) {
      if (!grouped.has(action.section)) grouped.set(action.section, []);
      grouped.get(action.section)!.push(action);
    }
    return grouped;
  }

  let flatActions = $derived(getFlatActions(groupedActions));

  function getFlatActions(grouped: Map<string, QuickAction[]>): QuickAction[] {
    const flat: QuickAction[] = [];
    for (const actions of grouped.values()) flat.push(...actions);
    return flat;
  }

  function loadRecentActions() {
    if (typeof localStorage === 'undefined') return;
    try {
      const stored = localStorage.getItem(RECENT_ACTIONS_KEY);
      if (stored) recentlyUsed = JSON.parse(stored);
    } catch {
      recentlyUsed = [];
    }
  }

  function addToRecent(actionId: string) {
    recentlyUsed = [actionId, ...recentlyUsed.filter(id => id !== actionId)].slice(0, MAX_RECENT);
    if (typeof localStorage !== 'undefined') {
      try {
        localStorage.setItem(RECENT_ACTIONS_KEY, JSON.stringify(recentlyUsed));
      } catch {
        // Ignore storage quota/privacy failures.
      }
    }
  }

  function selectAction(action: QuickAction) {
    addToRecent(action.id);
    close();
    tick().then(() => {
      action.action();
    });
  }

  function handleInput(event: Event) {
    query = (event.target as HTMLInputElement).value;
    selectedIndex = 0;
  }

  function handleKeyDown(event: KeyboardEvent) {
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        if (flatActions.length > 0) {
          selectedIndex = Math.min(selectedIndex + 1, flatActions.length - 1);
          scrollToSelected();
        }
        break;
      case 'ArrowUp':
        event.preventDefault();
        if (flatActions.length > 0) {
          selectedIndex = Math.max(selectedIndex - 1, 0);
          scrollToSelected();
        }
        break;
      case 'Enter': {
        const target = event.target as HTMLElement | null;
        if (target?.closest('button, a')) break;
        event.preventDefault();
        const action = flatActions[selectedIndex];
        if (action) selectAction(action);
        break;
      }
    }
  }

  function scrollToSelected() {
    tick().then(() => {
      const selectedEl = resultsContainerRef?.querySelector(`[data-index="${selectedIndex}"]`);
      if (selectedEl) selectedEl.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    });
  }

  function close() {
    open = false;
    query = '';
    selectedIndex = 0;
    onClose?.();
  }

  function getGlobalIndex(sectionIndex: number, actionIndex: number): number {
    let count = 0;
    const sections = Array.from(groupedActions.entries());
    for (let i = 0; i < sectionIndex; i++) count += sections[i][1].length;
    return count + actionIndex;
  }

  $effect(() => {
    if (open) {
      loadRecentActions();
    } else {
      query = '';
      selectedIndex = 0;
    }
  });
</script>

{#if open}
  <FocusTrap active={open} onEscape={close}>
    <div class="fixed inset-0 z-50 flex items-center justify-center p-4">
      <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
      <div class="absolute inset-0 bg-black/50" aria-hidden="true" onclick={close}></div>

      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div
        role="dialog"
        aria-modal="true"
        tabindex="-1"
        aria-label="Quick actions"
        onkeydown={handleKeyDown}
        class="relative flex max-h-[calc(100dvh-2rem)] w-full max-w-xl flex-col overflow-hidden rounded-lg bg-(--content-surface) shadow-2xl"
      >
        <div class="flex shrink-0 items-center gap-3 border-b border-(--content-border) px-4 py-3">
          <Zap size={20} class="shrink-0 text-(--color-warning)" aria-hidden="true" />
          <input
            bind:this={inputRef}
            type="text"
            value={query}
            oninput={handleInput}
            data-focus-initial
            placeholder="What would you like to do?"
            class="min-w-0 flex-1 rounded-xs bg-transparent text-base outline-hidden placeholder:text-(--content-subtle) focus-visible:ring-2 focus-visible:ring-(--content-focus)"
            aria-label="Quick action search"
            aria-autocomplete="list"
            aria-controls="quick-actions-results"
            aria-activedescendant={flatActions.length > 0 ? `quick-action-${selectedIndex}` : undefined}
          />
          {#if query}
            <button
              type="button"
              onclick={() => { query = ''; inputRef?.focus(); }}
              class="grid h-10 w-10 shrink-0 place-items-center rounded-sm text-(--content-subtle) hover:bg-(--content-hover) hover:text-(--content-muted)"
              aria-label="Clear search"
            >
              <X size={16} aria-hidden="true" />
            </button>
          {/if}
          <kbd class="hidden sm:inline-flex items-center gap-1 px-2 py-1 text-xs font-mono bg-(--content-hover) text-(--content-muted) rounded-sm border border-(--content-border)">
            ESC
          </kbd>
        </div>

        <div
          bind:this={resultsContainerRef}
          id="quick-actions-results"
          class="min-h-0 max-h-[50vh] overflow-y-auto"
          role="listbox"
          aria-label="Quick actions"
        >
          <QuickActionsResults
            {flatActions}
            {groupedActions}
            {selectedIndex}
            {query}
            {selectAction}
            {getGlobalIndex}
          />
        </div>

        <QuickActionsFooter />
      </div>
    </div>
  </FocusTrap>
{/if}
