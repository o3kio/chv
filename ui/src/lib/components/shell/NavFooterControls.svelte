<script lang="ts">
	import { Moon, Sun, Settings, LogOut } from 'lucide-svelte';
	import { theme } from '#lib/stores/theme.svelte.ts';

	interface Props {
		onLogout: () => void;
	}

	let { onLogout }: Props = $props();
</script>

<div class="flex gap-2">
	<button
		type="button"
		class="sidebar-icon-button"
		onclick={() => theme.toggle()}
		aria-label="Toggle theme"
		title={theme.value === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
	>
		{#if theme.value === 'dark'}<Sun size={12} />{:else}<Moon size={12} />{/if}
	</button>
	<a
		href="/settings"
		class="sidebar-icon-button"
		aria-label="Settings"
	>
		<Settings size={12} />
	</a>
	<button
		type="button"
		class="sidebar-icon-button"
		onclick={onLogout}
		aria-label="Sign out"
	>
		<LogOut size={12} />
	</button>
</div>
