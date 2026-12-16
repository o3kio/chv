import { goto } from '$app/navigation';
import { isStarter, buildCloneNames } from '#lib/architectures/starter.ts';
import type { ArchitectureDetailModel } from '#lib/architectures/detail-model.ts';
import type { ArchitectureTab } from '#lib/components/architectures/detail/tabs.ts';
import { BFFError } from '#lib/bff/client.ts';
import type {
	Architecture,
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
import { architectureStore, StaleVersionError } from '#lib/stores/architecture-store.svelte.ts';
import { architectureDesignerCanvasEnabled } from '#lib/feature-flags.ts';
import { liveState } from '#lib/stores/live-state.svelte.ts';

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

	// YAML side panel state. We also lazy-load on first tab activation.
	yamlContent = $state<string | null>(null);
	yamlLoading = $state(false);
	yamlEmptyReason = $state<string | undefined>(undefined);

	// Starter clone state. `isStarterArch` is derived from the current row's
	// `name` + `owner_user_id` (the wire intentionally has no `labels`); see
	// `#lib/architectures/starter.ts`. `cloneError` surfaces inline next to the
	// button on failure rather than logging the user out or navigating away.
	cloning = $state(false);
	cloneError = $state<string | null>(null);

	constructor(private readonly getDetail: () => ArchitectureDetailModel) {
		$effect(() => {
			const detail = this.getDetail();
			if (detail.state === 'ready') {
				this.current = detail.architecture;
				this.staleVersion = false;
				// Seed the YAML panel from the loader payload so a freshly imported
				// topology shows its YAML without requiring a Generate click.
				this.yamlContent = detail.latestYaml;
				// Hydrate the canvas store from the persisted graph blob, but only
				// on architecture-id transitions — re-hydrating after every save
				// would clobber unsaved local edits.
				if (this.canvasEnabled && this.lastHydratedId !== detail.architecture.id) {
					this.lastHydratedId = detail.architecture.id;
					this.canvasDirty = false;
					architectureCanvasStore.load(parseGraphBlob(detail.designGraphJson));
				}
			} else {
				this.current = null;
			}
		});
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

	handleUpdated(next: Architecture) {
		this.current = next;
	}

	handleStaleVersion() {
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
		this.validating = true;
		try {
			this.validationResult = await architectureStore.validate(this.current.id);
		} catch {
			// mutateWithRefresh has already toasted the error.
		} finally {
			this.validating = false;
		}
	}

	async handleFleetRefresh() {
		if (!this.current || this.fleetLoading) return;
		this.fleetLoading = true;
		try {
			this.fleetResult = await architectureStore.checkFleet(this.current.id);
		} catch {
			// mutateWithRefresh has already toasted the error; keep prior
			// fleetResult so the user does not lose context on a transient
			// inventory failure.
		} finally {
			this.fleetLoading = false;
		}
	}

	async handlePlanGenerate(mode: PlanMode) {
		if (!this.current || this.planLoading) return;
		this.planLoading = true;
		try {
			this.planResult =
				mode === 'destroy'
					? await architectureStore.destroyPlan(this.current.id)
					: await architectureStore.plan(this.current.id);
		} catch {
			// mutateWithRefresh has already toasted the error; keep the previous
			// planResult so the operator does not lose context.
		} finally {
			this.planLoading = false;
		}
	}

	async handlePlanApply(
		planId: string,
		mode: PlanMode,
		typedName: string,
		acknowledgedWarnings: boolean
	) {
		if (!this.current || this.planApplying) return;
		this.planApplying = true;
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
		} catch {
			// mutateWithRefresh has already toasted the BFF error; staying on
			// this page lets the operator fix typed-name / warnings and retry.
		} finally {
			this.planApplying = false;
		}
	}

	async handlePlanDiscard(planId: string) {
		if (this.planDiscarding) return;
		this.planDiscarding = true;
		try {
			await architectureStore.discardPlan(planId);
			this.planResult = null;
		} catch {
			// mutateWithRefresh has already toasted the error.
		} finally {
			this.planDiscarding = false;
		}
	}

	async handleGenerateYaml() {
		if (!this.current || this.yamlLoading) return;
		this.yamlLoading = true;
		this.yamlEmptyReason = undefined;
		try {
			this.yamlContent = await architectureStore.generateYaml(this.current.id);
		} catch (err) {
			if (err instanceof BFFError && err.code === 'GRAPH_EMPTY') {
				this.yamlContent = null;
				this.yamlEmptyReason =
					'This topology has no graph yet — design the topology first (Phase 2 canvas) or import YAML.';
			} else {
				this.yamlEmptyReason =
					err instanceof Error ? err.message : 'Failed to generate YAML';
			}
		} finally {
			this.yamlLoading = false;
		}
	}

	async handleClone() {
		if (!this.current || this.cloning) return;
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
			await goto(`/architectures/${created.id}`);
		} catch (err) {
			this.cloneError = err instanceof Error ? err.message : 'Failed to clone starter';
		} finally {
			this.cloning = false;
		}
	}

	handleCanvasChange() {
		this.canvasDirty = true;
	}

	async handleCanvasSave() {
		if (!this.current || this.canvasSaving) return;
		this.canvasSaving = true;
		try {
			const updated = await architectureCanvasStore.persist(
				this.current.id,
				this.current.version_number
			);
			this.current = updated;
			this.canvasDirty = false;
			// Findings re-fetch so per-node badges reflect the freshly persisted
			// graph. handleRevalidate() already toasts on its own errors.
			await this.handleRevalidate();
		} catch (err) {
			if (err instanceof StaleVersionError) {
				this.staleVersion = true;
			}
			// Any other error has already been toasted by mutateWithRefresh.
		} finally {
			this.canvasSaving = false;
		}
	}
}
