<script lang="ts">
	import { fade } from 'svelte/transition';
	import { isInteractiveEventTarget, restoreFocusIfConnected } from './context-menu-focus.ts';

	interface MenuAction {
		label: string;
		hint?: string;
		dangerous?: boolean;
		disabled?: boolean;
		run: () => void | Promise<void>;
	}

	interface Props {
		contextMenu: {
			x: number;
			y: number;
			title: string;
			subtitle: string;
			type: string;
			actions: MenuAction[];
		} | null;
		onClose: () => void;
	}

	let { contextMenu, onClose }: Props = $props();
	let menuElement = $state<HTMLDivElement | null>(null);
	let clampedX = $state(0);
	let clampedY = $state(0);
	let previouslyFocused: HTMLElement | null = null;
	let menuWasOpen = false;
	let closeHandledForOpen = false;

	function menuItems(): HTMLButtonElement[] {
		if (!menuElement) return [];
		return Array.from(
			menuElement.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not([disabled])')
		);
	}

	function focusMenuItem(index: number) {
		const items = menuItems();
		if (items.length === 0) {
			menuElement?.focus({ preventScroll: true });
			return;
		}
		const clamped = ((index % items.length) + items.length) % items.length;
		items[clamped]?.focus({ preventScroll: true });
	}

	function closeMenu(options: { restoreFocus?: boolean } = {}) {
		if (closeHandledForOpen) return;
		closeHandledForOpen = true;
		menuWasOpen = false;
		const target = previouslyFocused;
		if (options.restoreFocus !== false) restoreFocusIfConnected(target);
		onClose();
	}

	function closeWithRestore() {
		closeMenu({ restoreFocus: true });
	}

	function handleMenuKeydown(event: KeyboardEvent) {
		switch (event.key) {
			case 'Escape':
				event.preventDefault();
				event.stopPropagation();
				closeWithRestore();
				break;
			case 'ArrowDown': {
				event.preventDefault();
				const items = menuItems();
				const current = items.indexOf(document.activeElement as HTMLButtonElement);
				focusMenuItem(current + 1);
				break;
			}
			case 'ArrowUp': {
				event.preventDefault();
				const items = menuItems();
				const current = items.indexOf(document.activeElement as HTMLButtonElement);
				focusMenuItem(current <= 0 ? items.length - 1 : current - 1);
				break;
			}
			case 'Home':
				event.preventDefault();
				focusMenuItem(0);
				break;
			case 'End':
				event.preventDefault();
				focusMenuItem(menuItems().length - 1);
				break;
			case 'Tab':
				closeWithRestore();
				break;
		}
	}

	$effect(() => {
		if (!contextMenu) {
			menuWasOpen = false;
			closeHandledForOpen = false;
			return;
		}
		if (!menuWasOpen) {
			menuWasOpen = true;
			closeHandledForOpen = false;
			previouslyFocused =
				document.activeElement instanceof HTMLElement ? document.activeElement : null;
		}
		clampedX = contextMenu.x;
		clampedY = contextMenu.y;
		requestAnimationFrame(() => {
			if (!menuElement) return;
			const rect = menuElement.getBoundingClientRect();
			clampedX = Math.min(Math.max(contextMenu.x, 8), window.innerWidth - rect.width - 8);
			clampedY = Math.min(Math.max(contextMenu.y, 8), window.innerHeight - rect.height - 8);
			focusMenuItem(0);
		});
	});

	$effect(() => {
		if (!contextMenu) return;

		function handleDocumentClick(event: MouseEvent) {
			if (menuElement?.contains(event.target as Node)) return;
			closeMenu({ restoreFocus: !isInteractiveEventTarget(event.target) });
		}

		function handleDocumentKeydown(event: KeyboardEvent) {
			if (event.key === 'Escape') {
				event.preventDefault();
				event.stopPropagation();
				closeWithRestore();
			}
		}

		document.addEventListener('click', handleDocumentClick, { capture: true });
		document.addEventListener('keydown', handleDocumentKeydown, { capture: true });
		return () => {
			document.removeEventListener('click', handleDocumentClick, { capture: true });
			document.removeEventListener('keydown', handleDocumentKeydown, { capture: true });
		};
	});

	function runAction(action: MenuAction) {
		if (action.disabled) return;
		closeWithRestore();
		try {
			const result = action.run();
			if (result && typeof (result as Promise<void>).then === 'function') {
				void Promise.resolve(result).catch((err) => {
					console.error('Topology menu action failed:', err);
				});
			}
		} catch (err) {
			console.error('Topology menu action failed:', err);
		}
	}
</script>

{#if contextMenu}
	<div
		bind:this={menuElement}
		class="topology-menu"
		class:topology-menu--danger={contextMenu.type === 'vm'}
		style:left={`${clampedX}px`}
		style:top={`${clampedY}px`}
		role="menu"
		tabindex="-1"
		aria-label="Topology actions for {contextMenu.title}"
		onkeydown={handleMenuKeydown}
		transition:fade={{ duration: 80 }}
	>
		<div class="topology-menu__header">
			<strong>{contextMenu.title}</strong>
			<span>{contextMenu.subtitle}</span>
		</div>
		<div class="topology-menu__items">
			{#each contextMenu.actions as action}
				<button
					type="button"
					role="menuitem"
					tabindex="-1"
					disabled={action.disabled}
					class:topology-menu__item--danger={action.dangerous}
					onclick={() => runAction(action)}
				>
					<span>{action.label}</span>
					{#if action.hint}<small>{action.hint}</small>{/if}
				</button>
			{/each}
		</div>
	</div>
{/if}

<style>
	.topology-menu {
		position: fixed;
		z-index: 60;
		width: 14rem;
		border: 1px solid var(--shell-line-strong);
		border-radius: var(--radius-sm);
		background: var(--shell-surface);
		box-shadow: var(--chv-shadow-lg);
		overflow: hidden;
	}

	.topology-menu__header {
		display: flex;
		flex-direction: column;
		gap: 0.1rem;
		padding: 0.65rem 0.75rem;
		border-bottom: 1px solid var(--shell-line);
		background: var(--shell-surface-muted);
	}

	.topology-menu__header strong {
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
	}

	.topology-menu__header span {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}

	.topology-menu__items {
		padding: 0.25rem;
	}

	.topology-menu__items button {
		display: grid;
		min-height: 2rem;
		grid-template-columns: minmax(0, 1fr) auto;
		align-items: center;
		width: 100%;
		gap: 0.5rem;
		padding: 0.5rem;
		border: 0;
		border-radius: var(--radius-xs);
		background: transparent;
		color: var(--shell-text);
		cursor: pointer;
		text-align: left;
	}

	.topology-menu__items button:hover:not(:disabled) {
		background: var(--shell-surface-muted);
	}

	.topology-menu__items button:focus-visible {
		background: var(--shell-surface-muted);
		outline: 2px solid var(--color-primary);
		outline-offset: -2px;
	}

	.topology-menu__items button:disabled {
		cursor: not-allowed;
		color: var(--chv-color-neutral-400);
	}

	.topology-menu__items small {
		font-size: 9px;
		color: var(--shell-text-muted);
		text-transform: uppercase;
		letter-spacing: 0.05em;
	}
</style>
