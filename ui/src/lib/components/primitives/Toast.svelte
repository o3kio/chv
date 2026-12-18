<script lang="ts">
	import { toast, type ToastAction, type ToastType } from '#lib/stores/toast.svelte.ts';
	import { CheckCircle2, AlertTriangle, Info as InfoIcon, X } from 'lucide-svelte';

	interface Props {
		id: string;
		type: ToastType;
		message: string;
		action?: ToastAction;
	}

	let { id, type, message, action }: Props = $props();

	function handleDismiss() {
		toast.dismiss(id);
	}
</script>

<div
	class="toast toast--{type}"
	role="alert"
	aria-live={type === 'error' ? 'assertive' : 'polite'}
	aria-atomic="true"
>
	<div class="toast-indicator"></div>
	
	<div class="toast-icon">
		{#if type === 'success'}<CheckCircle2 size={16} />
		{:else if type === 'error'}<AlertTriangle size={16} />
		{:else}<InfoIcon size={16} />{/if}
	</div>

	<div class="toast-content">
		<span class="toast-message">{message}</span>
		{#if action}
			<a
				class="toast-action"
				href={action.href}
				aria-label={action.ariaLabel ?? action.label}
				data-testid="toast-action"
			>
				{action.label}
			</a>
		{/if}
	</div>

	<button
		onclick={handleDismiss}
		class="toast-close"
		aria-label="Dismiss notification"
		type="button"
	>
		<X size={14} />
	</button>
</div>

<style>
	.toast {
		width: 320px;
		max-width: 100%;
		background: var(--content-surface);
		border: 1px solid var(--content-control-border);
		display: flex;
		align-items: center;
		gap: 0.75rem;
		padding: 0.75rem 1rem;
		position: relative;
		box-shadow: 0 4px 20px rgba(0, 0, 0, 0.2);
	}

	.toast-indicator {
		position: absolute;
		left: 0;
		top: 0;
		bottom: 0;
		width: 3px;
		background: var(--content-control-border);
	}

	.toast--success .toast-indicator { background: var(--action-success-bg); }
	.toast--error .toast-indicator { background: var(--action-danger-bg); }
	.toast--info .toast-indicator { background: var(--color-info); }

	.toast-icon {
		display: flex;
		flex-shrink: 0;
	}

	.toast--success .toast-icon { color: var(--color-success); }
	.toast--error .toast-icon { color: var(--color-danger); }
	.toast--info .toast-icon { color: var(--color-info); }

	.toast-content {
		flex: 1;
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		font-size: 11px;
		font-weight: 600;
		color: var(--content-text);
		line-height: 1.4;
	}

	.toast-action {
		align-self: flex-start;
		font-size: 11px;
		font-weight: 600;
		color: var(--color-info);
		text-decoration: underline;
	}

	.toast-action:focus-visible {
		outline: 2px solid var(--color-info);
		outline-offset: 2px;
	}

	.toast-close {
		flex-shrink: 0;
		background: transparent;
		border: none;
		color: var(--content-muted);
		cursor: pointer;
		padding: 2px;
		display: grid;
		place-items: center;
		transition: color 0.1s ease;
	}

	.toast-close:hover {
		color: var(--content-text);
	}
</style>
