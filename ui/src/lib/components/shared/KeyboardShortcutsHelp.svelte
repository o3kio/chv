<script lang="ts">
  import { X, Search, Command } from 'lucide-svelte';
  import FocusTrap from '#lib/components/shared/FocusTrap.svelte';
  import {
    toggleHelp,
    isHelpOpen,
    getShortcutsByContext,
    getModifierKey,
    type ShortcutGroup
  } from '#lib/stores/keyboard.svelte.ts';
  import KeyboardShortcut from './KeyboardShortcut.svelte';

  let searchQuery = $state('');
  let groups = $state<ShortcutGroup[]>([]);
  const storeOpen = $derived(isHelpOpen());

  $effect(() => {
    if (storeOpen) {
      groups = getShortcutsByContext();
      searchQuery = '';
    }
  });

  let filteredGroups = $derived(filterGroups(groups, searchQuery));

  function filterGroups(groups: ShortcutGroup[], query: string): ShortcutGroup[] {
    if (!query.trim()) return groups;
    const lowerQuery = query.toLowerCase();
    return groups
      .map(group => ({
        ...group,
        shortcuts: group.shortcuts.filter(s =>
          s.description.toLowerCase().includes(lowerQuery) ||
          s.key.toLowerCase().includes(lowerQuery) ||
          s.id.toLowerCase().includes(lowerQuery)
        )
      }))
      .filter(group => group.shortcuts.length > 0);
  }

  const contextNames: Record<string, string> = {
    'global': 'Global Shortcuts',
    'navigation': 'Navigation',
    'vms': 'Instance list',
    'vm-detail': 'Instance detail'
  };

  const contextDescriptions: Record<string, string> = {
    'global': 'Available everywhere',
    'navigation': 'Quick navigation between pages',
    'vms': 'When viewing the instance list',
    'vm-detail': 'When viewing a specific instance'
  };

  function handleClose() {
    toggleHelp(false);
    searchQuery = '';
  }

  function parseKeys(shortcut: { key: string; modifiers?: string[] }): string[] {
    const keys: string[] = [];
    if (shortcut.modifiers) keys.push(...shortcut.modifiers);
    if (shortcut.key.length > 1 && !shortcut.modifiers?.length) {
      keys.push(...shortcut.key.split(''));
    } else {
      keys.push(shortcut.key);
    }
    return keys;
  }
</script>

