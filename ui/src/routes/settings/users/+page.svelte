<script lang="ts">
	import Button from '#lib/components/primitives/Button.svelte';
	import { Users, Plus } from 'lucide-svelte';
	import PageHeaderWithAction from '#lib/components/shell/PageHeaderWithAction.svelte';
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import CompactMetricCard from '#lib/components/shared/CompactMetricCard.svelte';
	import ErrorState from '#lib/components/shell/ErrorState.svelte';
	import ConfirmAction from '#lib/components/shared/ConfirmAction.svelte';
	import { toast } from '#lib/stores/toast.svelte.ts';
	import { mutateWithRefresh } from '#lib/stores/mutation.svelte.ts';
	import { getStoredToken } from '#lib/api/client.ts';
	import { listUsers, createUser, updateUser, deleteUser, type UserItem } from '#lib/bff/users.ts';
		import type { PageData } from './$types';
	import UserTable from '#lib/components/settings/UserTable.svelte';
	import UserEditModal from '#lib/components/settings/UserEditModal.svelte';
	import UserSupportPanel from '#lib/components/settings/UserSupportPanel.svelte';

	let { data }: { data: PageData } = $props();

	const token = getStoredToken() ?? undefined;

	let users: UserItem[] = $state([]);
	let loading = $state(false);
	let error = $state(false);

	$effect(() => {
		users = data.model?.users ?? [];
		error = data.model?.state === 'error';
	});

	let createOpen = $state(false);
	let editOpen = $state(false);
	let deleteOpen = $state(false);
	let selectedUser = $state<UserItem | null>(null);

	let createForm = $state({
		username: '', password: '', role: 'viewer', display_name: '', email: '',
		submitting: false, error: ''
	});

	let editForm = $state({
		role: '', display_name: '', email: '', password: '',
		submitting: false, error: ''
	});

	const pageDef = {
		href: '/settings/users',
		navLabel: 'Users',
		title: 'Users',
		eyebrow: 'Settings / Access',
		description: 'Manage users, roles, and access to the control plane.',
		icon: Users
	};

	async function reloadUsers() {
		loading = true;
		error = false;
		try {
			const res = await listUsers(token);
			users = res.items ?? [];
		} catch (err: any) {
			error = true;
			toast.error('Could not refresh users');
		} finally {
			loading = false;
		}
	}

	function openCreate() {
		createForm = { username: '', password: '', role: 'viewer', display_name: '', email: '', submitting: false, error: '' };
		createOpen = true;
	}

	function openEdit(user: UserItem) {
		selectedUser = user;
		editForm = { role: user.role, display_name: user.display_name ?? '', email: user.email ?? '', password: '', submitting: false, error: '' };
		editOpen = true;
	}

	async function handleCreateSave(payload: { username?: string; password: string; role: string; display_name: string; email: string }) {
		if (!payload.username?.trim()) { createForm.error = 'Username is required'; return; }
		if (payload.password.length < 8) { createForm.error = 'Password must be at least 8 characters'; return; }
		const username = payload.username;
		createForm.submitting = true;
		try {
			await mutateWithRefresh(
				() => createUser({
					username: username.trim(), password: payload.password,
					role: payload.role, display_name: payload.display_name.trim() || undefined,
					email: payload.email.trim() || undefined
				}, token),
				{
					successMessage: 'User created',
					errorMessage: 'Could not create user',
					skipRefresh: true,
				}
			);
			createOpen = false;
			await reloadUsers();
		} catch (err: any) {
			createForm.error = err.message || 'Could not create user';
		} finally { createForm.submitting = false; }
	}

	async function handleEditSave(payload: { password: string; role: string; display_name: string; email: string }) {
		if (!selectedUser) return;
		const user = selectedUser;
		editForm.submitting = true;
		try {
			await mutateWithRefresh(
				() => updateUser({
					user_id: user.user_id, role: payload.role || undefined,
					display_name: payload.display_name.trim() || undefined,
					email: payload.email.trim() || undefined,
					password: payload.password.trim() || undefined
				}, token),
				{
					successMessage: 'User updated',
					errorMessage: 'Could not update user',
					skipRefresh: true,
				}
			);
			editOpen = false;
			await reloadUsers();
		} catch (err: any) {
			editForm.error = err.message || 'Could not update user';
		} finally { editForm.submitting = false; }
	}

	async function handleDelete() {
		if (!selectedUser) return;
		const user = selectedUser;
		try {
			await mutateWithRefresh(
				() => deleteUser(user.user_id, token),
				{
					successMessage: 'User deleted',
					errorMessage: 'Could not delete user',
					skipRefresh: true,
				}
			);
			await reloadUsers();
		} catch (err: any) {
			// Error already toasted by mutateWithRefresh
		}
	}

	const adminCount = $derived(users.filter(u => u.role === 'admin').length);
</script>

<div class="inventory-page">
	<PageHeaderWithAction page={pageDef as any}>
		{#snippet actions()}
			<div class="header-actions">
				<Button variant="primary" onclick={openCreate}>
					<Plus size={14} />
					Add user
				</Button>
			</div>
		{/snippet}
	</PageHeaderWithAction>

	{#if error}
		<ErrorState title="Users unavailable" description="Could not load users from the control plane." />
	{:else}
		<div class="inventory-metrics">
			<CompactMetricCard label="Users" value={users.length} color="primary" />
			<CompactMetricCard label="Admins" value={adminCount} color="warning" />
		</div>

		<main class="inventory-main">
			<div class="settings-content">
				<UserTable {users} {loading} onedit={openEdit} ondelete={(user) => { selectedUser = user; deleteOpen = true; }} />
			</div>

			<UserSupportPanel />
		</main>
	{/if}
</div>

<UserEditModal
	user={null}
	bind:open={createOpen}
	submitting={createForm.submitting}
	error={createForm.error}
	onsave={handleCreateSave}
	onclose={() => createOpen = false}
/>

<UserEditModal
	user={selectedUser}
	bind:open={editOpen}
	submitting={editForm.submitting}
	error={editForm.error}
	onsave={handleEditSave}
	onclose={() => editOpen = false}
/>

<ConfirmAction
	bind:open={deleteOpen}
	title="Delete user"
	description={selectedUser ? `Delete user "${selectedUser.username}"? This permanently removes access and cannot be undone.` : ''}
	actionType="delete"
	confirmText="Delete user"
	onConfirm={handleDelete}
/>

<style>
	.inventory-page {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.header-actions {
		display: flex;
		align-items: center;
	}

	.inventory-metrics {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
		gap: 0.75rem;
	}

	.inventory-main {
		display: grid;
		grid-template-columns: 1fr 300px;
		gap: 1rem;
		align-items: start;
	}

	.settings-content {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

</style>
