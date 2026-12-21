<script lang="ts">
	import type { RunStatus } from '#lib/bff/architectures.ts';
	import DomainStatusBadge from '#lib/components/shared/DomainStatusBadge.svelte';

	interface Props {
		status: RunStatus;
		ariaLabel?: string;
	}

	let { status, ariaLabel }: Props = $props();
	const label: Record<RunStatus, string> = {
		queued: 'Queued',
		running: 'Running',
		succeeded: 'Succeeded',
		partially_failed: 'Partially failed',
		failed: 'Failed',
		cancelled: 'Cancelled'
	};
</script>

<span
	role="status"
	data-testid="run-status-badge"
	data-status={status}
	aria-label={ariaLabel ?? 'Run status: ' + label[status]}
>
	<span aria-hidden="true">
		<DomainStatusBadge domain="task" value={status} labelOverride={label[status]} />
	</span>
</span>
