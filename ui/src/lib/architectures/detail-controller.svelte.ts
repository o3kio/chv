import { goto } from '$app/navigation';
import { isStarter, buildCloneNames } from '#lib/architectures/starter.ts';
import type { ArchitectureDetailModel } from '#lib/architectures/detail-model.ts';
import {
	deriveSchemaEvidence,
	formatSchemaEvidence,
	type SchemaEvidence
} from '#lib/architectures/finding-diagnosis.ts';
import {
	deriveWorkflowGuidance,
	findNodeForFindingPath,
	findNodeForResourceRef,
	type WorkflowGuidance,
	type WorkflowNextAction
} from '#lib/architectures/workflow.ts';
import type { ArchitectureTab } from '#lib/components/architectures/detail/tabs.ts';
import { BFFError } from '#lib/bff/client.ts';
import type {
	Architecture,
	DriftStatus,
	Finding,
	FleetCheckResult,
	PlanMode,
	PlanResult,
	ValidationResult
} from '#lib/bff/architectures.ts';
import {
	architectureCanvasStore,
	type GraphPayload
} from '#lib/stores/architecture-canvas-store.svelte.ts';
import { architectureRunsStore } from '#lib/stores/architecture-runs-store.svelte.ts';
import { architectureDriftStore } from '#lib/stores/architecture-drift-store.svelte.ts';
import { architectureNetboxStore } from '#lib/stores/architecture-netbox-store.svelte.ts';
import {
	isSessionTerminatingReset,
	registerSessionResetListener
} from '#lib/stores/session-reset.ts';
import { architectureStore, StaleVersionError } from '#lib/stores/architecture-store.svelte.ts';
import { YamlEditorState } from '#lib/architectures/yaml-editor-state.svelte.ts';
import { architectureDesignerCanvasEnabled } from '#lib/feature-flags.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';

export interface LinkedFindingContext {
	path: string;
	resourceRef: string | null;
	sourceTab: ArchitectureTab;
	code?: string | null;
	message?: string | null;
}

function parseGraphBlob(blob: string | null): GraphPayload | null {
	if (!blob) return null;
	try {
		const parsed = JSON.parse(blob);
		if (parsed && typeof parsed === 'object' && parsed.version === '1.0') {
			return parsed as GraphPayload;
		}
	} catch {
		// fall through — malformed blob loads as empty graph
	}
	return null;
}

/**
 * Runes-based state/controller for the architecture detail page.
 *
 * The page used to carry every tab's state and every action in its
 * `<script>` block, which pushed the `.svelte` file past the 300-line
 * guard. The state lives here so the extracted view components stay
 * focused while preserving the original lifecycle: tab state survives
 * tab switches, canvas hydration happens only on architecture-id
 * transitions, and all mutations still flow through the stores'
 * `mutateWithRefresh` paths.
 */
export class ArchitectureDetailController {
	current = $state<Architecture | null>(null);
	staleVersion = $state(false);
	/** Shared reactive clock so plan TTL gating and workflow guidance update live. */
	nowMs = $state(Date.now());

	// Canvas wiring (Phase 2). The flag defaults ON as of Phase 4 — set
	// PUBLIC_ARCHITECTURE_DESIGNER_CANVAS_DISABLED=1 only as an emergency opt-out.
	readonly canvasEnabled = architectureDesignerCanvasEnabled();
	canvasDirty = $state(false);
	canvasSaving = $state(false);
	lastHydratedId = $state<string | null>(null);

	activeTab = $state<ArchitectureTab>('overview');

	// Validation panel state. Findings are NOT persisted server-side; we keep
	// the latest result locally and re-fetch when the user clicks Re-validate
	// or re-enters the tab from a fresh load.
	validationResult = $state<ValidationResult | null>(null);
	validating = $state(false);

	// Fleet-check panel state. Same lifecycle as validation: not persisted, so
	// re-running the check on tab activation gives the operator a fresh
	// snapshot. The architecture row's `last_fleet_check_status` is what
	// persists across reloads (refreshed via mutateWithRefresh).
	fleetResult = $state<FleetCheckResult | null>(null);
	fleetLoading = $state(false);

