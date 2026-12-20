<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import TaskTimeline from '#lib/components/shell/TaskTimeline.svelte';
	import VolumeSummaryPanel from './VolumeSummaryPanel.svelte';
	import VolumeConfigurationPanel from './VolumeConfigurationPanel.svelte';
	import type { VolumeDetailModel } from '#lib/webui/volume-detail-model.ts';
	import { buildVolumeDetailView } from '#lib/webui/volume-detail-view.ts';
	import { Activity } from 'lucide-svelte';

	interface Props {
		detail: VolumeDetailModel;
	}

	let { detail }: Props = $props();

	const view = $derived(
		buildVolumeDetailView(detail.summary, detail.configuration, detail.recent_tasks)
	);
</script>

{#if detail.currentTab === 'configuration'}
	<VolumeConfigurationPanel {detail} />
{:else if detail.currentTab === 'monitoring'}
	<SectionCard title="Volume monitoring" icon={Activity}>
		<div class="unavailable-note">
			<strong>Not available</strong>
			<p>
				The monitoring subsystem exposes host and instance targets only. Volume-level
				utilization and I/O series are not available from this control plane; allocated size
				is shown under Summary and Configuration.
			</p>
		</div>
	</SectionCard>
{:else if detail.currentTab === 'tasks'}
	<SectionCard title="Volume tasks" icon={Activity} badgeLabel={String(detail.recent_tasks.length)}>
		<TaskTimeline tasks={view.timelineTasks} />
	</SectionCard>
{:else if detail.currentTab === 'events'}
	<SectionCard title="Volume events" icon={Activity}>
		<div class="unavailable-note">
			<strong>Not available</strong>
			<p>
				The volume detail endpoint does not supply event history. Cluster audit events remain
				available in the Events workspace.
			</p>
			<a href="/events">Open Events</a>
		</div>
	</SectionCard>
{:else}
	<VolumeSummaryPanel {detail} />
{/if}

<style>
	.unavailable-note {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		font-size: var(--chv-text-sm);
		color: var(--shell-text-secondary);
	}

	.unavailable-note p {
		margin: 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.5;
	}

	.unavailable-note a {
		color: var(--shell-accent);
		font-size: var(--chv-text-xs);
		font-weight: 600;
	}
</style>
