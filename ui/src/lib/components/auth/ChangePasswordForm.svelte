<script lang="ts">
	import { goto } from '$app/navigation';
	import { clearToken } from '#lib/api/client.ts';
	import { clearSessionScopedState } from '#lib/shell/session-scope.ts';
	import { toast } from '#lib/stores/toast.svelte.ts';
	import PasswordField from './PasswordField.svelte';
	import {
		MIN_PASSWORD_LENGTH,
		changePassword,
		validatePasswordChange
	} from '#lib/webui/change-password.ts';

	let currentPassword = $state('');
	let newPassword = $state('');
	let confirmPassword = $state('');
	let error = $state('');
	let loading = $state(false);

	async function handleChangePassword() {
		error = validatePasswordChange(currentPassword, newPassword, confirmPassword);
		if (error) return;

		loading = true;
		try {
			await changePassword(currentPassword, newPassword);
			toast.success('Password updated successfully. Please log in again.');

			// The password change increments token_version, revoking every prior
			// session. Clear the hint cookies, revoke server-side, and re-login.
			clearToken();
			await clearSessionScopedState();

			await goto('/login', {
				replace: true,
				refreshAll: true
			});

			if (typeof window !== 'undefined' && window.location.pathname === '/change-password') {
				window.location.replace('/login');
			}
		} catch (err) {
			error = err instanceof Error ? err.message : 'Password change failed';
			toast.error(error);
		} finally {
			loading = false;
		}
	}

	function handleKeydown(event: KeyboardEvent) {
		if (event.key === 'Enter') {
			handleChangePassword();
		}
	}
</script>

<main class="login-body">
	<p class="info-text">
		Your account requires a password change before you can access the platform. Please enter your
		current password and choose a new one.
	</p>

	<PasswordField
		id="current-password"
		label="Current Password"
		bind:value={currentPassword}
		onkeydown={handleKeydown}
		placeholder="••••••••"
		autocomplete="current-password"
	/>

	<PasswordField
		id="new-password"
		label="New Password"
		bind:value={newPassword}
		onkeydown={handleKeydown}
		placeholder="••••••••••••"
		autocomplete="new-password"
		hint={`Minimum ${MIN_PASSWORD_LENGTH} characters`}
	/>

	<PasswordField
		id="confirm-password"
		label="Confirm New Password"
		bind:value={confirmPassword}
		onkeydown={handleKeydown}
		placeholder="••••••••••••"
		autocomplete="new-password"
	/>

	{#if error}
		<div class="login-error">
			<span class="error-mark">!</span>
			<span class="error-msg">{error}</span>
		</div>
	{/if}

	<button
		type="button"
		class="btn-login"
		onclick={(e) => {
			e.preventDefault();
			handleChangePassword();
		}}
		disabled={loading}
	>
		{#if loading}
			<div class="loading-dots">
				<span></span><span></span><span></span>
			</div>
		{:else}
			Update Password
		{/if}
	</button>

	<footer class="login-footer">
		<p>Technical access is logged and audited. Unauthorized attempts are prohibited.</p>
	</footer>
</main>

<style>
	.login-body {
		padding: 2rem;
		display: flex;
		flex-direction: column;
		gap: 1.5rem;
	}

	.info-text {
		font-size: 0.8rem;
		color: var(--chv-color-neutral-500);
		line-height: 1.5;
		margin: 0;
	}

	.login-error {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		padding: 0.75rem;
		background: var(--color-danger-light);
		border: 1px solid var(--color-danger);
		border-radius: var(--radius-xs);
	}

	.error-mark {
		width: 1rem;
		height: 1rem;
		display: grid;
		place-items: center;
		background: var(--action-danger-bg);
		color: var(--action-danger-text);
		font-weight: 800;
		font-size: 10px;
		border-radius: 50%;
	}

	.error-msg {
		font-size: 11px;
		font-weight: 600;
		color: var(--color-danger);
	}

	.btn-login {
		width: 100%;
		background: var(--action-primary-bg);
		color: var(--action-primary-text);
		border: none;
		padding: 0.9rem;
		font-size: 0.8rem;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.1em;
		border-radius: var(--radius-sm);
		cursor: pointer;
		transition: all 0.2s ease;
		display: grid;
		place-items: center;
	}

	.btn-login:hover:not(:disabled) {
		background: var(--action-primary-bg-hover);
		transform: translateY(-1px);
		box-shadow: 0 4px 12px var(--color-primary-light);
	}

	.btn-login:disabled {
		opacity: 0.6;
		cursor: not-allowed;
	}

	.login-footer {
		border-top: 1px solid var(--border-subtle);
		padding-top: 1.5rem;
		text-align: center;
	}

	.login-footer p {
		font-size: 10px;
		color: var(--chv-color-neutral-400);
		line-height: 1.5;
		margin: 0;
	}

	/* Loading State */
	.loading-dots {
		display: flex;
		gap: 4px;
	}

	.loading-dots span {
		width: 5px;
		height: 5px;
		background: currentColor;
		border-radius: 50%;
		animation: bounce 1.4s infinite ease-in-out both;
	}

	.loading-dots span:nth-child(1) {
		animation-delay: -0.32s;
	}
	.loading-dots span:nth-child(2) {
		animation-delay: -0.16s;
	}

	@keyframes bounce {
		0%,
		80%,
		100% {
			transform: scale(0);
		}
		40% {
			transform: scale(1);
		}
	}
</style>
