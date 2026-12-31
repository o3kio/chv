export type PageMeta = {
	page: number;
	page_size: number;
	total_items: number;
	total_pages?: number;
};

export type FilterMeta = {
	applied: Record<string, string>;
};

export type ListSort = {
	field: string;
	direction: 'asc' | 'desc';
};

export type HealthTile = {
	key: string;
	label: string;
	status: string;
	value: string;
};

export type CapacityTile = {
	key: string;
	label: string;
	used: string;
	total: string;
};

export type RecentTask = {
	task_id: string;
	status: string;
	summary: string;
	resource_kind: string;
	resource_id: string;
	operation: string;
	started_unix_ms: number;
	/** #502: the journaled terminal-failure cause — null until a failure records it. */
	error_code?: string | null;
	error_message?: string | null;
};

export type OverviewResponse = {
	clusters_total?: number;
	clusters_healthy?: number;
	clusters_degraded?: number;
	nodes_total?: number;
	nodes_degraded?: number;
	vms_running?: number;
	/** #799: control-plane desired-Running projection (not an observation). */
	vms_desired_running?: number;
	/** #799: VMs an agent actually observed as Running. */
	vms_observed_running?: number;
	/** #799: live VMs with a real (non-Unknown) observation. */
	vms_observed_known?: number;
	/** #799: live VMs without an observation (`vms_total - known`). */
	vms_observed_unknown?: number;
	vms_total?: number;
	active_tasks?: number;
	unresolved_alerts?: number;
	maintenance_nodes?: number;
	capacity_hotspots?: number;
	alerts?: {
		alert_id?: string;
		summary: string;
		scope: string;
		severity: string;
		source?: string;
		target_kind?: string | null;
		target_id?: string | null;
	}[];
	recent_tasks?: RecentTask[];
};

export type ListNodesRequest = {
	page: number;
	page_size: number;
	filters: Record<string, string>;
	sort?: ListSort;
};

export type NodePlacementProjection = {
	schedulable: boolean;
	derived_health: string;
	evidence_age_seconds: number | null;
	inventory_age_seconds: number | null;
	cpu_threads: number;
	memory_bytes: number;
	cpu_committed: number;
	memory_committed: number;
	cpu_free: number;
	memory_free: number;
	storage_classes: string[];
	network_capabilities: string[];
	labels: Record<string, string>;
};

export type NodeListItem = {
	node_id: string;
	name: string;
	cluster: string;
	state: string;
	health: string;
	cpu: string;
	memory: string;
	storage: string;
	network: string;
	version: string;
	maintenance: boolean;
	active_tasks: number;
	alerts: number;
	hypervisor_capabilities?: string[];
	/** cluster-1.0 E05 placement projection: schedulable + capacity. */
	schedulable?: boolean;
	placement?: NodePlacementProjection;
};

export type ListNodesResponse = {
	items: NodeListItem[];
	page: PageMeta;
	filters: FilterMeta;
	sort?: ListSort;
};

export type GetNodeRequest = {
	node_id: string;
};

export type RelatedTask = {
	task_id: string;
	status: string;
	summary: string;
	operation: string;
	started_unix_ms: number;
	/** #502: the journaled terminal-failure cause — null until a failure records it. */
	error_code?: string | null;
	error_message?: string | null;
};

export type NodeSummary = {
	node_id: string;
	name: string;
	cluster: string;
	state: string;
	health: string;
	version: string;
	cpu: string;
	memory: string;
	storage: string;
	network: string;
	uptime?: string;
	last_checkin?: string;
	recent_tasks: RelatedTask[];
	hypervisor_capabilities?: string[];
	/** Host maintenance state reported by the node detail handler. */
	maintenance?: boolean;
	/** Host scheduling pause flag reported by the node detail handler. */
	scheduling?: boolean;
	/** cluster-1.0 E05 placement projection: schedulable + capacity. */
	schedulable?: boolean;
	placement?: NodePlacementProjection;
};