	// Plan-review state (Phase 4). Plans are persisted server-side with a 15
	// minute TTL but we don't auto-fetch here — the operator clicks Generate to
	// produce one. State stays local so the tab is always interactive even on
	// a freshly loaded page.
	planResult = $state<PlanResult | null>(null);
	planLoading = $state(false);
	planDiscarding = $state(false);
	planApplying = $state(false);
	planApplyError = $state<string | null>(null);

	// Linked finding context survives tab switches and YAML edits while the
	// canvas selection stays in the shared canvas store.
	linkedFinding = $state<LinkedFindingContext | null>(null);

	// YAML side panel state. We also lazy-load on first tab activation.
	yamlContent = $state<string | null>(null);
	yamlLoading = $state(false);
	yamlEmptyReason = $state<string | undefined>(undefined);
	// Editor draft/diagnostics live on the controller so canvas navigation
	// never discards unsaved YAML edits or the last validation result.
	readonly yamlEditor = new YamlEditorState();

	// Starter clone state. `isStarterArch` is derived from the current row's
	// `name` + `owner_user_id` (the wire intentionally has no `labels`); see
	// `#lib/architectures/starter.ts`. `cloneError` surfaces inline next to the
	// button on failure rather than logging the user out or navigating away.
	cloning = $state(false);
	cloneError = $state<string | null>(null);
	private lastArchitectureId: string | null = null;
	private generation = 0;

	constructor(private readonly getDetail: () => ArchitectureDetailModel) {
		$effect(() => {
			const interval = setInterval(() => {
				this.nowMs = Date.now();
			}, 1000);
			return () => clearInterval(interval);
		});
		$effect(() =>
			registerSessionResetListener((options) => {
				// A per-action 403 is not a logout: keep the mounted detail page,
				// drafts, and architecture stores intact so the action can surface
				// its inline/toast error. Only a terminating reset tears them down.
				if (isSessionTerminatingReset(options)) this.resetForSession();
			})
		);
		$effect(() => {
			const detail = this.getDetail();
			if (detail.state === 'ready') {
				// Reset/key all local controller state on architecture-id transitions.
				// A clone navigates between ids on the same route, which reuses this
				// controller instance; stale drafts/plans must not leak across ids.
				if (this.lastArchitectureId !== detail.architecture.id) {
					this.resetForArchitecture(detail);
					return;
				}
				// Ordinary same-id refresh/poll keeps local drafts and results.
				this.current = detail.architecture;
				this.yamlContent = detail.latestYaml;
			} else {
				this.current = null;
			}
		});
	}

	private resetForArchitecture(
		detail: Extract<ArchitectureDetailModel, { state: 'ready' }>
	) {
		this.generation += 1;
		this.lastArchitectureId = detail.architecture.id;
		this.current = detail.architecture;
		this.staleVersion = false;
		this.activeTab = 'overview';
		this.validationResult = null;
		this.validating = false;
		this.fleetResult = null;
		this.fleetLoading = false;
		this.planResult = null;
		this.planLoading = false;
		this.planDiscarding = false;
		this.planApplying = false;
		this.planApplyError = null;
		this.linkedFinding = null;
		this.yamlEditor.reset();
		this.yamlContent = detail.latestYaml;
		this.yamlLoading = false;
		this.yamlEmptyReason = undefined;
		this.canvasDirty = false;
		this.canvasSaving = false;
		this.cloneError = null;
		this.cloning = false;
		// Architecture-scoped singleton stores must not leak A's config/runs or
		// drift report into B when the route reuses this controller.
		architectureNetboxStore.reset();
		architectureDriftStore.reset();
		architectureRunsStore.reset();
		// Hydrate/reset the canvas only on architecture-id transitions so
		// same-id refresh/poll never clobbers selection or unsaved edits.
		this.lastHydratedId = detail.architecture.id;
		architectureCanvasStore.load(
			this.canvasEnabled ? parseGraphBlob(detail.designGraphJson) : null
		);
	}

