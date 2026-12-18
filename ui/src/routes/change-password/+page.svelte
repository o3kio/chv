<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { isLoggedIn } from '#lib/api/client.ts';
	import ChangePasswordForm from '#lib/components/auth/ChangePasswordForm.svelte';

	// Redirect to login if the server has not established a session.
	onMount(() => {
		if (!isLoggedIn()) {
			void goto('/login', { replace: true });
		}
	});
</script>

<div class="login-gateway">
	<div class="login-card">
		<header class="login-header">
			<div class="brand">
				<div class="brand-mark">CHV</div>
				<div class="brand-text">
					<span class="title">CellHV Infrastructure</span>
					<span class="subtitle">Cloud Hypervisor Platform</span>
				</div>
			</div>
			<h2 class="gateway-title">Password Rotation Required</h2>
		</header>

		<ChangePasswordForm />
	</div>
</div>

<style>
	.login-gateway {
		min-height: 100vh;
		display: grid;
		place-items: center;
		background-color: var(--content-bg);
		background-image:
			radial-gradient(var(--dot-grid) 1px, transparent 0),
			radial-gradient(var(--dot-grid) 1px, transparent 0);
		background-position:
			0 0,
			12px 12px;
		background-size: 24px 24px;
		padding: 1.5rem;
	}

	.login-card {
		width: 100%;
		max-width: 400px;
		background: var(--content-surface);
		border: 1px solid var(--content-border);
		border-radius: var(--radius-sm);
		box-shadow: 0 20px 50px rgba(0, 0, 0, 0.3);
		overflow: hidden;
	}

	.login-header {
		padding: 2rem;
		background: var(--content-surface-muted);
		border-bottom: 1px solid var(--content-border);
	}

	.brand {
		display: flex;
		align-items: center;
		gap: 1rem;
		margin-bottom: 1.5rem;
	}

	.brand-mark {
		width: 3rem;
		height: 3rem;
		display: grid;
		place-items: center;
		background: var(--action-primary-bg);
		color: var(--action-primary-text);
		font-size: 1rem;
		font-weight: 800;
		border-radius: var(--radius-sm);
		letter-spacing: 0.1em;
	}

	.brand-text {
		display: flex;
		flex-direction: column;
	}

	.brand-text .title {
		font-size: 1.1rem;
		font-weight: 700;
		color: var(--content-text);
	}

	.brand-text .subtitle {
		font-size: 0.65rem;
		text-transform: uppercase;
		font-weight: 600;
		color: var(--content-subtle);
		letter-spacing: 0.05em;
	}

	.gateway-title {
		font-size: 0.75rem;
		text-transform: uppercase;
		font-weight: 700;
		color: var(--content-muted);
		letter-spacing: 0.1em;
		margin: 0;
	}
</style>