export type NodeHostedVm = {
	vm_id: string;
	name: string;
	power_state: string;
	/** #799: CP desired projection (never an observation). */
	desired_power_state?: string;
	/** #799: real observation; null when unobserved. */
	observed_power_state?: string | null;
	/** #799: where `power_state` came from. */
	power_state_source?: 'observed' | 'authority' | 'desired' | 'unknown';
	/** #368 P3: the agent-reported failure code when power_state is 'Failed'. */
	last_error?: string;
	health: string;
	cpu: string;
	memory: string;
};

export type NodeConfigurationItem = {
	label: string;
	value: string;
};

export type NodeSection = {
	id: string;
	label: string;
	count?: number;
};

export type GetNodeResponse = {
	state: 'ready' | 'empty' | 'error';
	summary: NodeSummary;
	sections: NodeSection[];
	hostedVms: NodeHostedVm[];
	recentTasks: RelatedTask[];
	configuration: NodeConfigurationItem[];
};

export type ListVmsRequest = {
	page: number;
	page_size: number;
	filters: Record<string, string>;
	sort?: ListSort;
};

export type VmListItem = {
	vm_id: string;
	name: string;
	node_id: string;
	power_state: string;
	/** #799: the control-plane desired power state (projection). */
	desired_power_state?: string;
	/** P5-L4: control-plane desired-state generation; 0 when no desired-state row exists. */
	desired_generation?: number;
	/** #799: the observed power state; null when there is no real observation. */
	observed_power_state?: string | null;
	/** #799: where `power_state` came from. */
	power_state_source?: 'observed' | 'authority' | 'desired' | 'unknown';
	/** #368 P3: the agent-reported failure code when power_state is 'Failed'. */
	last_error?: string;
	health: string;
	cpu: string;
	memory: string;
	volume_count: number;
	nic_count: number;
	last_task: string;
	alerts?: number;
	/** #1202: operator metadata projected from Core/CP. */
	description?: string | null;
	labels?: Record<string, string>;
};

export type ListVmsResponse = {
	items: VmListItem[];
	page: PageMeta;
	filters: FilterMeta;
	sort?: ListSort;
};

export type GetVmRequest = {
	vm_id: string;
};

export type AttachedVolume = {
	volume_id: string;
	name: string;
	size: string;
	capacity_bytes?: number;
	device_name: string;
	/** Deterministic virtio-blk guest serial derived server-side from volume_id (#1251). */
	serial?: string;
	read_only: boolean;
	health: string;
	desired_generation?: number;
	volume_kind?: string;
	storage_class?: string;
	image_type?: string;
	owner_id?: string;
	export_ref?: string;
	/** #1203: durable attachment identity resolved server-side (never browser-derived). */
	attachment_id?: string | null;
	/** #1203: durable pending-resize markers (partial/retry state). */
	resize_operation_id?: string | null;
	resize_to_bytes?: number | null;
	/** #1203: additive default-off online-resize capability/scope/VM-state gate. */
	online_resize_gate?: OnlineResizeGate | null;
	/** #1258: null/undefined means no disk QoS configured. */
	qos?: DiskQos | null;
};

export type OnlineResizeGate = {
	capability: boolean;
	capability_name?: string;
	authority_mode?: string | null;
	core_managed_authority: boolean;
	scope_eligible: boolean;
	vm_running: boolean;
	pending_resize: boolean;
	supported: boolean;
	refusal_reason?: string | null;
};

export type AttachedNic = {
	nic_id: string;
	network_id: string;
	network_name: string;
	mac_address: string;
	ip_address: string;
	nic_model: string;
	addressing_mode: string;
};

export type VmEvent = {
	event_id: string;
	severity: string;
	type: string;
	summary: string;
	occurred_at: string;
	state: string;
};

export type MediaAttachment = {
	attachment_id: string;
	source_path: string;
	desired_status: string;
	read_only: boolean;
};

export type MediaBootGate = {
	iso_media_attach_capability: boolean;
	boot_order_ordering_capability: boolean;
	stopped: boolean;
	boot_mode: string;
	firmware_boot: boolean;
	direct_kernel_boot: boolean;
	iso_media_attach_supported: boolean;
	boot_order_supported: boolean;
};

