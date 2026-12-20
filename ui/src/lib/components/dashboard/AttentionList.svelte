<script lang="ts">
	import SeverityShield from '#lib/components/shell/SeverityShield.svelte';
	import { Server } from 'lucide-svelte';
	import type { AttentionItem } from '#lib/helpers/dashboard.ts';

	interface Props {
		items: AttentionItem[];
		showEmpty?: boolean;
		emptyTitle?: string;
		emptyDetail?: string;
	}

	let {
		items,
		showEmpty = true,
		emptyTitle = 'No alerts reported.',
		emptyDetail = 'No alerts need attention.'
	}: Props = $props();

	const kindLabels: Record<AttentionItem['kind'], string> = {
		'failed-operation': 'Failed operation',
		'operational-alert': 'Operational alert',
		incident: 'Unresolved incident',
		freshness: 'Freshness / updates',
		capacity: 'Allocation pressure'
	};
</script>

{#if items.length === 0 && showEmpty}
	<ul class="attention-list" data-testid="attention-list">
		<li class="attention-item attention-item--quiet">
			<Server size={15} aria-hidden="true" />
			<div>
				<p>{emptyTitle}</p>
				<span>{emptyDetail}</span>
			</div>
		</li>
	</ul>
{:else if items.length > 0}
	<ul class="attention-list" data-testid="attention-list">
		{#each items as item (item.id)}
			<li
				class="attention-item attention-item--{item.severity}"
				data-kind={item.kind}
				data-severity={item.severity}
				data-testid="attention-item"
			>
				<div class="attention-item__header">
					<SeverityShield severity={item.severity} />
					<span class="attention-kind">{kindLabels[item.kind]}</span>
					{#if item.grouped}
						<span class="attention-grouped" data-testid="attention-grouped">
							{item.count} duplicate signals grouped
						</span>
					{/if}
				</div>
				<p class="attention-title">{item.title}</p>
				{#if item.detail}
					<p class="attention-detail">{item.detail}</p>
				{/if}
				{#if item.meta}
					<p class="attention-meta">{item.meta}</p>
				{/if}
				{#if item.links.length > 0}
					<div class="attention-links">
						{#each item.links as link (link.href + link.label)}
							<a
								href={link.href}
								data-testid="attention-link"
								class="attention-link"
							>
								{link.label}
							</a>
						{/each}
					</div>
				{/if}
			</li>
		{/each}
	</ul>
{/if}

<style>
	.attention-list {
		list-style: none;
		padding: 0;
		margin: 0;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.attention-item {
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
		padding: 0.65rem 0.75rem;
		background: var(--bg-surface-muted);
		border: 1px solid var(--border-subtle);
		border-left: 3px solid var(--border-subtle);
		border-radius: var(--radius-sm);
		min-width: 0;
	}

	.attention-item--critical {
		border-left-color: var(--color-danger);
	}

	.attention-item--warning {
		border-left-color: var(--color-warning);
	}

	.attention-item--info {
		border-left-color: var(--shell-line-strong);
	}

	.attention-item__header {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.4rem;
	}

	.attention-kind {
		font-size: 10px;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.05em;
		color: var(--shell-text-muted);
	}

	.attention-grouped {
		font-size: 10px;
		font-weight: 600;
		color: var(--color-warning);
	}

	.attention-title {
		margin: 0;
		font-size: var(--chv-text-sm);
		font-weight: 600;
		line-height: 1.4;
		color: var(--shell-text);
		overflow-wrap: anywhere;
	}

	.attention-detail,
	.attention-meta {
		margin: 0;
		font-size: var(--chv-text-xs);
		line-height: 1.45;
		color: var(--shell-text-secondary);
		overflow-wrap: anywhere;
	}

	.attention-meta {
		color: var(--shell-text-muted);
	}

	.attention-links {
		display: flex;
		flex-wrap: wrap;
		gap: 0.35rem;
		padding-top: 0.15rem;
	}

	.attention-link {
		display: inline-flex;
		align-items: center;
		min-height: 24px;
		padding: 0 0.5rem;
		border: 1px solid var(--content-control-border);
		border-radius: var(--radius-xs);
		background: var(--content-surface);
		color: var(--shell-text);
		font-size: 10px;
		font-weight: 600;
		text-decoration: none;
	}

	.attention-link:hover {
		border-color: var(--shell-accent);
		color: var(--shell-accent);
	}

	.attention-link:focus-visible {
		outline: 2px solid var(--content-focus);
		outline-offset: 2px;
	}

	.attention-item--quiet {
		display: grid;
		grid-template-columns: auto 1fr;
		align-items: start;
		color: var(--color-success);
	}

	.attention-item--quiet p {
		margin: 0;
		font-size: var(--chv-text-sm);
		line-height: 1.45;
		color: var(--shell-text);
	}

	.attention-item--quiet span {
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
	}
</style>
