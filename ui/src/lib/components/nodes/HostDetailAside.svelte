<script lang="ts">
	import SectionCard from '#lib/components/shell/SectionCard.svelte';
	import PropertyGrid from '#lib/components/shell/PropertyGrid.svelte';
	import { Info, ShieldCheck, AlertTriangle } from 'lucide-svelte';
	import type { NodeDetailModel } from '#lib/webui/node-detail-model.ts';
	import {
		nodeObservationFromPlacement,
		nodeObservationLabel,
		nodeObservationStateLabel,
		nodeStateTone
	} from '#lib/webui/node-state.ts';
	import {
		healthPresentation,
		valueOrNotAvailable,
		valueOrNotObserved
	} from '#lib/webui/detail-presentation.ts';

	interface Props {
		summary: NodeDetailModel['summary'];
		configuration: NodeDetailModel['configuration'];
		nowMs: number;
		receivedAtMs: number | null;
	}

	let { summary, configuration, nowMs, receivedAtMs }: Props = $props();

	const observation = $derived(
		nodeObservationFromPlacement(summary.placement, nowMs, receivedAtMs)
	);
	const stateTone = $derived(
		nodeStateTone(
			summary.state,
			summary.health,
			summary.placement,
			nowMs,
			receivedAtMs,
			summary.maintenance
		)
	);
	const healthConfirmedHealthy = $derived(stateTone === 'healthy');
	const health = $derived(
		healthPresentation(
			summary.health,
			'No health signal was supplied; health is not inferred from lifecycle state.'
		)
	);
	const configProps = $derived(
		configuration.map((item) => {
			if (item.value?.trim()) {
				if (item.label === 'Host ID') {
					return { ...item, copyLabel: 'Host ID' };
				}
				return { ...item };
			}
			return {
				label: item.label,
				...valueOrNotAvailable(item.value, 'Not supplied by the host detail endpoint.')
			};
		})
	);
</script>

<aside class="support-area" aria-label="Host health and details">
	<SectionCard title="Health" icon={ShieldCheck}>
		{#if healthConfirmedHealthy}
			<div class="safety-sign">
				<ShieldCheck size={16} />
				<span>Health reported healthy</span>
			</div>
		{:else}
			<div class="safety-sign alert">
				<AlertTriangle size={16} />
				<span>
					{#if summary.health.trim().toLowerCase() === 'healthy'}
						Healthy health signal not confirmed by fresh observation
					{:else if summary.health.trim()}
						Health reported {summary.health.trim()}
					{:else}
						{health.value} — {health.subtext}
					{/if}
				</span>
			</div>
		{/if}
		{#if observation.stale}
			<p class="stale-note">
				Agent observation is stale ({nodeObservationLabel(summary.placement, nowMs, receivedAtMs)}).
				Lifecycle authority is unchanged; revalidate before depending on this state.
			</p>
		{/if}
	</SectionCard>

	<SectionCard title="Host details">
		<PropertyGrid
			columns={1}
			properties={[
				{ label: 'Version', ...valueOrNotAvailable(summary.version) },
				{
					label: 'Uptime',
					...valueOrNotObserved(summary.uptime, 'No uptime report was supplied by the host agent.')
				},
				{
					label: 'Last check-in',
					...valueOrNotObserved(
						summary.last_checkin,
						'No check-in timestamp was supplied by the host agent.'
					)
				},
				{ label: 'Last observed', value: nodeObservationLabel(summary.placement, nowMs, receivedAtMs) },
				{ label: 'Observation state', value: nodeObservationStateLabel(summary.placement, nowMs, receivedAtMs) },
				{
					label: 'Observation source',
					value: observation.source ?? 'Not available',
					subtext: observation.source ?? 'No observation source was returned by the host detail endpoint.'
				}
			]}
		/>
	</SectionCard>

	<SectionCard title="Configuration" icon={Info}>
		<PropertyGrid properties={configProps} columns={1} />
	</SectionCard>
</aside>

<style>
	.support-area {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		min-width: 0;
	}

	.safety-sign {
		display: flex;
		align-items: center;
		gap: 0.45rem;
		font-size: var(--chv-text-sm);
		color: var(--shell-text);
	}

	.safety-sign.alert {
		color: var(--color-warning-dark);
	}

	.stale-note {
		margin: 0.5rem 0 0;
		font-size: var(--chv-text-xs);
		color: var(--shell-text-muted);
		line-height: 1.5;
	}
</style>