export type VmSummary = {
	vm_id: string;
	name: string;
	node_id: string;
	power_state: string;
	/** #799: the control-plane desired power state (projection). */
	desired_power_state?: string;
	/** P5-L4: control-plane desired-state generation; 0 when no desired-state row exists. */
	desired_generation?: number;
	/** #1250: read-only stable SMBIOS platform UUID; null/undefined when unassigned. */
	platform_uuid?: string | null;
	/** #799: the observed power state; null when there is no real observation. */
	observed_power_state?: string | null;
	/** #799: where `power_state` came from. */
	power_state_source?: 'observed' | 'authority' | 'desired' | 'unknown';
	/** Raw node runtime status; stopped-admission fallback when explicit observed power is blank. */
	runtime_status?: string | null;
	/** Raw explicit observed power before #799 qualification; blank falls back to runtime_status. */
	explicit_observed_power_state?: string | null;
	health: string;
	cpu: string;
	memory: string;
	recent_tasks: RelatedTask[];
	attached_volumes?: AttachedVolume[];
	attached_nics?: AttachedNic[];
	/** #1213: read-only ISO media attachments (additive, absent when unused). */
	media_attachments?: MediaAttachment[];
	/** #1213: next-boot attachment id ordering hint (additive, absent when empty). */
	boot_order?: string[];
	/** #1213: capability/stopped/boot-mode gate for media and boot-order edits. */
	media_boot_gate?: MediaBootGate | null;
	snapshot_count?: number;
	/** #1202: operator metadata projected from Core/CP. */
	description?: string | null;
	labels?: Record<string, string>;
};

export type GetVmResponse = {
	summary: VmSummary;
};

export type HypervisorSettings = {
	cpu_nested: boolean;
	cpu_amx: boolean;
	cpu_kvm_hyperv: boolean;
	memory_mergeable: boolean;
	memory_hugepages: boolean;
	memory_shared: boolean;
	memory_prefault: boolean;
	iommu: boolean;
	rng_src: string;
	watchdog: boolean;
	landlock_enable: boolean;
	serial_mode: string;
	console_mode: string;
	pvpanic: boolean;
	tpm_type: string | null;
	tpm_socket_path: string | null;
	profile_id: string | null;
};

export type HypervisorProfile = {
	id: string;
	name: string;
	description: string | null;
	cpu_nested: boolean | null;
	cpu_amx: boolean | null;
	cpu_kvm_hyperv: boolean | null;
	memory_mergeable: boolean | null;
	memory_hugepages: boolean | null;
	memory_shared: boolean | null;
	memory_prefault: boolean | null;
	iommu: boolean | null;
	rng_src: string | null;
	watchdog: boolean | null;
	landlock_enable: boolean | null;
	serial_mode: string | null;
	console_mode: string | null;
	pvpanic: boolean | null;
	tpm_type: string | null;
	tpm_socket_path: string | null;
	is_builtin: boolean;
};

export type HypervisorSettingsResponse = {
	settings: HypervisorSettings;
	profiles: HypervisorProfile[];
};

export type HypervisorSettingsPatch = Partial<HypervisorSettings>;

export type CreateVmRequest = {
	name?: string;
	display_name?: string;
	node_id?: string;
	placement?: {
		policy?: 'explicit' | 'least-allocated';
		anti_affinity_group?: string | null;
		expected_placement_generation?: number;
	};
	cpu_count?: number;
	vcpu?: number;
	memory_bytes?: number;
	memory_mb?: number;
	image_ref?: string;
	image_id?: string;
	requested_by?: string;
	network_id?: string;
	volume_size_gb?: number;
	storage_class?: string;
	cloud_init_userdata?: string;
	hypervisor_overrides?: Partial<HypervisorSettings>;
	vsock_enabled?: boolean;
};

export type CreateVmResponse = {
	accepted?: boolean;
	/** Canonical BFF card: create returns task_id, legacy shape used operation_id. */
	task_id?: string | null;
	operation_id?: string;
	vm_id: string;
	summary?: string;
	status?: string;
	recorded_status?: string | null;
	next_refresh_path?: string;
	error_code?: string | null;
	error_message?: string | null;
};

