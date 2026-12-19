<script lang="ts">
  import { getModifierKey, isMacPlatform } from '#lib/stores/keyboard.svelte.ts';
  
  interface Props {
    keys: string[];
    size?: 'sm' | 'md' | 'lg';
    variant?: 'default' | 'muted' | 'primary';
  }
  
  let { keys, size = 'md', variant = 'default' }: Props = $props();
  
  // Format key names for display
  function formatKey(key: string): string {
    const mac = isMacPlatform();
    const keyMap: Record<string, string> = {
      'ctrl': getModifierKey(),
      'cmd': '⌘',
      'command': '⌘',
      'meta': mac ? '⌘' : 'Win',
      'alt': mac ? '⌥' : 'Alt',
      'shift': mac ? '⇧' : 'Shift',
      'enter': '↵',
      'return': '↵',
      'delete': '⌦',
      'backspace': '⌫',
      'escape': 'Esc',
      'esc': 'Esc',
      'arrowup': '↑',
      'arrowdown': '↓',
      'arrowleft': '←',
      'arrowright': '→',
      'up': '↑',
      'down': '↓',
      'left': '←',
      'right': '→',
      'pageup': 'PgUp',
      'pagedown': 'PgDn',
      'home': 'Home',
      'end': 'End',
      'tab': 'Tab',
      'space': 'Space',
      ' ': 'Space'
    };
    
    const lowerKey = key.toLowerCase();
    return keyMap[lowerKey] || key.toUpperCase();
  }
  
  const sizeClasses = {
    sm: 'text-[10px] px-1 py-0.5 gap-0.5 min-h-[18px]',
    md: 'text-xs px-1.5 py-0.5 gap-1 min-h-[22px]',
    lg: 'text-sm px-2 py-1 gap-1.5 min-h-[28px]'
  };
  
  const variantClasses = {
    default: 'bg-(--content-surface) border-(--content-border) text-(--content-text)',
    muted: 'bg-(--content-hover) border-(--content-border) text-(--content-muted)',
    primary: 'bg-(--status-degraded-bg) border-(--status-degraded-border) text-(--status-degraded-text)'
  };
  
  const keyVariantClasses = {
    default: 'bg-(--content-surface-muted)',
    muted: 'bg-(--content-surface)',
    primary: 'bg-(--content-surface)'
  };
</script>

<span class="inline-flex items-center font-mono font-medium rounded-sm border {sizeClasses[size]} {variantClasses[variant]}">
  {#each keys as key, i}
    {#if i > 0}
      <span class="text-(--content-subtle)">+</span>
    {/if}
    <kbd class="inline-flex items-center justify-center min-w-[1.2em] {keyVariantClasses[variant]}">
      {formatKey(key)}
    </kbd>
  {/each}
</span>