	private resetForSession() {
		this.generation += 1;
		this.lastArchitectureId = null;
		this.current = null;
		this.staleVersion = false;
		this.activeTab = 'overview';
		this.validationResult = null;
		this.validating = false;
		this.fleetResult = null;
		this.fleetLoading = false;
		this.planResult = null;
		this.planLoading = false;
		this.planDiscarding = false;
		this.planApplying = false;
		this.planApplyError = null;
		this.linkedFinding = null;
		this.yamlEditor.reset();
		this.yamlContent = null;
		this.yamlLoading = false;
		this.yamlEmptyReason = undefined;
		this.canvasDirty = false;
		this.canvasSaving = false;
		this.lastHydratedId = null;
		this.cloneError = null;
		this.cloning = false;
		architectureCanvasStore.reset();
		architectureNetboxStore.reset();
		architectureDriftStore.reset();
		architectureRunsStore.reset();
	}

	get detail(): ArchitectureDetailModel {
		return this.getDetail();
	}

	get heading(): string {
		return this.current ? (this.current.display_name ?? this.current.name) : '';
	}

	get isStarterArch(): boolean {
		return this.current ? isStarter(this.current) : false;
	}

	get schemaEvidence(): SchemaEvidence {
		const yaml =
			this.yamlContent ??
			(this.detail.state === 'ready' ? this.detail.latestYaml : null);
		return deriveSchemaEvidence(yaml, this.current?.version_number);
	}

	get schemaEvidenceText(): string {
		return formatSchemaEvidence(this.schemaEvidence);
	}

	get selectedNodeId(): string | null {
		return architectureCanvasStore.selectedNodeId;
	}

	get selectedNodeLabel(): string | null {
		const id = architectureCanvasStore.selectedNodeId;
		if (!id) return null;
		const node = architectureCanvasStore.nodes.find((n) => n.id === id);
		if (!node) return id;
		const name = typeof node.data.name === 'string' ? node.data.name : '';
		return name ? `${node.data.kind}/${name} (${id})` : id;
	}

	get driftStatus(): DriftStatus {
		if (!this.current) return 'unknown';
		const report = architectureDriftStore.report;
		if (report && architectureDriftStore.state.lastArchitectureId === this.current.id) {
			return report.status;
		}
		return this.current.status === 'drifted' ? 'drifted' : 'unknown';
	}

	get workflowGuidance(): WorkflowGuidance | null {
		if (!this.current) return null;
		return deriveWorkflowGuidance({
			architecture: this.current,
			validationResult: this.validationResult,
			fleetResult: this.fleetResult,
			planResult: this.planResult,
			driftStatus: this.driftStatus,
			canvasEnabled: this.canvasEnabled,
			nowMs: this.nowMs
		});
	}

	async handleWorkflowNext(next: WorkflowNextAction) {
		if (next.href) {
			await goto(next.href);
			return;
		}
		this.activeTab = next.tab;
		if (next.action === 'validate') {
			await this.handleRevalidate();
		} else if (next.action === 'fleet') {
			await this.handleFleetRefresh();
		} else if (next.action === 'plan') {
			this.planApplyError = null;
			await this.handlePlanGenerate('apply');
		}
	}

	handleWorkflowOpen(tab: ArchitectureTab) {
		this.activeTab = tab;
	}

	handleSelectResource(resourceRef: string) {
		this.handleFindingContext('', resourceRef, null, null);
	}

	handleSelectField(path: string, resourceRef: string | null) {
		this.handleFindingContext(path, resourceRef, null, null);
	}

	handleSelectFinding(finding: Finding) {
		this.handleFindingContext(
			finding.path,
			finding.resource_ref,
			finding.code,
			finding.message
		);
	}

	handleFindingContext(
		path: string,
		resourceRef: string | null,
		code: string | null,
		message: string | null
	) {
		this.linkedFinding = {
			path,
			resourceRef,
			sourceTab: this.activeTab,
			code,
			message
		};
		const node =
			findNodeForResourceRef(architectureCanvasStore.nodes, resourceRef) ??
			findNodeForFindingPath(architectureCanvasStore.nodes, path);
		if (node) {
			architectureCanvasStore.selectedNodeId = node.id;
			if (this.canvasEnabled && this.current?.status !== 'archived') {
				this.activeTab = 'overview';
			}
		}
	}

	clearFindingContext() {
		this.linkedFinding = null;
	}