export type MutateVmRequest = {
	vm_id: string;
	action: string;
	force: boolean;
	/** #1249: optional idempotency key for the journal-only `nmi` action. */
	operation_id?: string;
	target_node_id?: string;
	pause_first?: boolean;
	// Issue #1247: optional advanced CHV v53 migration send tuning. Omitted
	// values preserve the pre-#1247 request and select the CHV-owned defaults.
	downtime_ms?: number;
	timeout_s?: number;
};

export type MutateVmResponse = {
	accepted: boolean;
	task_id: string | null;
	vm_id: string;
	summary: string;
	recorded_status?: string | null;
	retried_after?: string;
	next_refresh_path?: string;
	error_code?: string | null;
	error_message?: string | null;
};

export type GetVmConsoleRequest = {
	vm_id: string;
};

export type GetVmConsoleUrlResponse = {
	vm_id: string;
	url: string;
	/**
	 * Short-lived console ticket. Delivered separately from `url` (#660) and
	 * passed as the WebSocket subprotocol, never appended to the URL.
	 */
	token: string;
	expires_at: string;
};

// #1258: per-disk I/O QoS (Cloud Hypervisor token buckets). Rates are per
// second; bursts require their matching rate. Applied when a disk is created
// or newly attached; changes for an existing attached disk take effect only
// after detach/re-attach or VM recreation/new attachment, never live.
export type DiskQos = {
	max_bytes_per_sec?: number;
	max_iops?: number;
	max_bytes_burst?: number;
	max_iops_burst?: number;
};

export type MutateVolumeRequest = {
	volume_id: string;
	action: string;
	/** Omitted for update_qos, which rejects unknown fields. */
	force?: boolean;
	resize_bytes?: number;
	expected_generation?: number;
	vm_id?: string;
	/** #1203: explicit online resize intent; only sent with a qualified gate. */
	online?: boolean;
	/** #1203: durable attachment_id required with online=true. */
	attachment_id?: string;
	qos?: DiskQos | null;
};

export type MutateVolumeResponse = {
	accepted: boolean;
	task_id: string;
	volume_id: string;
	summary: string;
};

// #522 DP12 (PR 4): the delete-surface contract — exactly one key,
// mirroring the route's body (`POST /v1/volumes/delete`, #535). DP5's
// no-force stance is structural: a `force` flag exists nowhere in this
// type, so the UI cannot express it (the attached guard's 400 names
// the detach path); DP6's kind gate is server-side only, same story.
export type DeleteVolumeRequest = {
	volume_id: string;
	/** Contract §4 rule 10: the summary.desired_generation the operator observed. */
	expected_generation: number;
};

export type DeleteVolumeResponse = {
	accepted: boolean;
	task_id: string;
	volume_id: string;
	summary: string;
	next_refresh_path: string;
};

// #513 DP3: the create-surface contract. `capacity_bytes` is i64 on the
// wire (1 ..= 64 TiB); `storage_class` is optional (absent/blank = the
// node's default, local). The reserved keys `attached_vm_id` and
// `seed_image_ref` are NOT part of this type — the UI must never send
// them (the BFF rejects both loudly with a 400).
export type CreateVolumeRequest = {
	name: string;
	node_id: string;
	capacity_bytes: number;
	storage_class?: string;
	qos?: DiskQos;
};

export type CreateVolumeResponse = {
	accepted: boolean;
	task_id: string;
	volume_id: string;
	summary: string;
	next_refresh_path: string;
};

export type VolumeListItem = {
	volume_id: string;
	name: string;
	node_id: string;
	health: string;
	size: string;
	attached_vm_id: string;
	attached_vm_name: string;
	status: string;
	last_task: string;
	/** #1258: null/undefined means no disk QoS configured. */
	qos?: DiskQos | null;
	alerts?: number;
	policy?: string;
};

export type ListVolumesRequest = {
	page: number;
	page_size: number;
	filters: Record<string, string>;
};

export type ListVolumesResponse = {
	items: VolumeListItem[];
	page: PageMeta;
	filters: FilterMeta;
};

export type GetVolumeRequest = {
	volume_id: string;
};

