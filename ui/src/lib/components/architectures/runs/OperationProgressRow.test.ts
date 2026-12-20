import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render } from '@testing-library/svelte';
import OperationProgressRow from './OperationProgressRow.svelte';
import type { OperationProgress } from './types.ts';

describe('OperationProgressRow', () => {
	afterEach(() => cleanup());

	it('retains actual failed state, error copy and canonical task link', () => {
		const op: OperationProgress = {
			resource_ref: 'instance/db',
			action: 'create',
			status: 'failed',
			error_message: 'host capacity exceeded',
			operation_id: 'op_2'
		};
		const { getByTestId } = render(OperationProgressRow, { props: { op } });
		expect(getByTestId('operation-progress-row').getAttribute('data-status')).toBe('failed');
		expect(getByTestId('operation-progress-status').textContent).toMatch(/failed/i);
		expect(getByTestId('operation-progress-error').textContent).toContain(
			'host capacity exceeded'
		);
		expect(getByTestId('operation-progress-guidance').textContent).toMatch(/failed/i);
		const link = getByTestId('operation-progress-link');
		expect(link.getAttribute('href')).toBe('/tasks/op_2');
		expect(link.textContent).toContain('View task');
	});

	it('retains cancelled state without inventing an error', () => {
		const op: OperationProgress = {
			resource_ref: 'instance/web',
			action: 'delete',
			status: 'cancelled',
			operation_id: 'op_3'
		};
		const { getByTestId, queryByTestId } = render(OperationProgressRow, { props: { op } });
		expect(getByTestId('operation-progress-row').getAttribute('data-status')).toBe('cancelled');
		expect(getByTestId('operation-progress-status').textContent).toMatch(/cancelled/i);
		expect(getByTestId('operation-progress-guidance').textContent).toMatch(/cancelled/i);
		expect(queryByTestId('operation-progress-error')).toBeNull();
	});
});
