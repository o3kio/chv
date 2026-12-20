import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn(), refreshAll: vi.fn() }));
vi.mock('$app/env/public', () => ({ PUBLIC_ARCHITECTURE_DESIGNER_CANVAS_DISABLED: '' }));
vi.mock('$app/env', () => ({ browser: false }));
vi.mock('#lib/api/client.ts', () => ({
	getStoredToken: vi.fn(() => 'test-token'),
	clearToken: vi.fn(),
	isLoggedIn: vi.fn(() => true)
}));
vi.mock('#lib/stores/live-state.svelte.ts', () => ({
	liveState: { invalidateAndRefresh: vi.fn() }
}));
vi.mock('#lib/stores/architecture-store.svelte.ts', () => ({
	architectureStore: {
		validate: vi.fn(),
		create: vi.fn(),
		plan: vi.fn(),
		destroyPlan: vi.fn(),
		discardPlan: vi.fn(),
		checkFleet: vi.fn(),
		generateYaml: vi.fn(),
		importYaml: vi.fn(),
		validateYaml: vi.fn()
	},
	StaleVersionError: class StaleVersionError extends Error {}
}));
vi.mock('#lib/stores/architecture-runs-store.svelte.ts', () => ({
	architectureRunsStore: { applyAndNavigate: vi.fn() }
}));
vi.mock('#lib/stores/architecture-drift-store.svelte.ts', () => ({
	architectureDriftStore: { report: null, state: { lastArchitectureId: null } }
}));

import DetailControllerHarness from '../../../tests/support/DetailControllerHarness.svelte';
import { architectureCanvasStore } from '#lib/stores/architecture-canvas-store.svelte.ts';
import type { ArchitectureDetailController } from './detail-controller.svelte.ts';
import type { ArchitectureDetailModel } from './detail-model.ts';
import type {
	Architecture,
	FleetCheckResult,
	PlanResult,
	ValidationResult
} from '#lib/bff/architectures.ts';

function arch(id: string, overrides: Partial<Architecture> = {}): Architecture {
	return {
		id,
		name: `name-${id}`,
		display_name: null,
		description: null,
		environment: 'development',
		status: 'draft',
		owner_user_id: null,
		last_validation_status: null,
		last_fleet_check_status: null,
		version_number: 1,
		created_at: '2026-01-01T00:00:00Z',
		updated_at: '2026-01-01T00:00:00Z',
		archived_at: null,
		...overrides
	};
}

function graphNode(id: string, kind: string, name: string) {
	return {
		id,
		type: kind,
		position: { x: 0, y: 0 },
		data: { kind, name }
	};
}

function readyDetail(
	id: string,
	opts: {
		architecture?: Partial<Architecture>;
		latestYaml?: string | null;
		nodeName?: string;
	} = {}
): ArchitectureDetailModel {
	const nodeName = opts.nodeName ?? `${id}-node`;
	return {
		state: 'ready',
		architecture: arch(id, opts.architecture),
		latestYaml: opts.latestYaml ?? `kind: CHVArchitecture\n# ${id}\n`,
		designGraphJson: JSON.stringify({
			version: '1.0',
			nodes: [graphNode(`node-instance-${nodeName}`, 'instance', nodeName)],
			edges: []
		})
	};
}

const INVALID_VALIDATION: ValidationResult = {
	status: 'invalid',
	summary: { errors: 1, warnings: 0, info: 0 },
	findings: [
		{
			severity: 'error',
			code: 'INVALID_CIDR',
			message: 'bad cidr',
			path: 'networks[0].cidr',
			resource_ref: 'networks/lan',
			blocking: true,
			suggestion: null
		}
	]
};

const FLEET: FleetCheckResult = {
	status: 'valid',
	inventory_snapshot_id: 'snap-1',
	checked_at: '2026-01-01T00:00:00Z',
	findings: []
};

const PLAN: PlanResult = {
	plan_id: 'plan-1',
	architecture_id: 'arch-1',
	architecture_version: 1,
	architecture_version_id: 'ver-1',
	status: 'ready_to_apply',
	mode: 'apply',
	summary: { create: 1, update: 0, delete: 0, replace: 0, no_op: 0, warnings: 0 },
	changes: [
		{
			action: 'create',
			resource_type: 'instance',
			resource_name: 'web',
			resource_ref: 'instance/web',
			description: 'Create instance web',
			risk: 'low',
			requires_confirmation: false
		}
	],
	warnings: [],
	expires_at: new Date(Date.now() + 15 * 60 * 1000).toISOString(),
	created_at: new Date().toISOString()
};