export type VolumeSummary = {
	volume_id: string;
	name: string;
	node_id: string;
	health: string;
	size: string;
	capacity_bytes?: number;
	status: string;
	desired_generation: number;
	attached_vm_id: string;
	attached_vm_name: string;
	device_name: string;
	read_only: boolean;
	volume_kind: string;
	storage_class: string;
	image_type?: string;
	attachment_id?: string | null;
	resize_operation_id?: string | null;
	resize_to_bytes?: number | null;
	online_resize_gate?: OnlineResizeGate | null;
	last_task: string;
	recent_tasks: RelatedTask[];
	/** #1258: null/undefined means no disk QoS configured. */
	qos?: DiskQos | null;
};

export type GetVolumeResponse = {
	summary: VolumeSummary;
};

export type MutateNodeRequest = {
	node_id: string;
	action: string;
	/** cluster-1.0 E02: opt in to stopping workloads for drain/remove. */
	allow_workload_stop?: boolean;
	/** cluster-1.0 E02: force maintenance even with running workloads. */
	force?: boolean;
	/** cluster-1.0 E02: operator reason (required for remove). */
	reason?: string;
};

export type MutateNodeResponse = {
	accepted: boolean;
	task_id: string;
	node_id: string;
	summary: string;
};

export type EnrollNodeResponse = {
	success: boolean;
	cache_cleared: boolean;
	token_ready: boolean;
	message: string;
};

export type ListTasksRequest = {
	page: number;
	page_size: number;
	filters: Record<string, string>;
	sort?: ListSort;
};

export type TaskListItem = {
	task_id: string;
	status: string;
	operation: string;
	resource_kind: string;
	resource_id: string;
	resource_name?: string;
	actor: string;
	started_unix_ms: number | null;
	finished_unix_ms?: number | null;
	event_unix_ms?: number | null;
	failure_summary?: string;
	/** #502: the journaled terminal-failure cause — null until a failure records it. */
	error_code?: string | null;
	error_message?: string | null;
};

export type ListTasksResponse = {
	items: TaskListItem[];
	page: PageMeta;
	filters: FilterMeta;
	sort?: ListSort;
};

export type GetTaskRequest = {
	task_id: string;
};

export type GetTaskResponse = {
	detail: TaskListItem;
};

export type InfrastructureEvent = {
	event_id: string;
	severity: 'info' | 'warning' | 'critical';
	type: string;
	resource_kind: string;
	resource_id: string;
	resource_name?: string;
	summary: string;
	state: 'open' | 'acknowledged' | 'resolved';
	occurred_at: string;
};

export type ListEventsResponse = {
	items: InfrastructureEvent[];
	page: PageMeta;
	filters: FilterMeta;
};

export type ImportImageRequest = {
	name: string;
	source_url?: string;
	checksum?: string;
	os?: string;
	architecture?: string;
	format?: string;
};

export type ImportImageResponse = {
	image_id: string;
	name: string;
	source_url: string;
	format: string;
	status: string;
};

/** #1208 streamed qcow2 upload input. Metadata is sent before the file. */
export type UploadImageInput = {
	file: File;
	name: string;
	node_id: string;
	expected_size_bytes?: number;
	format?: string;
	expected_sha256?: string;
	os?: string;
	architecture?: string;
	/** Optional caller key for safe retry/replay of the same upload request. */
	idempotency_key?: string;
};

export type UploadImageResponse = {
	image_id: string;
	name: string;
	node_id: string;
	format: string;
	size_bytes: number;
	checksum: string;
	source_url: string;
	status: string;
	os?: string;
	architecture?: string;
	operation_id?: string;
	idempotency_key?: string | null;
	replayed?: boolean;
};

export type UploadProgress = {
	loaded: number;
	total: number;
	percent: number;
};

export type MaintenanceWindow = {
	window_id: string;
	/** Legacy compatibility alias for `reason` (the operator-entered label). */
	name: string;
	/** Deprecated: empty for 1210-A node-scoped windows; use scope_kind/scope_id. */
	cluster?: string;
	status: string;
	start_time: string;
	end_time: string;
	affected_nodes?: number | null;
	scope_kind?: string;
	scope_id?: string;
	reason?: string;
	requested_by?: string;
	updated_by?: string;
	started_at?: string | null;
	ended_at?: string | null;
	created_at?: string;
	updated_at?: string;
	affected_nodes_known?: boolean;
};