	async handleYamlValidate(yaml: string): Promise<ValidationResult> {
		return architectureStore.validateYaml(yaml);
	}

	async handleYamlSave(yaml: string): Promise<ValidationResult> {
		if (!this.current) {
			throw new Error('No architecture loaded');
		}
		const id = this.current.id;
		const gen = this.generation;
		try {
			const result = await architectureStore.importYaml(id, yaml);
			if (gen === this.generation && this.current?.id === id) {
				this.yamlContent = yaml;
				this.yamlEmptyReason = undefined;
				this.validationResult = result;
			}
			return result;
		} catch (err) {
			if (
				gen === this.generation &&
				(err instanceof StaleVersionError ||
					(err instanceof BFFError && err.status === 409))
			) {
				this.staleVersion = true;
			}
			throw err;
		}
	}

	handleUpdated(next: Architecture, expectedId?: string) {
		if (!this.current) return;
		if (expectedId !== undefined && expectedId !== this.current.id) return;
		if (next.id !== this.current.id) return;
		this.current = next;
	}

	handleStaleVersion(expectedId?: string) {
		if (expectedId !== undefined && expectedId !== this.current?.id) return;
		this.staleVersion = true;
	}

	async handleReload() {
		this.staleVersion = false;
		await liveState.invalidateAndRefresh({
			patterns: ['architectures:'],
			detailId: this.current?.id
		});
	}

	async handleRevalidate() {
		if (!this.current || this.validating) return;
		const id = this.current.id;
		const gen = this.generation;
		this.validating = true;
		try {
			const result = await architectureStore.validate(id);
			if (gen === this.generation && this.current?.id === id) {
				this.validationResult = result;
			}
		} catch {
			// mutateWithRefresh has already toasted the error.
		} finally {
			if (gen === this.generation) this.validating = false;
		}
	}

	async handleFleetRefresh() {
		if (!this.current || this.fleetLoading) return;
		const id = this.current.id;
		const gen = this.generation;
		this.fleetLoading = true;
		try {
			const result = await architectureStore.checkFleet(id);
			if (gen === this.generation && this.current?.id === id) {
				this.fleetResult = result;
			}
		} catch {
			// mutateWithRefresh has already toasted the error; keep prior
			// fleetResult so the user does not lose context on a transient
			// inventory failure.
		} finally {
			if (gen === this.generation) this.fleetLoading = false;
		}
	}

	async handlePlanGenerate(mode: PlanMode) {
		if (!this.current || this.planLoading) return;
		const id = this.current.id;
		const gen = this.generation;
		this.planLoading = true;
		this.planApplyError = null;
		try {
			const result =
				mode === 'destroy'
					? await architectureStore.destroyPlan(id)
					: await architectureStore.plan(id);
			if (gen === this.generation && this.current?.id === id) {
				this.planResult = result;
			}
		} catch {
			// mutateWithRefresh has already toasted the error; keep the previous
			// planResult so the operator does not lose context.
		} finally {
			if (gen === this.generation) this.planLoading = false;
		}
	}

	async handlePlanApply(
		planId: string,
		mode: PlanMode,
		typedName: string,
		acknowledgedWarnings: boolean
	): Promise<boolean> {
		if (!this.current || this.planApplying) return false;
		const planArchitectureId = this.planResult?.architecture_id;
		if (
			typeof planArchitectureId === 'string' &&
			planArchitectureId.trim() &&
			planArchitectureId !== this.current.id
		) {
			this.planApplyError =
				'Plan belongs to another architecture; generate a new plan before applying.';
			return false;
		}
		const gen = this.generation;
		this.planApplying = true;
		this.planApplyError = null;
		try {
			const confirmation = typedName ? { typed_name: typedName } : {};
			await architectureRunsStore.applyAndNavigate(
				this.current.id,
				planId,
				confirmation,
				acknowledgedWarnings,
				mode
			);
			// applyAndNavigate already issued goto(); planResult intentionally
			// stays so a back-navigation lands on the prior state.
			return true;
		} catch (err) {
			if (gen === this.generation) {
				this.planApplyError =
					err instanceof Error ? err.message : 'Apply was rejected by the server';
				if (err instanceof BFFError && err.code === 'PLAN_EXPIRED' && this.planResult) {
					this.planResult = { ...this.planResult, status: 'expired' };
				}
			}
			return false;
		} finally {
			if (gen === this.generation) this.planApplying = false;
		}
	}

