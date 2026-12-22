<script lang="ts">
	import { tick } from 'svelte';
	import { isInteractiveEventTarget, restoreFocusIfConnected } from '#lib/components/shared/context-menu-focus.ts';
	import { focusFirstMenuItem, handleMenuNavigation } from '#lib/components/shared/menu-keyboard.ts';
	import type { InstanceActionDefinition } from '#lib/api/types.ts';
	import {
		ExternalLink,
		Terminal,
		Play,
		Pause,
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
		onClose?: () => void;
	}

	let { actions, onAction, onOpenChange, instanceName, onClose }: Props = $props();

	let menuOpen = $state(false);
	let menuPos = $state({ x: 0, y: 0 });
	let menuElement = $state<HTMLDivElement | null>(null);
	let triggerElement: HTMLElement | null = null;

	const iconMap: Record<string, typeof ExternalLink> = {
		open: ExternalLink,
		console: Terminal,
		start: Play,
		pause: Pause,
		resume: Play,
		shutdown: Power,
		poweroff: Zap,
		restart: RotateCcw,
		migrate: ArrowRightLeft,
		rename: Pencil,
		delete: Trash2
	};

	const commonActions = $derived(actions.filter((action) => action.placement === 'toolbar'));
	const menuActions = $derived(actions.filter((action) => action.placement === 'menu'));

	export function openAt(x: number, y: number, trigger?: HTMLElement | null) {
		triggerElement =
			trigger ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
		menuPos = { x, y };
		menuOpen = true;
		onOpenChange?.(true);
		void tick().then(() => {
			if (menuOpen) focusFirstMenuItem(menuElement);
		});
	}

	export function close(options: { restoreFocus?: boolean } | boolean = {}) {
		if (!menuOpen) return;
		const restoreFocus = typeof options === 'boolean' ? options : Boolean(options.restoreFocus);
		menuOpen = false;
		const target = triggerElement;
		triggerElement = null;
		onOpenChange?.(false);
		if (restoreFocus) restoreFocusIfConnected(target);
		onClose?.();
	}

	export function toggleAt(x: number, y: number, trigger?: HTMLElement | null) {
		if (menuOpen) close(true);
		else openAt(x, y, trigger);
	}

	function handleActionClick(action: InstanceActionDefinition) {
		if (!action.enabled) return;
		menuOpen = false;
		const target = triggerElement;
		triggerElement = null;
		restoreFocusIfConnected(target);
		onAction(action.id);
		onOpenChange?.(false);
		onClose?.();
	}

	function handleClickOutside(event: MouseEvent) {
		if (menuElement && !menuElement.contains(event.target as Node)) {
			close({ restoreFocus: !isInteractiveEventTarget(event.target) });
		}
	}

	$effect(() => {
		if (!menuOpen) return;
		document.addEventListener('click', handleClickOutside, { capture: true });
		const frame = requestAnimationFrame(() => {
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
			if (nx !== menuPos.x || ny !== menuPos.y) menuPos = { x: nx, y: ny };
		});
		return () => {
			cancelAnimationFrame(frame);
			document.removeEventListener('click', handleClickOutside, { capture: true });
		};
	});
</script>

{#snippet actionButton(action: InstanceActionDefinition)}
	{@const Icon = iconMap[action.id] ?? ExternalLink}
	<button
		type="button"
		role="menuitem"
		tabindex="-1"
		data-action-id={action.id}
		class="menu-item w-full min-h-8 flex items-start gap-2.5 px-3 py-1.5 text-left text-(length:--chv-text-sm) transition-colors
			{action.enabled
				? action.dangerous
					? 'text-(--sidebar-danger-text) hover:bg-(--sidebar-hover)'
					: 'text-(--sidebar-text) hover:bg-(--sidebar-hover) hover:text-(--sidebar-text-strong)'
				: 'text-(--sidebar-text-muted) opacity-70 cursor-not-allowed'}"
		onclick={() => handleActionClick(action)}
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
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<div
		bind:this={menuElement}
		id="instance-context-menu"
		class="fixed z-50 w-64 rounded-md border border-(--sidebar-border) bg-(--sidebar-bg) text-(--sidebar-text) shadow-lg py-1"
		style="left: {menuPos.x}px; top: {menuPos.y}px;"
		role="menu"
		tabindex="-1"
		aria-label="Actions for instance {instanceName}"
		onkeydown={(event) => handleMenuNavigation(event, menuElement, () => close(true))}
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

<style>
	.menu-item:focus-visible {
		outline: 2px solid var(--sidebar-focus);
		outline-offset: -2px;
	}
</style>