export type CreateMaintenanceWindowRequest = {
	reason: string;
	scope_kind: 'node';
	scope_id: string;
	starts_at: string;
	ends_at: string;
};

export type CreateMaintenanceWindowResponse = {
	accepted: boolean;
	window: MaintenanceWindow;
	audit_id?: string | null;
};

export type CancelMaintenanceWindowRequest = {
	window_id: string;
};

export type CancelMaintenanceWindowResponse = {
	accepted: boolean;
	window: MaintenanceWindow;
	audit_id?: string | null;
};

export type MaintenanceNode = {
	node_id: string;
	name: string;
	cluster?: string;
	state: string;
	task_id?: string;
};

export type GetMaintenanceResponse = {
	windows: MaintenanceWindow[];
	nodes: MaintenanceNode[];
	pending_actions: number;
};

export type NodeRehomeNodeEmptyProof = {
	present: boolean;
	observed_at_ms: number | null;
	recorded_at: string | null;
	fresh_until_ms: number | null;
	evidence: unknown | null;
	evidence_truncated: boolean;
};

export type NodeRehomePreflightReport = {
	present: boolean;
	report: unknown | null;
	truncated: boolean;
};

export type NodeRehomeEntry = {
	plan_id: string;
	vm_id: string;
	state: string;
	destination_node_id: string | null;
	migration_id: string | null;
	operation_id: string | null;
	placement_generation: number | null;
	source_expected_vm_version: number | null;
	destination_expected_vm_version: number | null;
	handoff_epoch: number | null;
	preflight_report?: NodeRehomePreflightReport;
	refusal_code: string | null;
	refusal_reason: string | null;
	error_message: string | null;
	requested_by: string | null;
	updated_by: string | null;
	resolved_at: string | null;
	resolved_by: string | null;
	resolution_reason: string | null;
	cancelled_at: string | null;
	cancelled_by: string | null;
	cancel_reason: string | null;
	started_at: string | null;
	completed_at: string | null;
	created_at: string;
	updated_at: string;
	generation: number;
};

export type NodeRehomePlan = {
	plan_id: string;
	node_id: string;
	target_node_id: string | null;
	state: string;
	allow_workload_stop: boolean;
	requested_by: string | null;
	requested_at: string;
	reason: string;
	operation_id: string | null;
	refusal_code: string | null;
	refusal_reason: string | null;
	error_message: string | null;
	generation: number;
	node_empty_proof?: NodeRehomeNodeEmptyProof;
	cancel_requested_at: string | null;
	cancel_requested_by: string | null;
	cancel_reason: string | null;
	cancelled_at: string | null;
	cancelled_by: string | null;
	resolved_at: string | null;
	resolved_by: string | null;
	resolution_reason: string | null;
	resumed_at: string | null;
	resumed_by: string | null;
	resume_reason: string | null;
	updated_by: string | null;
	created_at: string;
	updated_at: string;
	completed_at: string | null;
	entry_count: number;
	returned_entry_count: number;
	entries_truncated: boolean;
	entries: NodeRehomeEntry[];
};

export type NodeRehomeSummary = {
	unresolved_plan: boolean;
	unresolved_plan_id: string | null;
	unresolved_plan_state: string | null;
	blocks_maintenance_entry: boolean;
	plan_count: number;
	returned_plan_count: number;
	blocked_entry_count: number;
	needs_attention_entry_count: number;
	in_flight_entry_count: number;
	non_terminal_migration_count: number;
};

export type GetNodeRehomeResponse = {
	node_id: string;
	summary: NodeRehomeSummary;
	limit: number;
	truncated: boolean;
	plans: NodeRehomePlan[];
};

// View-model types used by the UI
export type VmLifecycleAction = 'start' | 'stop' | 'restart';

