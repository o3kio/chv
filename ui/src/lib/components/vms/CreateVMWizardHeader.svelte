<script lang="ts">
	interface Props { titleId: string; step: number; }
	let { titleId, step }: Props = $props();
	const steps = [
		{ number: 1, label: 'Basics' },
		{ number: 2, label: 'Guest access' },
		{ number: 3, label: 'Review' }
	];
</script>

<div class="wizard-heading">
	<h2 id={titleId}>Create instance <span>— Step {step} of 3</span></h2>
	<ol aria-label="Provisioning steps">
		{#each steps as item}
			<li class:current={step === item.number} class:complete={step > item.number} aria-current={step === item.number ? 'step' : undefined}>
				<span aria-hidden="true">{item.number}</span> {item.label}
			</li>
		{/each}
	</ol>
</div>

<style>
	.wizard-heading h2 { margin: 0; color: var(--content-text); font-size: var(--chv-text-lg); font-weight: 600; line-height: 1.25; }
	.wizard-heading h2 span { color: var(--content-muted); font-size: var(--chv-text-xs); font-weight: 500; }
	.wizard-heading ol { display: flex; flex-wrap: wrap; gap: 0.75rem; margin: 0.4rem 0 0; padding: 0; list-style: none; color: var(--content-muted); font-size: var(--chv-text-xs); }
	.wizard-heading li { display: inline-flex; align-items: center; gap: 0.3rem; }
	.wizard-heading li > span { display: inline-flex; width: 1rem; height: 1rem; align-items: center; justify-content: center; border: 1px solid var(--content-border); border-radius: 999px; font-size: 9px; font-variant-numeric: tabular-nums; }
	.wizard-heading li.current { color: var(--color-primary); font-weight: 600; }
	.wizard-heading li.current > span { border-color: var(--color-primary); background: var(--color-primary-light); }
	.wizard-heading li.complete { color: var(--status-healthy-text); }
	.wizard-heading li.complete > span { border-color: var(--status-healthy-border); background: var(--status-healthy-bg); }
</style>