describe('ArchitectureDetailController architecture-id transitions', () => {
	afterEach(() => {
		cleanup();
		architectureCanvasStore.load(null);
		vi.clearAllMocks();
	});

	it('resets all controller-local state when the route architecture id changes', async () => {
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const first = readyDetail('arch-1', { nodeName: 'old' });
		const { rerender, getByTestId } = render(DetailControllerHarness, {
			props: { detail: first, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-1'));

		controller.activeTab = 'yaml';
		controller.yamlEditor.open('kind: CHVArchitecture\n# old\n');
		controller.yamlEditor.setDraft('kind: CHVArchitecture\n# unsaved old draft\n');
		await controller.yamlEditor.run('validate', vi.fn().mockResolvedValue(INVALID_VALIDATION));
		controller.validationResult = INVALID_VALIDATION;
		controller.fleetResult = FLEET;
		controller.planResult = PLAN;
		controller.linkedFinding = {
			path: 'instances[0].memory_mb',
			resourceRef: 'instances/old',
			sourceTab: 'yaml',
			code: 'INSUFFICIENT_MEMORY'
		};
		controller.staleVersion = true;
		controller.cloneError = 'old clone error';
		controller.canvasDirty = true;
		architectureCanvasStore.selectedNodeId = 'node-instance-old';

		expect(controller.yamlEditor.editing).toBe(true);
		expect(controller.yamlEditor.draft).toContain('unsaved old draft');
		expect(controller.yamlEditor.result).toEqual(INVALID_VALIDATION);
		expect(controller.workflowGuidance?.steps.find((s) => s.id === 'review')?.state).toBe(
			'current'
		);

		const second = readyDetail('arch-2', {
			nodeName: 'new',
			latestYaml: 'kind: CHVArchitecture\n# arch-2\n'
		});
		await rerender({ detail: second, onReady });
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-2'));
		await tick();

		expect(controller.current?.id).toBe('arch-2');
		expect(controller.activeTab).toBe('overview');
		expect(controller.yamlEditor.editing).toBe(false);
		expect(controller.yamlEditor.draft).toBe('');
		expect(controller.yamlEditor.result).toBeNull();
		expect(controller.yamlEditor.pending).toBeNull();
		expect(controller.yamlEditor.error).toBeNull();
		expect(controller.validationResult).toBeNull();
		expect(controller.validating).toBe(false);
		expect(controller.fleetResult).toBeNull();
		expect(controller.fleetLoading).toBe(false);
		expect(controller.planResult).toBeNull();
		expect(controller.planLoading).toBe(false);
		expect(controller.planApplying).toBe(false);
		expect(controller.planDiscarding).toBe(false);
		expect(controller.planApplyError).toBeNull();
		expect(controller.linkedFinding).toBeNull();
		expect(controller.staleVersion).toBe(false);
		expect(controller.cloneError).toBeNull();
		expect(controller.canvasDirty).toBe(false);
		expect(architectureCanvasStore.selectedNodeId).toBeNull();
		expect(architectureCanvasStore.nodes.map((n) => n.id)).toEqual(['node-instance-new']);
		expect(controller.workflowGuidance?.next.stepId).toBe('validate');
		expect(controller.workflowGuidance?.summary).not.toMatch(/plan is current/i);
	});

	it('does not reset local state on ordinary same-id refresh/poll', async () => {
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const first = readyDetail('arch-1', { nodeName: 'old' });
		const { rerender, getByTestId } = render(DetailControllerHarness, {
			props: { detail: first, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-1'));

		controller.activeTab = 'plan';
		controller.yamlEditor.open('kind: CHVArchitecture\n# old\n');
		controller.yamlEditor.setDraft('kind: CHVArchitecture\n# keep me\n');
		await controller.yamlEditor.run('validate', vi.fn().mockResolvedValue(INVALID_VALIDATION));
		controller.validationResult = INVALID_VALIDATION;
		controller.fleetResult = FLEET;
		controller.planResult = PLAN;
		controller.linkedFinding = {
			path: 'instances[0].memory_mb',
			resourceRef: 'instances/old',
			sourceTab: 'plan',
			code: 'INSUFFICIENT_MEMORY'
		};
		controller.staleVersion = true;
		controller.canvasDirty = true;
		architectureCanvasStore.selectedNodeId = 'node-instance-old';

		const refreshed = readyDetail('arch-1', {
			architecture: { display_name: 'Renamed same id' },
			nodeName: 'server-refreshed',
			latestYaml: 'kind: CHVArchitecture\n# refreshed\n'
		});
		await rerender({ detail: refreshed, onReady });
		await tick();

		expect(controller.current?.display_name).toBe('Renamed same id');
		expect(controller.activeTab).toBe('plan');
		expect(controller.yamlEditor.editing).toBe(true);
		expect(controller.yamlEditor.draft).toBe('kind: CHVArchitecture\n# keep me\n');
		expect(controller.yamlEditor.result).toEqual(INVALID_VALIDATION);
		expect(controller.validationResult).toEqual(INVALID_VALIDATION);
		expect(controller.fleetResult).toEqual(FLEET);
		expect(controller.planResult).toEqual(PLAN);
		expect(controller.linkedFinding).toEqual({
			path: 'instances[0].memory_mb',
			resourceRef: 'instances/old',
			sourceTab: 'plan',
			code: 'INSUFFICIENT_MEMORY'
		});
		expect(controller.staleVersion).toBe(true);
		expect(controller.canvasDirty).toBe(true);
		expect(architectureCanvasStore.selectedNodeId).toBe('node-instance-old');
		expect(architectureCanvasStore.nodes.map((n) => n.id)).toEqual(['node-instance-old']);
	});
});
