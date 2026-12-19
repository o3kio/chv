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
		class="sidebar-icon-button min-w-8 min-h-8"
		onclick={() => theme.toggle()}
		aria-label="Toggle theme"
		title={theme.value === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
	>
		{#if theme.value === 'dark'}<Sun size={14} />{:else}<Moon size={14} />{/if}
	</button>
	<a
		href="/settings"
		class="sidebar-icon-button min-w-8 min-h-8"
		aria-label="Settings"
	>
		<Settings size={14} />
	</a>
	<button
		type="button"
		class="sidebar-icon-button min-w-8 min-h-8"
		onclick={onLogout}
		aria-label="Sign out"
	>
		<LogOut size={14} />
	</button>
</div>
