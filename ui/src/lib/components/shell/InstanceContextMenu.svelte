<script lang="ts">
	import { tick } from 'svelte';
	import { isInteractiveEventTarget, restoreFocusIfConnected } from '#lib/components/shared/context-menu-focus.ts';
	import type { InstanceActionDefinition } from '#lib/api/types.ts';
	import {
		ExternalLink,
		Terminal,
		Play,
		Power,
		Zap,
		RotateCcw,
		ArrowRightLeft,
		Pencil,
		Trash2
	} from 'lucide-svelte';

	interface Props {
		actions: InstanceActionDefinition[];
		onAction: (actionId: string) => void;
		onOpenChange?: (open: boolean) => void;
		instanceName: string;
	}

	let { actions, onAction, onOpenChange, instanceName }: Props = $props();

	let menuOpen = $state(false);
	let menuPos = $state({ x: 0, y: 0 });
	let menuElement = $state<HTMLDivElement | null>(null);
	let previouslyFocused: HTMLElement | null = null;

	function focusableItems(): HTMLButtonElement[] {
		if (!menuElement) return [];
		return Array.from(
			menuElement.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not([disabled])')
		);
	}

	function focusItem(index: number) {
		const items = focusableItems();
		if (items.length === 0) return;
		const clamped = ((index % items.length) + items.length) % items.length;
		items[clamped]?.focus({ preventScroll: true });
	}

	const iconMap: Record<string, typeof ExternalLink> = {
		open: ExternalLink,
		console: Terminal,
		start: Play,
		shutdown: Power,
		poweroff: Zap,
		restart: RotateCcw,
		migrate: ArrowRightLeft,
		rename: Pencil,
		delete: Trash2
	};

	const commonActions = $derived(actions.filter((action) => action.placement === 'toolbar'));
	const menuActions = $derived(actions.filter((action) => action.placement === 'menu'));

	export function openAt(x: number, y: number) {
		previouslyFocused =
			document.activeElement instanceof HTMLElement ? document.activeElement : null;
		menuPos = { x, y };
		menuOpen = true;
		onOpenChange?.(true);
	}

	export function close(options: { restoreFocus?: boolean } = {}) {
		if (!menuOpen) return;
		menuOpen = false;
		const target = previouslyFocused;
		previouslyFocused = null;
		onOpenChange?.(false);
		if (options.restoreFocus) restoreFocusIfConnected(target);
	}

	export function toggleAt(x: number, y: number) {
		if (menuOpen) close();
		else openAt(x, y);
	}

	function handleActionClick(actionId: string) {
		close({ restoreFocus: true });
		onAction(actionId);
	}

	function handleKeyDown(event: KeyboardEvent) {
		if (!menuOpen) return;
		switch (event.key) {
			case 'Escape':
				event.preventDefault();
				event.stopPropagation();
				close({ restoreFocus: true });
				break;
			case 'ArrowDown': {
				event.preventDefault();
				const items = focusableItems();
				const current = items.indexOf(document.activeElement as HTMLButtonElement);
				focusItem(current + 1);
				break;
			}
			case 'ArrowUp': {
				event.preventDefault();
				const items = focusableItems();
				const current = items.indexOf(document.activeElement as HTMLButtonElement);
				focusItem(current <= 0 ? items.length - 1 : current - 1);
				break;
			}
			case 'Home':
				event.preventDefault();
				focusItem(0);
				break;
			case 'End':
				event.preventDefault();
				focusItem(focusableItems().length - 1);
				break;
			case 'Tab':
				close({ restoreFocus: true });
				break;
		}
	}

	function handleClickOutside(event: MouseEvent) {
		if (menuElement && !menuElement.contains(event.target as Node)) {
			close({ restoreFocus: !isInteractiveEventTarget(event.target) });
		}
	}

	$effect(() => {
		if (menuOpen) {
			document.addEventListener('click', handleClickOutside, { capture: true });
			document.addEventListener('keydown', handleKeyDown, { capture: true });
			tick().then(() => focusItem(0));
			// Adjust position if menu would overflow viewport
			requestAnimationFrame(() => {
				if (!menuElement) return;
				const rect = menuElement.getBoundingClientRect();
				const vw = window.innerWidth;
				const vh = window.innerHeight;
				let nx = menuPos.x;
				let ny = menuPos.y;
				if (nx + rect.width > vw) nx = vw - rect.width - 8;
				if (ny + rect.height > vh) ny = vh - rect.height - 8;
				if (nx < 8) nx = 8;
				if (ny < 8) ny = 8;
				if (nx !== menuPos.x || ny !== menuPos.y) {
					menuPos = { x: nx, y: ny };
				}
			});
		} else {
			document.removeEventListener('click', handleClickOutside, { capture: true });
			document.removeEventListener('keydown', handleKeyDown, { capture: true });
		}
		return () => {
			document.removeEventListener('click', handleClickOutside, { capture: true });
			document.removeEventListener('keydown', handleKeyDown, { capture: true });
		};
	});
</script>

{#snippet actionButton(action: InstanceActionDefinition)}
	{@const Icon = iconMap[action.id] ?? ExternalLink}
	<button
		type="button"
		role="menuitem"
		disabled={!action.enabled}
		class="w-full min-h-8 flex items-start gap-2.5 px-3 py-1.5 text-left text-(length:--chv-text-sm) transition-colors
			{action.enabled
				? action.dangerous
					? 'text-(--sidebar-danger-text) hover:bg-(--sidebar-hover)'
					: 'text-(--sidebar-text) hover:bg-(--sidebar-hover) hover:text-(--sidebar-text-strong)'
				: 'text-(--sidebar-text-muted) opacity-70 cursor-not-allowed'}"
		onclick={() => handleActionClick(action.id)}
		title={action.disabledReason ?? action.label}
		aria-disabled={!action.enabled}
	>
		<Icon size={14} aria-hidden="true" />
		<span class="flex flex-col gap-0.5 flex-1 min-w-0">
			<span>{action.label}</span>
			{#if !action.enabled && action.disabledReason}
				<span class="text-(length:--chv-text-xs) text-(--sidebar-text-muted) whitespace-normal">
					{action.disabledReason}
				</span>
			{/if}
		</span>
	</button>
{/snippet}

{#if menuOpen}
	<div
		bind:this={menuElement}
		class="fixed z-50 w-64 rounded-md border border-(--sidebar-border) bg-(--sidebar-bg) text-(--sidebar-text) shadow-lg py-1"
		style="left: {menuPos.x}px; top: {menuPos.y}px;"
		role="menu"
		aria-label="Actions for instance {instanceName}"
	>
		{#each commonActions as action (action.id)}
			{@render actionButton(action)}
		{/each}
		{#if menuActions.length > 0}
			<div class="my-1 border-t border-(--sidebar-border)" role="separator"></div>
			<div class="px-3 py-1 text-[10px] font-bold uppercase tracking-wider text-(--sidebar-text-muted)">
				More actions
			</div>
			{#each menuActions as action (action.id)}
				{@render actionButton(action)}
			{/each}
		{/if}
	</div>
{/if}
