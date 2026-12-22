<script lang="ts">
	import { tick } from 'svelte';
	import type { InstanceActionDefinition, InstanceActionId } from '#lib/api/types.ts';
	import { focusFirstMenuItem, handleMenuNavigation } from '#lib/components/shared/menu-keyboard.ts';
	import {
		ArrowRightLeft,
		MoreHorizontal,
		Pencil,
		Trash2
	} from 'lucide-svelte';
	import VmDetailPowerButton from './VmDetailPowerButton.svelte';

	interface Props {
		actions: InstanceActionDefinition[];
		onAction: (actionId: string) => void;
		instanceName?: string;
	}

	let { actions, onAction, instanceName = 'instance' }: Props = $props();

	let moreOpen = $state(false);
	let menuRef = $state<HTMLDivElement | null>(null);
	let menuElement = $state<HTMLDivElement | null>(null);
	let triggerElement = $state<HTMLButtonElement | null>(null);

	const iconMap: Record<string, typeof MoreHorizontal> = {
		migrate: ArrowRightLeft,
		rename: Pencil,
		delete: Trash2
	};
	const POWER_ACTION_ORDER: readonly InstanceActionId[] = [
		'start',
		'pause',
		'resume',
		'restart',
		'shutdown'
	];
	const MORE_ACTION_ORDER: readonly InstanceActionId[] = ['migrate', 'rename', 'delete'];

	const powerActions = $derived(
		POWER_ACTION_ORDER.map((id) => actions.find((action) => action.id === id)).filter(
			(action): action is InstanceActionDefinition => Boolean(action)
		)
	);
	const consoleAction = $derived(actions.find((action) => action.id === 'console'));
	const powerOffAction = $derived(actions.find((action) => action.id === 'poweroff'));
	const rareActions = $derived(
		MORE_ACTION_ORDER.map((id) => actions.find((action) => action.id === id)).filter(
			(action): action is InstanceActionDefinition => Boolean(action)
		)
	);

	function closeMore(restoreFocus = false) {
		if (!moreOpen) return;
		moreOpen = false;
		if (restoreFocus && triggerElement?.isConnected) triggerElement.focus();
	}

	function handleAction(action: InstanceActionDefinition) {
		if (!action.enabled) return;
		if (moreOpen) closeMore(true);
		onAction(action.id);
	}

	function toggleMore() {
		if (moreOpen) closeMore(false);
		else moreOpen = true;
	}

	function handleWindowClick(event: MouseEvent) {
		if (!moreOpen) return;
		if (menuRef && !menuRef.contains(event.target as Node)) closeMore(false);
	}

	function handleKeydown(event: KeyboardEvent) {
		if (moreOpen && event.key === 'Escape') {
			event.preventDefault();
			closeMore(true);
		}
	}

	$effect(() => {
		if (!moreOpen) return;
		void tick().then(() => {
			if (moreOpen) focusFirstMenuItem(menuElement);
		});
	});
</script>

<svelte:window onclick={handleWindowClick} onkeydown={handleKeydown} />

