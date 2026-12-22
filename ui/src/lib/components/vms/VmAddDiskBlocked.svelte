<script lang="ts">
	interface Props {
		message: string;
	}

	let { message }: Props = $props();
</script>

<div class="blocked" role="alert" data-testid="add-disk-outcome">
	<p class="blocked-message">{message}</p>
	<p class="blocked-note">
		Do not submit another create until task history and current volumes have been reconciled.
	</p>
	<p class="blocked-links">
		<a href="/tasks">Inspect task history</a>
		<span aria-hidden="true">·</span>
		<a href="/volumes">Check volumes</a>
	</p>
</div>

<style>
	.blocked {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.blocked-message {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--color-danger);
		border-radius: 0.3rem;
		background: var(--color-danger-light);
		color: var(--color-danger);
		font-size: var(--chv-text-sm);
	}

	.blocked-note,
	.blocked-links {
		margin: 0;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-muted);
	}

	.blocked-links {
		display: flex;
		gap: 0.5rem;
		align-items: center;
	}

	.blocked-links a {
		color: var(--shell-accent);
	}
</style>
