<script lang="ts">
	import { goto } from '$app/navigation';
	import Button from '#lib/components/primitives/Button.svelte';
	import ArchitectureMetaPanel from '#lib/components/architectures/dashboard/ArchitectureMetaPanel.svelte';
	import StaleVersionBanner from '#lib/components/architectures/dashboard/StaleVersionBanner.svelte';
	import StarterBanner from '#lib/components/architectures/dashboard/StarterBanner.svelte';
	import ValidationFindingsPanel from '#lib/components/architectures/dashboard/ValidationFindingsPanel.svelte';
	import FleetCheckPanel from '#lib/components/architectures/dashboard/FleetCheckPanel.svelte';
	import PlanReviewPanel from '#lib/components/architectures/dashboard/PlanReviewPanel.svelte';
	import YamlSidePanel from '#lib/components/architectures/dashboard/YamlSidePanel.svelte';
	import DriftReportPanel from '#lib/components/architectures/drift/DriftReportPanel.svelte';
	import NetboxPanel from '#lib/components/architectures/netbox/NetboxPanel.svelte';
	import ArchitectureDetailHeader from './ArchitectureDetailHeader.svelte';
	import ArchitectureTabs from './ArchitectureTabs.svelte';
	import ArchitectureOverviewPanel from './ArchitectureOverviewPanel.svelte';
	import WorkflowGuidance from './WorkflowGuidance.svelte';
	import FindingContextBar from './FindingContextBar.svelte';
	import type { ArchitectureDetailController } from '#lib/architectures/detail-controller.svelte.ts';

	interface Props {
		controller: ArchitectureDetailController;
	}

	let { controller }: Props = $props();

	const detail = $derived(controller.detail);
	const current = $derived(controller.current);
</script>

