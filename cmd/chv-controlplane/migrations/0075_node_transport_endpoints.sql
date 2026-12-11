-- cluster-1.0 E01.1: persist learned node transport endpoints (ADR-029 §4).
--
-- A node's agent endpoint is advertised, never derived from `node_id` or
-- `agent_socket_pattern`. These columns are strictly additive: an existing row
-- keeps the single-host Unix transport and generation 1, so the shipped
-- single-host posture is unchanged. `agent_grpc_address`/`agent_grpc_port` stay
-- NULL until the node advertises a TCP endpoint.
ALTER TABLE nodes ADD COLUMN agent_grpc_address TEXT;
ALTER TABLE nodes ADD COLUMN agent_grpc_port INTEGER;
ALTER TABLE nodes ADD COLUMN agent_advertise_addr TEXT;
ALTER TABLE nodes ADD COLUMN agent_transport TEXT NOT NULL DEFAULT 'unix';
ALTER TABLE nodes ADD COLUMN agent_endpoint_generation INTEGER NOT NULL DEFAULT 1;