export type VmLifecycleActionResult = {
	accepted: boolean;
	action: VmLifecycleAction;
	summary: string;
	taskId: string | null;
	taskLabel: string;
	taskTone: 'healthy' | 'warning' | 'degraded' | 'failed' | 'unknown';
	taskHref: string | null;
};

export type MutationActionResult = {
	accepted: boolean;
	action: string;
	summary: string;
	taskId: string | null;
	taskLabel: string;
	taskTone: 'healthy' | 'warning' | 'degraded' | 'failed' | 'unknown';
	taskHref: string | null;
};

export type IpamMode = 'internal' | 'external' | 'none';
export type DhcpMode = 'external' | 'chv' | 'none';
export type NetworkRole = 'management' | 'migration' | 'storage' | 'tenant';

// ─────────────────────────────────────────────────────────────────────────────
// Backup types
// ─────────────────────────────────────────────────────────────────────────────

export interface BackupJob {
	job_id: string;
	vm_id: string;
	volume_id: string | null;
	status: string;
	backup_type: string;
	target_path: string | null;
	storage_backend: string | null;
	created_at: string;
	started_at: string | null;
	completed_at: string | null;
	error_message: string | null;
	size_bytes: number | null;
}

export interface BackupHistory {
	job_id: string;
	vm_id: string;
	volume_id: string | null;
	started_at: string | null;
	completed_at: string | null;
	status: string;
	size_bytes: number | null;
	error_message: string | null;
	created_at: string;
}

export interface BackupSchedule {
	schedule_id: string;
	vm_id: string;
	volume_id: string | null;
	name: string;
	cron_expression: string;
	retention_count: number;
	backup_type: string;
	target_path: string | null;
	storage_backend: string | null;
	enabled: boolean;
	created_at: string;
	last_run_at: string | null;
	next_run_at: string | null;
}

export interface ListBackupJobsResponse {
	items: BackupJob[];
	total: number;
}

export interface ListBackupHistoryResponse {
	items: BackupHistory[];
	page: PageMeta;
	filters: FilterMeta;
}

export interface CreateBackupJobRequest {
	vm_id: string;
	volume_id?: string;
	backup_type?: string;
	target_path?: string;
	storage_backend?: string;
	schedule_id?: string;
}

export interface CreateBackupJobResponse {
	accepted: boolean;
	task_id: string;
	job_id: string;
	summary: string;
}

export interface UpdateBackupJobRequest {
	volume_id?: string;
	status?: string;
	backup_type?: string;
	target_path?: string;
	storage_backend?: string;
	started_at?: string;
	completed_at?: string;
	error_message?: string;
	size_bytes?: number;
}

export interface ExecuteBackupJobResponse {
	accepted: boolean;
	task_id: string;
	job_id: string;
	summary: string;
}

export interface CreateNetworkInput {
	name: string;
	cidr: string;
	gateway: string;
	bridge_name?: string;
	dhcp_enabled?: boolean;
	ipam_mode?: IpamMode;
	is_default?: boolean;
	vlan_id?: number;
	uplink_iface?: string;
	uplink?: string;
	l2_segment_id?: string;
	mtu?: number;
	dhcp_mode?: DhcpMode;
	migratable?: boolean;
	untagged?: boolean;
	role?: NetworkRole;
}

export interface UpdateNetworkInput {
	network_id: string;
	name?: string;
	cidr?: string;
	gateway?: string;
	dhcp_enabled?: boolean;
	ipam_mode?: IpamMode;
	is_default?: boolean;
	vlan_id?: number;
	uplink_iface?: string;
	uplink?: string;
	l2_segment_id?: string;
	mtu?: number;
	dhcp_mode?: DhcpMode;
	migratable?: boolean;
	untagged?: boolean;
	role?: NetworkRole;
}

export interface DeleteNetworkResponse {
	accepted: boolean;
	task_id: string | null;
	network_id: string;
	summary: string;
}

