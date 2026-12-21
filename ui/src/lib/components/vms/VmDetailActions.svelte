<script lang="ts">
	import { tick } from 'svelte';
	import type { InstanceActionDefinition } from '#lib/api/types.ts';
	import { focusFirstMenuItem, handleMenuNavigation } from '#lib/components/shared/menu-keyboard.ts';
	import {
		Play,
		Power,
		RotateCcw,
		Terminal,
		Zap,
		ArrowRightLeft,
		Pencil,
		Trash2,
		MoreHorizontal
	} from 'lucide-svelte';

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

	const iconMap: Record<string, typeof Play> = {
		console: Terminal,
		start: Play,
		shutdown: Power,
		restart: RotateCcw,
		poweroff: Zap,
		migrate: ArrowRightLeft,
		rename: Pencil,
		delete: Trash2
	};

	const commonActions = $derived(
		actions.filter((action) => action.placement === 'toolbar' && action.id !== 'open')
	);
	const rareActions = $derived(actions.filter((action) => action.placement === 'menu'));
	const disabledCommon = $derived(commonActions.filter((action) => !action.enabled));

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
	<div class="common-actions" role="group" aria-label="Instance actions">
		{#each commonActions as action (action.id)}
			{@const Icon = iconMap[action.id]}
			<button
				type="button"
				data-action-id={action.id}
				class="action-button"
				class:action-button--primary={action.id === 'start' && action.enabled}
				disabled={!action.enabled}
				title={action.disabledReason ?? action.label}
				onclick={() => handleAction(action)}
			>
				{#if Icon}<Icon size={13} aria-hidden="true" />{/if}
				<span>{action.label}</span>
			</button>
		{/each}
	</div>

	{#if rareActions.length > 0}
		<div class="more-wrap" bind:this={menuRef}>
			<button
				bind:this={triggerElement}
				type="button"
				class="action-button more-button"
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
				<MoreHorizontal size={13} aria-hidden="true" />
				<span>More actions</span>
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

{#if disabledCommon.length > 0}
	<div class="action-hints" role="status" aria-live="polite">
		{#each disabledCommon as action (action.id)}
			<span class="action-hint">
				<strong>{action.label}:</strong> {action.disabledReason}
			</span>
		{/each}
	</div>
{/if}

<style>
	.header-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.375rem;
		align-items: center;
		justify-content: flex-end;
	}
	.common-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
		align-items: center;
	}
	.action-button {
		display: inline-flex;
		align-items: center;
		gap: 0.35rem;
		min-height: 1.9rem;
		padding: 0 0.65rem;
		border: 1px solid var(--shell-line);
		border-radius: var(--radius-xs);
		background: var(--shell-surface);
		color: var(--shell-text-secondary);
		font-size: var(--chv-text-xs);
		font-weight: 600;
		cursor: pointer;
		transition: background 120ms ease, border-color 120ms ease, color 120ms ease;
	}
	.action-button:hover:not(:disabled) {
		border-color: var(--shell-accent);
		background: var(--shell-accent-soft);
		color: var(--shell-text);
	}
	.action-button:disabled {
		cursor: not-allowed;
		opacity: 0.5;
	}
	.action-button--primary {
		background: var(--shell-accent);
		border-color: var(--shell-accent);
		color: var(--color-sidebar-text-active, #ffffff);
	}
	.action-button--primary:hover:not(:disabled) {
		background: var(--color-primary-active);
		color: var(--color-sidebar-text-active, #ffffff);
	}
	.more-wrap { position: relative; }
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
		display: flex;
		flex-direction: column;
		gap: 0.1rem;
		min-width: 0;
		flex: 1;
	}
	.menu-item-reason {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		white-space: normal;
	}
	.action-hints {
		display: flex;
		flex-wrap: wrap;
		justify-content: flex-end;
		gap: 0.25rem 0.75rem;
		margin-top: 0.3rem;
	}
	.action-hint {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
	@media (max-width: 720px) {
		.action-hints { justify-content: flex-start; }
	}
	@media (pointer: coarse) {
		.action-button { min-width: var(--control-height-comfortable); min-height: var(--control-height-comfortable); }
		.menu-item { min-height: var(--control-height-comfortable); }
	}
</style>