<div class="page" data-testid="architecture-detail-page">
	{#if detail.state === 'error' || !current}
		<div class="error-banner" role="alert">
			<strong>Could not load architecture {detail.state === 'error' ? detail.id : ''}.</strong>
			<span>
				{detail.state === 'error' ? detail.errorMessage : 'No data returned by the server.'}
			</span>
			<div>
				<Button variant="secondary" size="sm" onclick={() => goto('/architectures')}>
					Back to list
				</Button>
			</div>
		</div>
	{:else}
		<ArchitectureDetailHeader
			heading={controller.heading}
			architectureId={current.id}
			isStarter={controller.isStarterArch}
			cloning={controller.cloning}
			onClone={() => controller.handleClone()}
		/>

		{#if controller.cloneError}
			<div class="error-banner" role="alert" data-testid="clone-starter-error">
				<strong>Could not clone starter.</strong>
				<span>{controller.cloneError}</span>
			</div>
		{/if}

		{#if controller.staleVersion}
			<StaleVersionBanner onReload={() => controller.handleReload()} />
		{/if}

		{#if controller.isStarterArch}
			<StarterBanner />
		{/if}

		{#key current.id}
			<ArchitectureMetaPanel
				architecture={current}
				onUpdated={(next) => controller.handleUpdated(next, current.id)}
				onStaleVersion={(architectureId) => controller.handleStaleVersion(architectureId)}
			/>
		{/key}

		<ArchitectureTabs
			active={controller.activeTab}
			onChange={(tab) => (controller.activeTab = tab)}
		/>

		{#if controller.workflowGuidance}
			<WorkflowGuidance
				guidance={controller.workflowGuidance}
				architectureId={current.id}
				activeTab={controller.activeTab}
				onNext={(next) => controller.handleWorkflowNext(next)}
				onOpenTab={(tab) => controller.handleWorkflowOpen(tab)}
			/>
		{/if}

		<FindingContextBar
			context={controller.linkedFinding}
			schemaText={controller.schemaEvidenceText}
			selectedNodeId={controller.selectedNodeId}
			onOpenTab={(tab) => controller.handleWorkflowOpen(tab)}
			onClear={() => controller.clearFindingContext()}
		/>

		{#if controller.activeTab === 'overview'}
			<ArchitectureOverviewPanel
				canvasEnabled={controller.canvasEnabled}
				archived={current.status === 'archived'}
				canvasDirty={controller.canvasDirty}
				validating={controller.validating}
				canvasSaving={controller.canvasSaving}
				findings={controller.validationResult?.findings ?? []}
				onValidate={() => controller.handleRevalidate()}
				onSave={() => controller.handleCanvasSave()}
				onCanvasChange={() => controller.handleCanvasChange()}
			/>
		{:else if controller.activeTab === 'yaml'}
			<div id="tab-panel-yaml" role="tabpanel" aria-labelledby="tab-yaml">
				<YamlSidePanel
					yaml={controller.yamlContent}
					loading={controller.yamlLoading}
					emptyReason={controller.yamlEmptyReason}
					onGenerate={() => controller.handleGenerateYaml()}
					onValidate={(yaml) => controller.handleYamlValidate(yaml)}
					onSave={(yaml) => controller.handleYamlSave(yaml)}
					onSelectFinding={(finding) => controller.handleSelectFinding(finding)}
					schemaEvidence={controller.schemaEvidence}
					editor={controller.yamlEditor}
				/>
			</div>
		{:else if controller.activeTab === 'validation'}
			<div id="tab-panel-validation" role="tabpanel" aria-labelledby="tab-validation">
				<ValidationFindingsPanel
					result={controller.validationResult}
					loading={controller.validating}
					onRevalidate={() => controller.handleRevalidate()}
					onSelectFinding={(finding) => controller.handleSelectFinding(finding)}
					schemaEvidence={controller.schemaEvidence}
				/>
			</div>
		{:else if controller.activeTab === 'fleet'}
			<div id="tab-panel-fleet" role="tabpanel" aria-labelledby="tab-fleet">
				<FleetCheckPanel
					result={controller.fleetResult}
					loading={controller.fleetLoading}
					onRefresh={() => controller.handleFleetRefresh()}
					onSelectFinding={(finding) => controller.handleSelectFinding(finding)}
					schemaEvidence={controller.schemaEvidence}
				/>
			</div>
		{:else if controller.activeTab === 'plan'}
			<div id="tab-panel-plan" role="tabpanel" aria-labelledby="tab-plan">
				<PlanReviewPanel
					architecture={current}
					planResult={controller.planResult}
					loading={controller.planLoading}
					discarding={controller.planDiscarding}
					applying={controller.planApplying}
					applyError={controller.planApplyError}
					nowMs={controller.nowMs}
					onGenerate={(mode) => controller.handlePlanGenerate(mode)}
					onDiscard={(planId) => controller.handlePlanDiscard(planId)}
					onApply={(planId, mode, typedName, acknowledgedWarnings) =>
						controller.handlePlanApply(planId, mode, typedName, acknowledgedWarnings)}
				/>
			</div>
		{:else if controller.activeTab === 'drift'}
			<div id="tab-panel-drift" role="tabpanel" aria-labelledby="tab-drift">
				{#key current.id}
					<DriftReportPanel architectureId={current.id} />
				{/key}
			</div>
		{:else if controller.activeTab === 'netbox'}
			<div id="tab-panel-netbox" role="tabpanel" aria-labelledby="tab-netbox">
				{#key current.id}
					<NetboxPanel
						architecture={current}
						onStaleVersion={(architectureId) => controller.handleStaleVersion(architectureId)}
					/>
				{/key}
			</div>
		{/if}
	{/if}
</div>

<style>
	.page {
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
	}

	.error-banner {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		padding: 0.55rem 0.75rem;
		background: var(--status-failed-bg);
		border: 1px solid var(--status-failed-border);
		border-radius: var(--radius-xs);
		color: var(--status-failed-text);
		font-size: var(--chv-text-sm);
	}
</style>
