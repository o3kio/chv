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
		update: vi.fn(),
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
	architectureRunsStore: { applyAndNavigate: vi.fn(), reset: vi.fn() }
}));
vi.mock('#lib/stores/architecture-drift-store.svelte.ts', () => ({
	architectureDriftStore: {
		report: null,
		state: { lastArchitectureId: null },
		reset: vi.fn()
	}
}));
vi.mock('#lib/stores/architecture-netbox-store.svelte.ts', () => ({
	architectureNetboxStore: { reset: vi.fn() }
}));

import { goto } from '$app/navigation';
import DetailControllerHarness from '../../../tests/support/DetailControllerHarness.svelte';
import { architectureCanvasStore } from '#lib/stores/architecture-canvas-store.svelte.ts';
import { architectureDriftStore } from '#lib/stores/architecture-drift-store.svelte.ts';
import { architectureNetboxStore } from '#lib/stores/architecture-netbox-store.svelte.ts';
import { architectureRunsStore } from '#lib/stores/architecture-runs-store.svelte.ts';
import { notifySessionReset } from '#lib/stores/session-reset.ts';
import {
	architectureStore,
	StaleVersionError
} from '#lib/stores/architecture-store.svelte.ts';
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
		vi.mocked(architectureNetboxStore.reset).mockClear();
		vi.mocked(architectureDriftStore.reset).mockClear();
		vi.mocked(architectureRunsStore.reset).mockClear();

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
		expect(architectureNetboxStore.reset).toHaveBeenCalledTimes(1);
		expect(architectureDriftStore.reset).toHaveBeenCalledTimes(1);
		expect(architectureRunsStore.reset).toHaveBeenCalledTimes(1);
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

	it('discards a deferred canvas save from A after transitioning to B and keeps B state', async () => {
		const updateMock = vi.mocked(architectureStore.update);
		const validateMock = vi.mocked(architectureStore.validate);
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const first = readyDetail('arch-1', {
			nodeName: 'a-node',
			architecture: { version_number: 2 }
		});
		const { rerender, getByTestId } = render(DetailControllerHarness, {
			props: { detail: first, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-1'));

		architectureCanvasStore.addNode('host', { x: 1, y: 2 }, 'a-dirty');
		controller.handleCanvasChange();
		let resolveUpdate!: (value: Architecture) => void;
		updateMock.mockReturnValueOnce(
			new Promise<Architecture>((resolve) => {
				resolveUpdate = resolve;
			})
		);
		const pendingSave = controller.handleCanvasSave();
		expect(controller.canvasSaving).toBe(true);
		expect(updateMock).toHaveBeenCalledTimes(1);
		expect(updateMock.mock.calls[0][0]).toBe('arch-1');
		expect(updateMock.mock.calls[0][1]).toBe(2);
		const firstPayload = updateMock.mock.calls[0][2] as { design_graph_json: string };
		expect(JSON.parse(firstPayload.design_graph_json).nodes.map((n: { id: string }) => n.id)).toContain(
			'node-host-a-dirty'
		);

		const second = readyDetail('arch-2', {
			nodeName: 'b-node',
			architecture: { version_number: 4 },
			latestYaml: 'kind: CHVArchitecture\n# arch-2\n'
		});
		await rerender({ detail: second, onReady });
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-2'));
		await tick();

		// Build distinct B dirty/context state that A's late response must not touch.
		architectureCanvasStore.addNode('instance', { x: 3, y: 4 }, 'b-dirty');
		controller.handleCanvasChange();
		controller.staleVersion = true;
		controller.validationResult = INVALID_VALIDATION;
		controller.linkedFinding = {
			path: 'instances[0].memory_mb',
			resourceRef: 'instances/b',
			sourceTab: 'overview',
			code: 'B_CODE'
		};
		validateMock.mockClear();

		resolveUpdate(arch('arch-1', { version_number: 3, display_name: 'A stale' }));
		await pendingSave;
		await tick();

		expect(controller.current?.id).toBe('arch-2');
		expect(controller.current?.display_name).not.toBe('A stale');
		expect(controller.canvasDirty).toBe(true);
		expect(controller.canvasSaving).toBe(false);
		expect(controller.staleVersion).toBe(true);
		expect(controller.validationResult).toEqual(INVALID_VALIDATION);
		expect(controller.linkedFinding).toMatchObject({
			resourceRef: 'instances/b',
			code: 'B_CODE'
		});
		expect(architectureCanvasStore.dirty).toBe(true);
		expect(architectureCanvasStore.nodes.map((n) => n.id)).toContain('node-instance-b-dirty');
		expect(architectureCanvasStore.nodes.map((n) => n.id)).not.toContain('node-host-a-dirty');
		expect(validateMock).not.toHaveBeenCalled();

		// A subsequent save must target B with B's graph, never overwrite A.
		updateMock.mockResolvedValueOnce(
			arch('arch-2', { version_number: 5, display_name: 'B saved' })
		);
		validateMock.mockResolvedValueOnce(INVALID_VALIDATION);
		await controller.handleCanvasSave();

		expect(updateMock).toHaveBeenCalledTimes(2);
		expect(updateMock.mock.calls[1][0]).toBe('arch-2');
		expect(updateMock.mock.calls[1][1]).toBe(4);
		const secondPayload = updateMock.mock.calls[1][2] as { design_graph_json: string };
		const secondGraph = JSON.parse(secondPayload.design_graph_json) as {
			nodes: Array<{ id: string }>;
		};
		expect(secondGraph.nodes.map((n) => n.id)).toContain('node-instance-b-dirty');
		expect(secondGraph.nodes.map((n) => n.id)).not.toContain('node-host-a-dirty');
		expect(controller.current?.id).toBe('arch-2');
		expect(controller.current?.display_name).toBe('B saved');
		expect(controller.canvasDirty).toBe(false);
		expect(architectureCanvasStore.dirty).toBe(false);
		expect(validateMock).toHaveBeenCalledWith('arch-2');
	});

	it('ignores a deferred StaleVersionError from A after transitioning to B', async () => {
		const updateMock = vi.mocked(architectureStore.update);
		const validateMock = vi.mocked(architectureStore.validate);
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const first = readyDetail('arch-1', {
			nodeName: 'a-node',
			architecture: { version_number: 2 }
		});
		const { rerender, getByTestId } = render(DetailControllerHarness, {
			props: { detail: first, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-1'));

		architectureCanvasStore.addNode('host', { x: 1, y: 2 }, 'a-dirty');
		controller.handleCanvasChange();
		let rejectUpdate!: (error: unknown) => void;
		updateMock.mockReturnValueOnce(
			new Promise<Architecture>((_resolve, reject) => {
				rejectUpdate = reject;
			})
		);
		const pendingSave = controller.handleCanvasSave();
		expect(controller.canvasSaving).toBe(true);

		const second = readyDetail('arch-2', {
			nodeName: 'b-node',
			architecture: { version_number: 4 },
			latestYaml: 'kind: CHVArchitecture\n# arch-2\n'
		});
		await rerender({ detail: second, onReady });
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-2'));
		await tick();

		architectureCanvasStore.addNode('instance', { x: 3, y: 4 }, 'b-dirty');
		controller.handleCanvasChange();
		controller.linkedFinding = {
			path: 'instances[0].memory_mb',
			resourceRef: 'instances/b',
			sourceTab: 'overview',
			code: 'B_CODE'
		};
		validateMock.mockClear();

		rejectUpdate(new StaleVersionError('arch-1', 2, 'stale A'));
		await pendingSave;
		await tick();

		expect(controller.current?.id).toBe('arch-2');
		expect(controller.staleVersion).toBe(false);
		expect(controller.canvasDirty).toBe(true);
		expect(controller.canvasSaving).toBe(false);
		expect(controller.validationResult).toBeNull();
		expect(controller.linkedFinding).toMatchObject({
			resourceRef: 'instances/b',
			code: 'B_CODE'
		});
		expect(architectureCanvasStore.dirty).toBe(true);
		expect(architectureCanvasStore.nodes.map((n) => n.id)).toContain('node-instance-b-dirty');
		expect(architectureCanvasStore.nodes.map((n) => n.id)).not.toContain('node-host-a-dirty');
		expect(validateMock).not.toHaveBeenCalled();
	});

	it('ignores stale metadata update/stale callbacks from A after transitioning to B', async () => {
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const first = readyDetail('arch-1', { nodeName: 'a-node' });
		const { rerender, getByTestId } = render(DetailControllerHarness, {
			props: { detail: first, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-1'));

		const second = readyDetail('arch-2', { nodeName: 'b-node' });
		await rerender({ detail: second, onReady });
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-2'));
		await tick();

		const staleA = arch('arch-1', { display_name: 'A stale' });
		controller.handleUpdated(staleA, 'arch-1');
		expect(controller.current?.id).toBe('arch-2');
		expect(controller.current?.display_name).toBeNull();
		controller.handleUpdated(staleA);
		expect(controller.current?.id).toBe('arch-2');
		controller.handleStaleVersion('arch-1');
		expect(controller.staleVersion).toBe(false);

		const currentB = arch('arch-2', { display_name: 'B renamed', version_number: 2 });
		controller.handleUpdated(currentB, 'arch-2');
		expect(controller.current?.display_name).toBe('B renamed');
		controller.handleStaleVersion('arch-2');
		expect(controller.staleVersion).toBe(true);
	});

	it('preserves detail, drafts, and architecture stores on a non-terminating per-action 403 reset', async () => {
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const first = readyDetail('arch-1', { nodeName: 'old' });
		const { getByTestId } = render(DetailControllerHarness, {
			props: { detail: first, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-1'));

		controller.activeTab = 'yaml';
		controller.yamlEditor.open('kind: CHVArchitecture\n# old\n');
		controller.yamlEditor.setDraft('kind: CHVArchitecture\n# unsaved draft\n');
		controller.validationResult = INVALID_VALIDATION;
		controller.fleetResult = FLEET;
		controller.planResult = PLAN;
		controller.linkedFinding = {
			path: 'instances[0].memory_mb',
			resourceRef: 'instances/old',
			sourceTab: 'yaml'
		};
		controller.staleVersion = true;
		controller.canvasDirty = true;
		architectureCanvasStore.addNode('host', { x: 1, y: 2 }, 'draft-node');
		architectureCanvasStore.selectedNodeId = 'node-host-draft-node';
		vi.mocked(architectureNetboxStore.reset).mockClear();
		vi.mocked(architectureDriftStore.reset).mockClear();
		vi.mocked(architectureRunsStore.reset).mockClear();

		// Ordinary per-action 403 (e.g. NetBox export admin gate) passes
		// sessionTerminated:false: the mounted detail page and all drafts stay.
		notifySessionReset({ reason: 'auth', sessionTerminated: false });

		expect(controller.current?.id).toBe('arch-1');
		expect(controller.activeTab).toBe('yaml');
		expect(controller.yamlEditor.editing).toBe(true);
		expect(controller.yamlEditor.draft).toBe('kind: CHVArchitecture\n# unsaved draft\n');
		expect(controller.validationResult).toEqual(INVALID_VALIDATION);
		expect(controller.fleetResult).toEqual(FLEET);
		expect(controller.planResult).toEqual(PLAN);
		expect(controller.linkedFinding).toMatchObject({ resourceRef: 'instances/old' });
		expect(controller.staleVersion).toBe(true);
		expect(controller.canvasDirty).toBe(true);
		expect(architectureCanvasStore.nodes.map((n) => n.id)).toContain('node-host-draft-node');
		expect(architectureCanvasStore.selectedNodeId).toBe('node-host-draft-node');
		expect(architectureNetboxStore.reset).not.toHaveBeenCalled();
		expect(architectureDriftStore.reset).not.toHaveBeenCalled();
		expect(architectureRunsStore.reset).not.toHaveBeenCalled();

		// A real logout/401/password-change termination still clears everything.
		notifySessionReset({ reason: 'auth', sessionTerminated: true });
		expect(controller.current).toBeNull();
		expect(controller.yamlEditor.editing).toBe(false);
		expect(controller.yamlEditor.draft).toBe('');
		expect(controller.validationResult).toBeNull();
		expect(controller.fleetResult).toBeNull();
		expect(controller.planResult).toBeNull();
		expect(controller.linkedFinding).toBeNull();
		expect(architectureCanvasStore.nodes).toEqual([]);
		expect(architectureNetboxStore.reset).toHaveBeenCalled();
		expect(architectureDriftStore.reset).toHaveBeenCalled();
		expect(architectureRunsStore.reset).toHaveBeenCalled();
	});

	it('discards late clone success after a session reset without navigating', async () => {
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const starter = readyDetail('arch-starter', {
			architecture: {
				name: 'starter-01-single-vm',
				owner_user_id: null
			}
		});
		const { getByTestId } = render(DetailControllerHarness, {
			props: { detail: starter, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-starter'));

		let resolveCreate!: (value: Architecture) => void;
		vi.mocked(architectureStore.create).mockReturnValueOnce(
			new Promise((resolve) => (resolveCreate = resolve))
		);
		const pending = controller.handleClone();
		expect(controller.cloning).toBe(true);

		notifySessionReset({ reason: 'auth', sessionTerminated: true });
		expect(controller.current).toBeNull();
		expect(controller.cloning).toBe(false);

		resolveCreate(arch('arch-clone-1', { name: '01-single-vm-clone-abc12345' }));
		await pending;
		await tick();

		expect(goto).not.toHaveBeenCalled();
		expect(controller.current).toBeNull();
		expect(controller.cloneError).toBeNull();
		expect(controller.cloning).toBe(false);
	});

	it('discards late clone success after switching architecture without navigating', async () => {
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const starter = readyDetail('arch-starter', {
			architecture: {
				name: 'starter-01-single-vm',
				owner_user_id: null
			}
		});
		const { rerender, getByTestId } = render(DetailControllerHarness, {
			props: { detail: starter, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-starter'));

		let resolveCreate!: (value: Architecture) => void;
		vi.mocked(architectureStore.create).mockReturnValueOnce(
			new Promise((resolve) => (resolveCreate = resolve))
		);
		const pending = controller.handleClone();
		expect(controller.cloning).toBe(true);

		const second = readyDetail('arch-2', { nodeName: 'b-node' });
		await rerender({ detail: second, onReady });
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-2'));
		await tick();

		// A fresh clone on the new architecture is now in flight; the old
		// clone settling must not navigate, surface its error, or clear the
		// new clone's busy state in its finally block.
		let resolveNewCreate!: (value: Architecture) => void;
		vi.mocked(architectureStore.create).mockReturnValueOnce(
			new Promise((resolve) => (resolveNewCreate = resolve))
		);
		const newPending = controller.handleClone();
		expect(controller.cloning).toBe(true);

		resolveCreate(arch('arch-clone-1', { name: '01-single-vm-clone-abc12345' }));
		await pending;
		await tick();

		expect(goto).not.toHaveBeenCalled();
		expect(controller.current?.id).toBe('arch-2');
		expect(controller.cloneError).toBeNull();
		expect(controller.cloning).toBe(true);

		resolveNewCreate(arch('arch-clone-2', { name: 'b-node-clone-def67890' }));
		await newPending;
		expect(goto).toHaveBeenCalledWith('/architectures/arch-clone-2');
		expect(controller.cloning).toBe(false);
	});

	it('clears controller-local and architecture-scoped store state on session reset', async () => {
		let controller!: ArchitectureDetailController;
		const onReady = (value: ArchitectureDetailController) => {
			controller = value;
		};
		const first = readyDetail('arch-1', { nodeName: 'old' });
		const { getByTestId } = render(DetailControllerHarness, {
			props: { detail: first, onReady }
		});
		await waitFor(() => expect(getByTestId('controller-current').textContent).toBe('arch-1'));

		controller.activeTab = 'plan';
		controller.yamlEditor.open('kind: CHVArchitecture\n# old\n');
		controller.validationResult = INVALID_VALIDATION;
		controller.fleetResult = FLEET;
		controller.planResult = PLAN;
		controller.linkedFinding = {
			path: 'instances[0].memory_mb',
			resourceRef: 'instances/old',
			sourceTab: 'plan'
		};
		controller.staleVersion = true;
		controller.canvasDirty = true;
		architectureCanvasStore.selectedNodeId = 'node-instance-old';
		vi.mocked(architectureNetboxStore.reset).mockClear();
		vi.mocked(architectureDriftStore.reset).mockClear();
		vi.mocked(architectureRunsStore.reset).mockClear();

		notifySessionReset();

		expect(controller.current).toBeNull();
		expect(controller.activeTab).toBe('overview');
		expect(controller.staleVersion).toBe(false);
		expect(controller.validationResult).toBeNull();
		expect(controller.validating).toBe(false);
		expect(controller.fleetResult).toBeNull();
		expect(controller.planResult).toBeNull();
		expect(controller.planApplyError).toBeNull();
		expect(controller.linkedFinding).toBeNull();
		expect(controller.yamlEditor.editing).toBe(false);
		expect(controller.yamlEditor.draft).toBe('');
		expect(controller.canvasDirty).toBe(false);
		expect(architectureCanvasStore.nodes).toEqual([]);
		expect(architectureCanvasStore.selectedNodeId).toBeNull();
		expect(architectureNetboxStore.reset).toHaveBeenCalled();
		expect(architectureDriftStore.reset).toHaveBeenCalled();
		expect(architectureRunsStore.reset).toHaveBeenCalled();
	});
});