	async handlePlanDiscard(planId: string) {
		if (this.planDiscarding) return;
		const gen = this.generation;
		this.planDiscarding = true;
		this.planApplyError = null;
		try {
			await architectureStore.discardPlan(planId);
			if (gen === this.generation) this.planResult = null;
		} catch {
			// mutateWithRefresh has already toasted the error.
		} finally {
			if (gen === this.generation) this.planDiscarding = false;
		}
	}

	async handleGenerateYaml() {
		if (!this.current || this.yamlLoading) return;
		const id = this.current.id;
		const gen = this.generation;
		this.yamlLoading = true;
		this.yamlEmptyReason = undefined;
		try {
			const yaml = await architectureStore.generateYaml(id);
			if (gen === this.generation && this.current?.id === id) {
				this.yamlContent = yaml;
			}
		} catch (err) {
			if (gen !== this.generation) return;
			if (err instanceof BFFError && err.code === 'GRAPH_EMPTY') {
				this.yamlContent = null;
				this.yamlEmptyReason =
					'This topology has no graph yet — design the topology first (Phase 2 canvas) or import YAML.';
			} else {
				this.yamlEmptyReason =
					err instanceof Error ? err.message : 'Failed to generate YAML';
			}
		} finally {
			if (gen === this.generation) this.yamlLoading = false;
		}
	}

	async handleClone() {
		if (!this.current || this.cloning) return;
		const sourceId = this.current.id;
		const gen = this.generation;
		this.cloning = true;
		this.cloneError = null;
		try {
			// Short id keeps the cloned slug tidy; the full UUID would dominate
			// dashboard card titles. Collisions on the 8-char fragment are
			// negligible for per-user manual clone flows.
			const shortId = crypto.randomUUID().slice(0, 8);
			const { name, display_name } = buildCloneNames(this.current, shortId);
			// BFF createArchitecture accepts `design_graph_json` and `latest_yaml`
			// directly (see CreateArchitectureRequest), so a deep clone is a
			// single round-trip — no follow-up updateArchitecture needed.
			const detail = this.getDetail();
			const designGraphJson = detail.state === 'ready' ? detail.designGraphJson : null;
			const latestYaml = detail.state === 'ready' ? detail.latestYaml : null;
			const created = await architectureStore.create({
				name,
				display_name,
				description: this.current.description ?? null,
				environment: this.current.environment ?? null,
				design_graph_json: designGraphJson,
				latest_yaml: latestYaml
			});
			// A late clone success must not navigate a logged-out/new session or
			// a different architecture to the previous architecture's clone.
			if (gen !== this.generation || this.current?.id !== sourceId) return;
			await goto(`/architectures/${created.id}`);
		} catch (err) {
			if (gen === this.generation && this.current?.id === sourceId) {
				this.cloneError = err instanceof Error ? err.message : 'Failed to clone starter';
			}
		} finally {
			if (gen === this.generation && this.current?.id === sourceId) this.cloning = false;
		}
	}

	handleCanvasChange() {
		this.canvasDirty = true;
	}

	async handleCanvasSave() {
		if (!this.current || this.canvasSaving) return;
		const id = this.current.id;
		const version = this.current.version_number;
		const gen = this.generation;
		this.canvasSaving = true;
		try {
			const updated = await architectureCanvasStore.persist(id, version);
			if (gen !== this.generation || this.current?.id !== id) return;
			this.current = updated;
			this.canvasDirty = false;
			// Findings re-fetch so per-node badges reflect the freshly persisted
			// graph. handleRevalidate() already toasts on its own errors.
			await this.handleRevalidate();
		} catch (err) {
			if (gen !== this.generation || this.current?.id !== id) return;
			if (err instanceof StaleVersionError) {
				this.staleVersion = true;
			}
			// Any other error has already been toasted by mutateWithRefresh.
		} finally {
			if (gen === this.generation && this.current?.id === id) {
				this.canvasSaving = false;
			}
		}
	}
}
