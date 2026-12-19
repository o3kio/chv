<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { fly } from 'svelte/transition';
  import { User, Settings, LogOut, Sun, Moon } from 'lucide-svelte';
  import { theme } from '#lib/stores/theme.svelte.ts';
  import { goto } from '$app/navigation';
  import { createAPIClient, clearToken } from '#lib/api/client.ts';
  import { clearSessionScopedState } from '#lib/shell/session-scope.ts';
  import { toast } from '#lib/stores/toast.svelte.ts';
  import { menuItemClasses } from './user-menu.ts';
  
  interface Props {
    userName?: string;
    userEmail?: string;
  }
  
  let { userName = 'Administrator', userEmail = 'admin@chv.local' }: Props = $props();
  
  let isOpen = $state(false);
  let menuElement = $state<HTMLDivElement | null>(null);
  let triggerElement = $state<HTMLButtonElement | null>(null);
  let focusIndex = $state(-1);
  
  const menuItems = [
    { id: 'profile', label: 'Profile', icon: User, href: '/profile' },
    { id: 'settings', label: 'Settings', icon: Settings, href: '/settings' },
  ];
  
  function handleThemeToggle() {
    theme.toggle();
  }
  
  function focusMenuItem(index: number) {
    const items = menuElement?.querySelectorAll<HTMLElement>('[role="menuitem"]');
    items?.[index]?.focus({ preventScroll: true });
  }

  function syncMenuFocus(index: number) {
    focusIndex = index;
    tick().then(() => focusMenuItem(index));
  }

  function toggleMenu() {
    isOpen = !isOpen;
    if (isOpen) {
      syncMenuFocus(0);
    }
  }
  
  function closeMenu(restoreFocus = false) {
    isOpen = false;
    focusIndex = -1;
    if (restoreFocus) {
      triggerElement?.focus({ preventScroll: true });
    }
  }
  
  function handleItemClick(event: Event, href: string) {
    event.preventDefault();
    closeMenu();
    goto(href);
  }

  async function handleLogout() {
    closeMenu();
    
    try {
      const client = createAPIClient();
      await client.logout();
    } catch (err) {
      // Ignore logout errors - we'll clear the token anyway
    } finally {
      clearToken();
      await clearSessionScopedState();
      toast.success('Logged out successfully');
      goto('/login');
    }
  }
  
  function handleFocusIn(event: FocusEvent) {
    const target = event.target as HTMLElement | null;
    if (!target || target === triggerElement) return;
    const items = Array.from(menuElement?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? []);
    const index = items.indexOf(target);
    if (index >= 0) focusIndex = index;
  }

  function handleKeyDown(event: KeyboardEvent) {
    if (!isOpen) {
      return;
    }
    if (
      event.target === triggerElement &&
      (event.key === 'Enter' || event.key === ' ')
    ) {
      return;
    }
    
    switch (event.key) {
      case 'Escape':
        event.preventDefault();
        event.stopPropagation();
        closeMenu(true);
        break;
      
      case 'ArrowDown':
        event.preventDefault();
        syncMenuFocus((focusIndex + 1) % (menuItems.length + 2)); // +2 for theme toggle and logout
        break;
      
      case 'ArrowUp':
        event.preventDefault();
        syncMenuFocus((focusIndex - 1 + menuItems.length + 2) % (menuItems.length + 2));
        break;
      
      case 'Home':
        event.preventDefault();
        syncMenuFocus(0);
        break;
      
      case 'End':
        event.preventDefault();
        syncMenuFocus(menuItems.length + 1);
        break;
      
      case 'Enter':
      case ' ':
        event.preventDefault();
        if (focusIndex < menuItems.length) {
          handleItemClick(event, menuItems[focusIndex].href);
        } else if (focusIndex === menuItems.length) {
          handleThemeToggle();
        } else {
          handleLogout();
        }
        break;
    }
  }
  
  function handleClickOutside(event: MouseEvent) {
    if (
      menuElement && 
      !menuElement.contains(event.target as Node) && 
      !triggerElement?.contains(event.target as Node)
    ) {
      closeMenu();
    }
  }
  
  onMount(() => {
    document.addEventListener('click', handleClickOutside);
    return () => document.removeEventListener('click', handleClickOutside);
  });
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="relative" onkeydown={handleKeyDown} onfocusin={handleFocusIn}>
  <!-- Trigger Button -->
  <button
    bind:this={triggerElement}
    id="user-menu-trigger"
    type="button"
    class="w-full min-h-11 flex items-center gap-3 px-2 py-2 rounded-sm hover:bg-(--sidebar-hover) cursor-pointer transition-colors duration-150 focus-visible:outline-solid focus-visible:outline-2 focus-visible:outline-primary focus-visible:outline-offset-2"
    onclick={toggleMenu}
    aria-haspopup="true"
    aria-expanded={isOpen}
    aria-controls="user-menu"
  >
    <div class="w-8 h-8 rounded-full bg-(--action-primary-bg) flex items-center justify-center text-(--action-primary-text) text-xs font-semibold shrink-0" aria-hidden="true">
      {userName.charAt(0).toUpperCase()}
    </div>
    <div class="flex-1 min-w-0 text-left">
      <div class="text-sm font-medium text-(--sidebar-text-strong) truncate">{userName}</div>
      <div class="text-[10px] text-(--sidebar-text-muted) truncate">{userEmail}</div>
    </div>
  </button>
  
  <!-- Dropdown Menu -->
  {#if isOpen}
    <div
      bind:this={menuElement}
      id="user-menu"
      class="absolute left-0 right-0 bottom-full mb-2 bg-(--sidebar-surface) border border-(--sidebar-border) rounded-lg shadow-xl overflow-hidden z-50"
      role="menu"
      aria-orientation="vertical"
      aria-labelledby="user-menu-trigger"
      tabindex="-1"
      transition:fly={{ y: 8, duration: 200 }}
    >
      <!-- Menu Items -->
      {#each menuItems as item, index}
        {@const Icon = item.icon}
        <button
          type="button"
          class={menuItemClasses(focusIndex === index)}
          role="menuitem"
          onclick={(event) => handleItemClick(event, item.href)}
          tabindex="-1"
        >
          <Icon size={16} aria-hidden="true" />
          <span>{item.label}</span>
        </button>
      {/each}
      
      <!-- Theme Toggle -->
      <button
        type="button"
        class={menuItemClasses(focusIndex === menuItems.length)}
        role="menuitem"
        onclick={handleThemeToggle}
        tabindex="-1"
      >
        {#if theme.value === 'dark'}<Sun size={16} aria-hidden="true" />{:else}<Moon size={16} aria-hidden="true" />{/if}
        <span>{theme.value === 'dark' ? 'Light Mode' : 'Dark Mode'}</span>
      </button>
      
      <!-- Divider -->
      <div class="h-px bg-(--sidebar-border) my-1"></div>
      
      <!-- Logout -->
      <button
        type="button"
        class={menuItemClasses(focusIndex === menuItems.length + 1, true)}
        role="menuitem"
        onclick={handleLogout}
        tabindex="-1"
      >
        <LogOut size={16} aria-hidden="true" />
        <span>Logout</span>
      </button>
    </div>
  {/if}
</div>
