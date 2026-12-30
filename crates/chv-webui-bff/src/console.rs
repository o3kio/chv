//! Narrow console/boot-log transport seam (#1348).
//!
//! The BFF owns browser-facing ticket minting, HTTP authorization, WebSocket
//! framing, and typed route errors, but it never opens an agent connection
//! itself. The control-plane service implements this trait over
//! `NodeClientPool` (per-node credentials, mTLS/UDS endpoint resolution,
//! certificate revocation, circuit breaker, timeouts) and wires it into
//! [`crate::AppState`] at bootstrap so there is no `bff -> controlplane-service`
//! dependency cycle.

use async_trait::async_trait;

use crate::BffError;

/// Request to open one interactive serial-console session on the owning node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleAttachRequest {
    pub node_id: String,
    pub vm_id: String,
    /// Short-lived, node-bound `chv:console` ticket minted by the BFF.
    pub ticket: String,
    /// Initial terminal geometry. `0/0` keeps the agent's current size.
    pub cols: u32,
    pub rows: u32,
}

/// One browser-to-agent console frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleClientFrame {
    Input(Vec<u8>),
    Resize { cols: u32, rows: u32 },
}

/// One agent-to-browser console frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleServerFrame {
    Output(Vec<u8>),
    Closed { code: String, message: String },
}

/// Request for a bounded `console.log` tail from the owning node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootLogRequest {
    pub node_id: String,
    pub vm_id: String,
    /// Short-lived, node-bound `chv:console-log` ticket minted by the BFF.
    pub ticket: String,
    /// Zero selects the agent default (256 KiB / 500 lines).
    pub max_bytes: u32,
    pub max_lines: u32,
}

/// Bounded boot-log tail returned by the owning node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootLogResponse {
    pub vm_id: String,
    pub content: String,
    pub lines: u64,
    pub truncated_bytes: bool,
    pub truncated_lines: bool,
    pub log_present: bool,
}

/// Client-frame sink half of an established console session.
#[async_trait]
pub trait ConsoleSink: Send {
    async fn send(&mut self, frame: ConsoleClientFrame) -> Result<(), BffError>;
}

/// Server-frame source half of an established console session.
#[async_trait]
pub trait ConsoleSource: Send {
    /// Returns `Ok(None)` when the agent stream ended cleanly without a
    /// terminal close frame.
    async fn next(&mut self) -> Result<Option<ConsoleServerFrame>, BffError>;
}

/// Established interactive console session split into bounded send/receive
/// halves so the BFF bridge can drive both directions independently.
pub struct ConsoleSession {
    pub sink: Box<dyn ConsoleSink>,
    pub source: Box<dyn ConsoleSource>,
}

/// Narrow transport seam implemented by the control-plane service.
#[async_trait]
pub trait ConsoleTransport: Send + Sync {
    /// Open a console stream through the existing agent gRPC listener
    /// (mTLS TCP multi-host, Unix socket single-host).
    async fn attach_console(
        &self,
        request: ConsoleAttachRequest,
    ) -> Result<ConsoleSession, BffError>;

    /// Read a bounded boot-log tail from the owning agent. This never reads a
    /// control-plane-local runtime directory.
    async fn read_boot_log(&self, request: BootLogRequest) -> Result<BootLogResponse, BffError>;
}
