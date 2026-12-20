import type { Finding } from '#lib/bff/architectures.ts';

/**
 * Plain-language diagnosis metadata for the stable validator/fleet codes.
 *
 * The wire `Finding` intentionally carries only `code`, `message`, `path`,
 * `resource_ref`, `blocking` and `suggestion`. We do not invent backend
 * fields: instead we translate the stable code into operator language and
 * keep the exact code/path/schema evidence visible alongside it.
 */
export interface SchemaEvidence {
	apiVersion: string;
	kind: string;
	architectureVersion?: number;
}

export const DEFAULT_SCHEMA_EVIDENCE: SchemaEvidence = {
	apiVersion: 'chv.kubedo.io/v1alpha1',
	kind: 'CHVArchitecture'
};

const CAUSES: Record<string, string> = {
	SCHEMA_INVALID: 'A topology field does not match the CHVArchitecture schema.',
	DUPLICATE_NAME: 'Two resources of the same kind use the same name.',
	MISSING_REFERENCE: 'A resource points to another resource that is not defined in this topology.',
	INVALID_CIDR: 'A network range is not valid CIDR notation.',
	NETWORK_CIDR_OVERLAP: 'Two networks claim overlapping address ranges.',
	DUPLICATE_IP: 'Two addresses in the topology resolve to the same IP.',
	IP_OUTSIDE_NETWORK: 'A static instance address is outside the network it attaches to.',
	GATEWAY_OUTSIDE_NETWORK: 'The network gateway is outside that network’s CIDR range.',
	DHCP_RANGE_INVALID: 'The DHCP range is reversed or extends outside the network range.',
	RAW_SECRET_FORBIDDEN: 'A secret was written as plain text instead of a secret reference.',
	INVALID_PERMISSION: 'A role contains a permission string CHV does not recognise.',
	INVALID_EDGE: 'A relationship points at the wrong kind of resource.',
	USER_NAMESPACE_COLLISION: 'A platform user and an instance user share the same name.',
	STATIC_IP_IN_DHCP_RANGE: 'A static instance address falls inside the DHCP pool and can be reassigned.',
	HOST_NOT_FOUND: 'The target host is not present in the current fleet inventory.',
	HOST_NOT_SCHEDULABLE: 'The target host exists but is cordoned, draining, or in maintenance.',
	INSUFFICIENT_MEMORY: 'The target host does not have enough available memory for this instance.',
	INSUFFICIENT_CPU: 'The target host does not have enough available CPU for this instance.',
	BRIDGE_UNAVAILABLE: 'A referenced bridge is not exposed by the target host.',
	VLAN_UNAVAILABLE: 'A referenced VLAN is not permitted by any host in the fleet.',
	IP_ALREADY_USED: 'An address in the topology is already in use in the live fleet.',
	DATASTORE_NOT_FOUND: 'A referenced datastore does not exist in the live fleet.',
	DATASTORE_INSUFFICIENT_CAPACITY: 'Declared disk capacity exceeds the free space on the datastore.',
	IMAGE_NOT_FOUND: 'A referenced image is not registered in the live fleet inventory.',
	BACKUP_TARGET_UNREACHABLE: 'The backup target is not currently reachable from the fleet.',
	SECRET_REF_MISSING: 'A referenced secret does not exist in the platform secret store.',
	PERMISSION_DENIED_DEPLOY: 'The current user does not hold the permission required to deploy this architecture.'
};

