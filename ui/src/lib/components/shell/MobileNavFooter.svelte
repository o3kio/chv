<script lang="ts">
	import { LogOut } from 'lucide-svelte';

	interface Props {
		userName: string;
		userEmail: string;
		handleLogout: () => void;
	}

	let { userName, userEmail, handleLogout }: Props = $props();
</script>

<div class="menu-footer">
	<div class="user-info">
		<div class="user-avatar">
			{userName.slice(0, 2).toUpperCase()}
		</div>
		<div class="user-details">
			<div class="user-name">{userName}</div>
			<div class="user-email">{userEmail}</div>
		</div>
	</div>

	<button
		type="button"
		class="logout-button"
		onclick={handleLogout}
		aria-label="Sign out"
	>
		<LogOut size={18} aria-hidden="true" />
	</button>
</div>

<style>
	.menu-footer {
		padding: 1rem;
		border-top: 1px solid var(--sidebar-border);
		background: var(--sidebar-surface);
		display: flex;
		align-items: center;
		justify-content: space-between;
	}

	.user-info {
		display: flex;
		align-items: center;
		gap: 0.75rem;
	}

	.user-avatar {
		width: 36px;
		height: 36px;
		border-radius: 50%;
		background: var(--sidebar-hover);
		border: 1px solid var(--sidebar-control-border);
		display: flex;
		align-items: center;
		justify-content: center;
		font-size: 0.75rem;
		font-weight: 600;
		color: var(--sidebar-text-strong);
	}

	.user-details {
		min-width: 0;
	}

	.user-name {
		font-size: 0.875rem;
		font-weight: 500;
		color: var(--sidebar-text-strong);
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}

	.user-email {
		font-size: 0.75rem;
		color: var(--sidebar-text-muted);
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}

	.logout-button {
		width: 44px;
		height: 44px;
		border-radius: 8px;
		display: flex;
		align-items: center;
		justify-content: center;
		color: var(--sidebar-text-muted);
		background: transparent;
		border: 1px solid transparent;
		cursor: pointer;
		transition: all 0.15s ease;
	}

	.logout-button:hover {
		background: var(--sidebar-hover);
		border-color: var(--sidebar-control-border-hover);
		color: var(--sidebar-danger-text);
	}

	.logout-button:focus-visible {
		outline: 2px solid var(--sidebar-focus);
		outline-offset: -2px;
	}
</style>
