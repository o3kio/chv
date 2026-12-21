<script lang="ts">
	import FormField from '#lib/components/shared/FormField.svelte';
	import Input from '#lib/components/primitives/TextInput.svelte';
	import type { CloudInitErrors } from '#lib/webui/vm-provisioning.ts';

	interface Props {
		username: string;
		sshKey: string;
		userData: string;
		errors: CloudInitErrors;
		submitting: boolean;
	}

	let {
		username = $bindable(),
		sshKey = $bindable(),
		userData = $bindable(),
		errors,
		submitting
	}: Props = $props();
</script>

<div class="space-y-3">
	<h3 class="text-sm font-semibold text-ink">Guest access</h3>
	<p class="text-xs text-muted">
		SSH public keys and cloud-init content stay in this browser tab's memory only. They are
		never written to localStorage, sessionStorage, cookies, URLs, or logs.
	</p>

	<FormField label="Username" required labelFor="vm-username" error={errors.username}>
		<Input
			id="vm-username"
			bind:value={username}
			density="compact"
			placeholder="admin"
			disabled={submitting}
		/>
	</FormField>

	<FormField
		label="SSH Public Key"
		labelFor="vm-ssh-key"
		helper="One OpenSSH public key per line. Never paste a private key."
		error={errors.sshKey}
	>
		<textarea
			id="vm-ssh-key"
			bind:value={sshKey}
			placeholder="ssh-ed25519 AAAA... user@host"
			class="w-full rounded-sm border border-(--content-control-border) bg-(--content-surface) px-2 py-1 font-mono text-[13px] focus:border-primary focus:outline-hidden focus:ring-2 focus:ring-primary/20"
			rows={3}
			disabled={submitting}
			aria-invalid={Boolean(errors.sshKey)}
			aria-describedby={errors.sshKey ? 'vm-ssh-key-error' : undefined}
		></textarea>
	</FormField>

	<FormField
		label="User Data (cloud-init)"
		helper="Optional cloud-config YAML appended after the generated user and SSH key. Do not define a top-level users: key when using the Guest access fields."
		labelFor="vm-userdata"
		error={errors.userData}
	>
		<textarea
			id="vm-userdata"
			bind:value={userData}
			placeholder="#cloud-config"
			class="w-full rounded-sm border border-(--content-control-border) bg-(--content-surface) px-3 py-2 font-mono text-sm focus:border-primary focus:outline-hidden focus:ring-2 focus:ring-primary/20"
			rows={4}
			disabled={submitting}
			aria-invalid={Boolean(errors.userData)}
			aria-describedby={errors.userData ? 'vm-userdata-error' : undefined}
		></textarea>
	</FormField>
</div>

<style>
	@media (pointer: coarse) { textarea { min-height: 5rem; } }
</style>