{#if storeOpen}
  <FocusTrap active={storeOpen} onEscape={handleClose}>
    <div class="fixed inset-0 z-50 flex items-center justify-center p-4">
      <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
      <div class="absolute inset-0 bg-black/50" aria-hidden="true" onclick={handleClose}></div>

      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div
        role="dialog"
        aria-modal="true"
        tabindex="-1"
        aria-label="Keyboard shortcuts help"
        class="relative flex max-h-[calc(100dvh-2rem)] w-full max-w-3xl flex-col overflow-hidden rounded-lg bg-(--content-surface) shadow-2xl"
      >
        <!-- Header -->
        <div class="flex shrink-0 items-center justify-between gap-3 border-b border-(--content-border) px-6 py-4 max-[480px]:px-4">
          <div class="flex min-w-0 items-center gap-3">
            <Command size={20} class="shrink-0 text-(--content-muted)" aria-hidden="true" />
            <h2 class="text-lg font-semibold text-(--content-text)">Keyboard Shortcuts</h2>
          </div>
          <button
            type="button"
            onclick={handleClose}
            class="grid h-11 w-11 shrink-0 place-items-center rounded-sm text-(--content-muted) transition-colors hover:bg-(--content-hover) hover:text-(--content-text) focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-(--content-focus)"
            aria-label="Close"
          >
            <X size={18} aria-hidden="true" />
          </button>
        </div>

        <!-- Search -->
        <div class="shrink-0 border-b border-(--content-border) bg-(--content-surface-muted) px-6 py-3 max-[480px]:px-4">
          <div class="relative">
            <Search size={16} class="absolute left-3 top-1/2 -translate-y-1/2 text-(--content-subtle)" aria-hidden="true" />
            <input
              type="text"
              bind:value={searchQuery}
              data-focus-initial
              placeholder="Search shortcuts..."
              aria-label="Search shortcuts"
              class="w-full rounded-lg border border-(--content-control-border) py-2 pl-9 pr-4 text-sm focus:outline-hidden focus:ring-2 focus:ring-(--content-focus) focus:border-(--content-focus)"
            />
          </div>
        </div>

        <!-- Content -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div
          class="min-h-0 flex-1 overflow-y-auto p-6 max-[480px]:p-4 focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-(--content-focus)"
          role="region"
          aria-label="Shortcuts list"
          tabindex="0"
        >
          {#if filteredGroups.length === 0}
            <div class="text-center py-8 text-(--content-muted)">
              <Command size={48} class="mx-auto mb-3 opacity-30" aria-hidden="true" />
              <p>No shortcuts found for "{searchQuery}"</p>
              <p class="text-sm mt-1 text-(--content-subtle)">Try a different search term</p>
            </div>
          {:else}
            <div class="space-y-6">
              {#each filteredGroups as group}
                <section>
                  <div class="mb-3">
                    <h3 class="text-sm font-semibold text-(--content-text) uppercase tracking-wider">
                      {contextNames[group.name] || group.name}
                    </h3>
                    {#if contextDescriptions[group.name]}
                      <p class="text-xs text-(--content-muted) mt-0.5">{contextDescriptions[group.name]}</p>
                    {/if}
                  </div>

                  <div class="overflow-hidden rounded-lg border border-(--content-border) bg-(--content-surface-muted)">
                    <table class="w-full text-sm">
                      <tbody class="divide-y divide-(--content-border)">
                        {#each group.shortcuts as shortcut}
                          <tr class="transition-colors hover:bg-(--content-hover)">
                            <td class="w-1/3 px-4 py-2.5 align-top max-[480px]:px-2">
                              <KeyboardShortcut keys={parseKeys(shortcut)} size="sm" />
                            </td>
                            <td class="break-words px-4 py-2.5 text-(--content-text) max-[480px]:px-2">
                              {shortcut.description}
                            </td>
                          </tr>
                        {/each}
                      </tbody>
                    </table>
                  </div>
                </section>
              {/each}
            </div>
          {/if}

          <!-- Tips -->
          <div class="mt-8 rounded-lg border border-(--status-degraded-border) bg-(--status-degraded-bg) p-4">
            <h4 class="mb-2 text-sm font-semibold text-(--status-degraded-text)">Pro Tips</h4>
            <ul class="list-inside list-disc space-y-1 text-sm text-(--status-degraded-text)">
              <li>Press <kbd class="px-1.5 py-0.5 bg-(--content-surface) rounded-sm border border-(--status-degraded-border) font-mono text-xs">?</kbd> from anywhere to open this help</li>
              <li>Use <kbd class="px-1.5 py-0.5 bg-(--content-surface) rounded-sm border border-(--status-degraded-border) font-mono text-xs">{getModifierKey()}</kbd> + <kbd class="px-1.5 py-0.5 bg-(--content-surface) rounded-sm border border-(--status-degraded-border) font-mono text-xs">K</kbd> for quick search</li>
              <li>Navigation shortcuts like <kbd class="px-1.5 py-0.5 bg-(--content-surface) rounded-sm border border-(--status-degraded-border) font-mono text-xs">G</kbd> then <kbd class="px-1.5 py-0.5 bg-(--content-surface) rounded-sm border border-(--status-degraded-border) font-mono text-xs">V</kbd> work anywhere</li>
            </ul>
          </div>
        </div>

        <!-- Footer -->
        <div class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-t border-(--content-border) bg-(--content-surface-muted) px-6 py-3 text-xs text-(--content-muted) max-[480px]:px-4">
          <span>Press <kbd class="px-1.5 py-0.5 bg-(--content-surface) rounded-sm border border-(--content-border) font-mono">?</kbd> anytime to show this dialog</span>
          <span>{filteredGroups.reduce((acc, g) => acc + g.shortcuts.length, 0)} shortcuts</span>
        </div>
      </div>
    </div>
  </FocusTrap>
{/if}
