<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import { ShieldCheck, Key, ShieldAlert } from 'lucide-svelte';
</script>

<aside class="support-area">
	<SectionCard title="Access control" icon={ShieldCheck}>
		<div class="domain-ops">
			<div class="safety-sign">
				<ShieldCheck size={16} />
				<span>Role-based access control is enforced</span>
			</div>
			<p class="meta-hint">Identity federation is not configured; users are managed locally by the control plane.</p>
		</div>
	</SectionCard>

	<SectionCard title="Roles" icon={Key}>
		<div class="role-matrix">
			<div class="role-item">
				<span class="tag warning">Admin</span>
				<span class="desc">Full access, including users and settings</span>
			</div>
			<div class="role-item">
				<span class="tag healthy">Operator</span>
				<span class="desc">Can change desired state and run tasks</span>
			</div>
			<div class="role-item">
				<span class="tag neutral">Viewer</span>
				<span class="desc">Read-only access</span>
			</div>
		</div>
	</SectionCard>

	<SectionCard title="Deletion" icon={ShieldAlert}>
		<p class="meta-hint">Deleting a user is permanent and recorded in Events.</p>
	</SectionCard>
</aside>

<style>
	.support-area {
		display: flex;
		flex-direction: column;
		gap: 1rem;
	}

	.safety-sign {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		padding: 0.75rem;
		background: rgba(var(--color-success-rgb), 0.1);
		color: var(--color-success);
		font-size: 10px;
		font-weight: 800;
		border-radius: var(--radius-xs);
	}

	.meta-hint {
		font-size: 10px;
		color: var(--chv-color-neutral-500);
		margin-top: 0.5rem;
		line-height: 1.4;
	}

	.role-matrix {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.role-item {
		display: flex;
		align-items: center;
		gap: 0.75rem;
	}

	.tag {
		font-size: 9px;
		font-weight: 800;
		padding: 0.125rem 0.375rem;
		border-radius: 2px;
		min-width: 60px;
		text-align: center;
	}

	.tag.warning { background: rgba(var(--color-warning-rgb), 0.1); color: var(--color-warning); }
	.tag.healthy { background: rgba(var(--color-success-rgb), 0.1); color: var(--color-success); }
	.tag.neutral { background: var(--bg-surface-muted); color: var(--chv-color-neutral-500); }

	.role-item .desc {
		font-size: 9px;
		font-weight: 700;
		color: var(--chv-color-neutral-400);
	}
</style>
