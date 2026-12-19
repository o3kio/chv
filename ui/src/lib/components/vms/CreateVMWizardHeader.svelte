<script lang="ts">
	interface Props {
		titleId: string;
		step: number;
	}

	let { titleId, step }: Props = $props();

	const steps = [
		{ number: 1, label: 'Basics' },
		{ number: 2, label: 'Guest access' },
		{ number: 3, label: 'Review' }
	];
</script>

<div>
	<h2 id={titleId} class="text-base font-semibold text-ink">
		Create instance — Step {step} of 3
	</h2>
	<ol class="mt-1 flex flex-wrap items-center gap-2 text-xs" aria-label="Provisioning steps">
		{#each steps as item}
			<li
				class={step === item.number ? 'font-semibold text-primary' : 'text-muted'}
				aria-current={step === item.number ? 'step' : undefined}
			>
				{item.number}. {item.label}
			</li>
		{/each}
	</ol>
</div>