export interface NetworkListItem {
	network_id: string;
	name: string;
	network_class?: string | null;
	exposure: string;
	health: string;
	attached_vms: number;
	last_task: string;
	alerts: number;
	dhcp_enabled: boolean;
	ipam_mode: string;
	is_default: boolean;
	bridge_name?: string;
	bridge?: string;
	vlan_id: number | null;
	uplink_iface: string | null;
	uplink: string | null;
	l2_segment_id: string | null;
	mtu: number;
	dhcp_mode: DhcpMode | null;
	migratable: boolean;
	untagged: boolean;
	role: NetworkRole | null;
}

export interface NetworkDetailModel {
	network_id: string;
	name: string;
	network_class?: string | null;
	scope: string;
	health: string;
	exposure: string;
	policy: string;
	cidr: string;
	gateway: string;
	dhcp_enabled: boolean;
	ipam_mode: string;
	is_default: boolean;
	bridge_name?: string;
	bridge?: string;
	vlan_id: number | null;
	uplink_iface: string | null;
	uplink: string | null;
	l2_segment_id: string | null;
	mtu: number;
	dhcp_mode: DhcpMode | null;
	migratable: boolean;
	untagged: boolean;
	role: NetworkRole | null;
	attached_vms: Array<{
		vm_id: string;
		display_name: string;
		runtime_status: string;
		ip_address?: string;
		mac_address?: string;
	}>;
	created_at: string;
	last_task: string;
	alerts: number;
}

export type ResizeVmRequest = {
	vm_id: string;
	cpu_count?: number;
	memory_bytes?: number;
	/**
	 * Optional observed generation from `summary.desired_generation`.
	 *
	 * The current BFF resize handler ignores this field: there is no proto field
	 * or compare-and-swap check yet, so including it provides no concurrency or
	 * stale-write protection until a separate backend/proto change implements
	 * enforcement. The UI includes it only when a valid integer is available and
	 * never blocks a resize when it is absent or malformed.
	 */
	expected_generation?: number;
};

export type ResizeVmResponse = {
	accepted: boolean;
	task_id: string;
	vm_id: string;
	summary: string;
};

export type UpdateVmMetadataRequest = {
	vm_id: string;
	name?: string;
	description?: string | null;
	labels?: Record<string, string> | null;
	expected_generation?: number;
};

export type UpdateVmMetadataResponse = {
	accepted: boolean;
	task_id: string;
	vm_id: string;
	summary: string;
	next_refresh_path?: string;
	recorded_status?: string | null;
	retried_after?: string;
};

export type DeleteImageRequest = {
	image_id: string;
	/** Optional caller key for safe retry/replay of the same delete request. */
	idempotency_key?: string;
};

export type DeleteImageResponse = {
	deleted: boolean;
	image_id: string;
	was_in_use: boolean;
	usage_count: number;
	node_id?: string | null;
	metadata_only: boolean;
	artifact_deleted: boolean;
	artifact_existed: boolean;
	artifact_replayed: boolean;
	artifact_path?: string | null;
	operation_id?: string;
	idempotency_key?: string | null;
	replayed?: boolean;
};

export type ListVmSnapshotsRequest = {
	vm_id: string;
};

export type VmSnapshotItem = {
	snapshot_id: string;
	vm_id: string;
	name: string;
	description: string;
	created_at: string;
	size_bytes: number;
	status: string;
};

export type ListVmSnapshotsResponse = {
	items: VmSnapshotItem[];
	page: PageMeta;
};

export type CreateSnapshotRequest = {
	vm_id: string;
	name?: string;
	description?: string;
};

export type CreateSnapshotResponse = {
	accepted: boolean;
	task_id: string;
	snapshot_id: string;
	vm_id: string;
	summary: string;
	next_refresh_path: string;
};

export type DeleteSnapshotRequest = {
	vm_id: string;
	snapshot_id: string;
};

export type DeleteSnapshotResponse = {
	accepted: boolean;
	snapshot_id: string;
	summary: string;
};

export type RestoreSnapshotRequest = {
	vm_id: string;
	snapshot_id: string;
	/** P5-L4: VM desired-state generation observed via `/v1/vms/get`; required for Core fencing. */
	expected_generation: number;
};

export type RestoreSnapshotResponse = {
	accepted: boolean;
	task_id: string;
	snapshot_id: string;
	vm_id: string;
	summary: string;
	next_refresh_path: string;
};