const SAFE_STEPS: Record<string, string> = {
	SCHEMA_INVALID: 'Correct the highlighted field, then re-run validation.',
	DUPLICATE_NAME: 'Rename one of the resources so every name in the section is unique.',
	MISSING_REFERENCE: 'Create the referenced resource or choose an existing one, then re-run validation.',
	INVALID_CIDR: 'Enter a valid CIDR such as 10.0.0.0/24, then re-run validation.',
	NETWORK_CIDR_OVERLAP: 'Give each network a non-overlapping CIDR range, then re-run validation.',
	DUPLICATE_IP: 'Assign a unique address to each endpoint, then re-run validation.',
	IP_OUTSIDE_NETWORK: 'Pick an address inside the attached network’s CIDR, then re-run validation.',
	GATEWAY_OUTSIDE_NETWORK: 'Set the gateway inside the network CIDR or remove it.',
	DHCP_RANGE_INVALID: 'Make the DHCP range ordered and inside the network CIDR.',
	RAW_SECRET_FORBIDDEN: 'Replace the literal with a secret reference before saving.',
	INVALID_PERMISSION: 'Use a CHV permission string from the documented allow-list.',
	INVALID_EDGE: 'Point the relationship at the correct resource kind, then re-run validation.',
	USER_NAMESPACE_COLLISION: 'Rename one of the colliding user entries.',
	STATIC_IP_IN_DHCP_RANGE: 'Move the static address outside the DHCP pool or reserve it.',
	HOST_NOT_FOUND: 'Choose a host that exists in the current fleet inventory.',
	HOST_NOT_SCHEDULABLE: 'Clear the host’s maintenance/cordon state or choose another host.',
	INSUFFICIENT_MEMORY: 'Reduce instance memory or choose a host with more free memory.',
	INSUFFICIENT_CPU: 'Reduce instance CPU or choose a host with more free CPU.',
	BRIDGE_UNAVAILABLE: 'Use a bridge exposed by the target host or create it on the host first.',
	VLAN_UNAVAILABLE: 'Use a VLAN permitted by the target host or add it to the host configuration.',
	IP_ALREADY_USED: 'Choose a free address or release the existing reservation first.',
	DATASTORE_NOT_FOUND: 'Select a datastore present in the live fleet inventory.',
	DATASTORE_INSUFFICIENT_CAPACITY: 'Reduce disk demand or choose a datastore with more free capacity.',
	IMAGE_NOT_FOUND: 'Register the image in the fleet or select an available image.',
	BACKUP_TARGET_UNREACHABLE: 'Restore connectivity or choose a reachable backup target.',
	SECRET_REF_MISSING: 'Create the referenced secret or update the secret reference.',
	PERMISSION_DENIED_DEPLOY: 'Review the deploy permissions before applying; do not retry blindly.'
};

export interface FindingDiagnosis {
	cause: string;
	safeStep: string;
	diagnostic: string;
	schemaEvidence: SchemaEvidence;
}

export function deriveSchemaEvidence(
	yaml: string | null | undefined,
	architectureVersion?: number
): SchemaEvidence {
	const apiMatch = yaml?.match(/^\s*apiVersion:\s*['"]?([^\s'"#]+)/m);
	const kindMatch = yaml?.match(/^\s*kind:\s*['"]?([^\s'"#]+)/m);
	return {
		apiVersion: apiMatch?.[1] ?? DEFAULT_SCHEMA_EVIDENCE.apiVersion,
		kind: kindMatch?.[1] ?? DEFAULT_SCHEMA_EVIDENCE.kind,
		...(architectureVersion !== undefined ? { architectureVersion } : {})
	};
}

export function formatSchemaEvidence(evidence: SchemaEvidence): string {
	const version = evidence.architectureVersion !== undefined ? ` · architecture v${evidence.architectureVersion}` : '';
	return `${evidence.kind} · ${evidence.apiVersion}${version}`;
}

export function diagnoseFinding(
	finding: Finding,
	schemaEvidence: SchemaEvidence = DEFAULT_SCHEMA_EVIDENCE
): FindingDiagnosis {
	const cause =
		CAUSES[finding.code] ??
		`The topology did not satisfy the ${finding.code} check.`;
	const safeStep =
		finding.suggestion?.trim() ||
		SAFE_STEPS[finding.code] ||
		'Review the highlighted resource and field, correct it, then re-run validation before planning or applying.';
	const location = finding.path?.trim() ? finding.path : '(topology)';
	const resource = finding.resource_ref ? ` · ${finding.resource_ref}` : '';
	return {
		cause,
		safeStep,
		diagnostic: `${finding.code} @ ${location}${resource}`,
		schemaEvidence
	};
}