<div class="header-actions">
	<div class="power-controls" role="group" aria-label="Power controls">
		{#each powerActions as action (action.id)}
			<VmDetailPowerButton {action} {onAction} />
		{/each}
	</div>

	{#if consoleAction}
		<VmDetailPowerButton action={consoleAction} {onAction} />
	{/if}

	{#if powerOffAction}
		<span class="action-separator" aria-hidden="true"></span>
		<VmDetailPowerButton action={powerOffAction} {onAction} danger />
	{/if}

	{#if rareActions.length > 0}
		<span class="action-separator" aria-hidden="true"></span>
		<div class="more-wrap" bind:this={menuRef}>
			<button
				bind:this={triggerElement}
				type="button"
				class="action-button more-button"
				aria-label="More actions"
				title="More actions"
				aria-haspopup="menu"
				aria-expanded={moreOpen}
				aria-controls={moreOpen ? 'vm-detail-actions-menu' : undefined}
				onclick={toggleMore}
				onkeydown={(event) => {
					if (event.key === 'ArrowDown') {
						event.preventDefault();
						moreOpen = true;
					}
				}}
			>
				<MoreHorizontal size={16} strokeWidth={1.75} aria-hidden="true" />
			</button>
			{#if moreOpen}
				<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
				<div
					bind:this={menuElement}
					id="vm-detail-actions-menu"
					class="more-menu"
					role="menu"
					tabindex="-1"
					aria-label="More actions for {instanceName}"
					onkeydown={(event) => handleMenuNavigation(event, menuElement, () => closeMore(true))}
				>
					{#each rareActions as action (action.id)}
						{@const Icon = iconMap[action.id]}
						<button
							type="button"
							role="menuitem"
							tabindex="-1"
							data-action-id={action.id}
							class="menu-item"
							class:menu-item--danger={action.dangerous}
							title={action.disabledReason ?? action.label}
							aria-disabled={!action.enabled}
							onclick={() => handleAction(action)}
						>
							{#if Icon}<Icon size={14} aria-hidden="true" />{/if}
							<span class="menu-item-body">
								<span class="menu-item-label">{action.label}</span>
								{#if !action.enabled && action.disabledReason}
									<span class="menu-item-reason">{action.disabledReason}</span>
								{/if}
							</span>
						</button>
					{/each}
				</div>
			{/if}
		</div>
	{/if}
</div>

<style>
	.header-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.375rem;
		align-items: center;
		justify-content: flex-end;
	}
	.power-controls {
		display: inline-flex;
		align-items: center;
	}
	.power-controls :global(.tooltip-root .action-button) {
		border-radius: 0;
	}
	.power-controls :global(.tooltip-root:not(:first-child) .action-button) {
		border-inline-start-width: 0;
	}
	.power-controls :global(.tooltip-root:first-child .action-button) {
		border-start-start-radius: var(--radius-xs);
		border-end-start-radius: var(--radius-xs);
	}
	.power-controls :global(.tooltip-root:last-child .action-button) {
		border-start-end-radius: var(--radius-xs);
		border-end-end-radius: var(--radius-xs);
	}
	.action-separator {
		inline-size: 1px;
		block-size: 18px;
		flex: none;
		background: var(--shell-line);
	}
	.more-wrap {
		position: relative;
		display: inline-flex;
	}
	.more-button {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		inline-size: 28px;
		block-size: 28px;
		min-inline-size: 28px;
		min-block-size: 28px;
		padding: 0;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
		color: var(--shell-text-secondary);
		cursor: pointer;
		transition:
			background-color var(--duration-fast) var(--ease-default),
			border-color var(--duration-fast) var(--ease-default),
			color var(--duration-fast) var(--ease-default);
	}
	.more-button:hover {
		border-color: var(--shell-accent);
		background: var(--shell-accent-soft);
		color: var(--shell-text);
	}
	.more-button:focus-visible {
		outline: 2px solid var(--shell-accent);
		outline-offset: 2px;
	}
	.more-button[aria-expanded='true'] {
		border-color: var(--shell-accent);
		background: var(--shell-accent-soft);
		color: var(--shell-text);
	}
	.more-menu {
		position: absolute;
		right: 0;
		top: calc(100% + 0.25rem);
		z-index: 50;
		min-width: 15rem;
		max-width: 20rem;
		padding: 0.25rem 0;
		border: 1px solid var(--shell-line);
		border-radius: 0.375rem;
		background: var(--shell-surface);
		box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
	}
	.menu-item {
		width: 100%;
		display: flex;
		align-items: flex-start;
		gap: 0.6rem;
		padding: 0.45rem 0.75rem;
		text-align: left;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
	}
	.menu-item:hover:not([aria-disabled='true']) {
		background: var(--shell-surface-muted);
	}
	.menu-item--danger:hover:not([aria-disabled='true']) {
		background: var(--color-danger-light);
		color: var(--color-danger-dark);
	}
	.menu-item[aria-disabled='true'] {
		cursor: not-allowed;
		color: var(--shell-text-muted);
	}
	.menu-item:focus-visible {
		outline: 2px solid var(--shell-accent);
		outline-offset: -2px;
	}
	.menu-item :global(svg) {
		flex-shrink: 0;
		margin-top: 0.15rem;
	}
	.menu-item-body {
		display: flex; flex-direction: column; gap: 0.1rem; min-width: 0; flex: 1;
	}
	.menu-item-reason {
		font-size: var(--chv-text-xs); color: var(--shell-text-muted); white-space: normal;
	}
	@media (pointer: coarse) {
		.more-button {
			inline-size: var(--control-height-comfortable); block-size: var(--control-height-comfortable);
			min-inline-size: var(--control-height-comfortable); min-block-size: var(--control-height-comfortable);
		}
		.menu-item { min-height: var(--control-height-comfortable); }
	}
	@media (prefers-reduced-motion: reduce) { .more-button { transition: none; } }
</style>
