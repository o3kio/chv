//! Node transport endpoint selection (ADR-029 §4/§5).
//!
//! The control plane dials a node's agent over either the local Unix socket
//! (the single-host default) or a learned TCP endpoint. Endpoints are
//! advertised by the agent and persisted by the store; they are **never**
//! derived from the node id or the Unix socket pattern (ADR-029 §5, I4).
//!
//! This module is intentionally `std`-only: it is the shared vocabulary, not a
//! transport implementation. The dialer lives in the control-plane service.

use std::error::Error;
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;

/// The agent transport persisted in `nodes.agent_transport`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum NodeTransport {
    /// Local Unix-domain socket. The default, supported indefinitely.
    Unix,
    /// TCP with mandatory mutual TLS (ADR-029 §1).
    Tcp,
}

impl NodeTransport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unix => "unix",
            Self::Tcp => "tcp",
        }
    }
}

impl fmt::Display for NodeTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseNodeTransportError;

impl fmt::Display for ParseNodeTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown node transport (expected `unix` or `tcp`)")
    }
}

impl Error for ParseNodeTransportError {}

impl FromStr for NodeTransport {
    type Err = ParseNodeTransportError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "unix" => Ok(Self::Unix),
            "tcp" => Ok(Self::Tcp),
            _ => Err(ParseNodeTransportError),
        }
    }
}

/// A resolved agent endpoint. Dispatch uses this as the single shape for
/// endpoint selection; no call site constructs a socket path (ADR-029 §5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodeEndpoint {
    Unix {
        path: PathBuf,
    },
    Tcp {
        /// Unicast IP address literal the control plane dials (never a
        /// hostname; ADR-029 §4).
        host: String,
        port: u16,
        /// TLS server name; the node id (ADR-029 §4).
        server_name: String,
    },
}

/// Why an endpoint advertisement was refused (ADR-029 §4, E01
/// `NODE_ENDPOINT_INVALID`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NodeEndpointError {
    /// The host is not a valid unicast address.
    InvalidHost { host: String },
    /// The advertised port is zero.
    ZeroPort,
    /// The TLS server name is empty or whitespace-only.
    EmptyServerName,
}

impl fmt::Display for NodeEndpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHost { host } => write!(
                f,
                "advertised host {host:?} is not a unicast address \
                 (loopback, unspecified, link-local, and multicast are refused)"
            ),
            Self::ZeroPort => f.write_str("advertised agent port must be non-zero"),
            Self::EmptyServerName => f.write_str("agent server name must not be empty"),
        }
    }
}

impl Error for NodeEndpointError {}

impl NodeEndpoint {
    /// The local Unix-socket endpoint. The path comes from the existing
    /// single-host resolver; it is never derived here.
    pub fn unix(path: impl Into<PathBuf>) -> Self {
        Self::Unix { path: path.into() }
    }

    /// A learned TCP endpoint.
    ///
    /// `server_name` is the node id. The caller is responsible for proving it
    /// equals the node being dialled; this constructor only rejects values
    /// that are obviously unusable at the TLS layer (empty/whitespace).
    pub fn tcp(
        host: impl Into<String>,
        port: u16,
        server_name: impl Into<String>,
    ) -> Result<Self, NodeEndpointError> {
        let host = host.into();
        let parsed: IpAddr = host
            .trim()
            .parse()
            .map_err(|_| NodeEndpointError::InvalidHost { host: host.clone() })?;
        if !is_unicast_endpoint_host(parsed) {
            return Err(NodeEndpointError::InvalidHost { host });
        }
        if port == 0 {
            return Err(NodeEndpointError::ZeroPort);
        }
        let server_name = server_name.into();
        let server_name = server_name.trim();
        if server_name.is_empty() {
            return Err(NodeEndpointError::EmptyServerName);
        }
        Ok(Self::Tcp {
            host: host.trim().to_string(),
            port,
            server_name: server_name.to_string(),
        })
    }

    /// The address a client hands to its transport: `host:port` for TCP and
    /// the socket path for Unix. Never a mix of the two.
    pub fn dial_target(&self) -> String {
        match self {
            Self::Unix { path } => path.display().to_string(),
            // IPv6 literals need brackets to stay an unambiguous `host:port`.
            Self::Tcp { host, port, .. } if host.contains(':') => format!("[{host}]:{port}"),
            Self::Tcp { host, port, .. } => format!("{host}:{port}"),
        }
    }

    /// The TLS server name for a TCP endpoint; `None` for Unix.
    pub fn server_name(&self) -> Option<&str> {
        match self {
            Self::Unix { .. } => None,
            Self::Tcp { server_name, .. } => Some(server_name),
        }
    }
}

impl fmt::Display for NodeEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Route through `dial_target` so a TCP endpoint can never stringify a
        // Unix path (or vice versa).
        f.write_str(&self.dial_target())
    }
}

/// Whether `addr` is a unicast address a node may advertise as its dial
/// target (ADR-029 §4): loopback, unspecified, link-local, multicast and
/// broadcast addresses are rejected.
///
/// This is the single source of truth shared by enrollment validation
/// (`NodeEndpoint::tcp`) and certificate issuance/rotation. Keeping one
/// predicate prevents the two gates from accepting different address sets,
/// which would let a node enroll but never rotate (or the reverse).
pub fn is_unicast_endpoint_host(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            !v4.is_loopback()
                && !v4.is_unspecified()
                && !v4.is_link_local()
                && !v4.is_multicast()
                && !v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                // RFC 4291 fe80::/10.
                && !v6.is_unicast_link_local()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_normal_unicast_address() {
        let endpoint = NodeEndpoint::tcp("192.168.10.20", 9443, "node-a").expect("valid endpoint");
        assert_eq!(endpoint.dial_target(), "192.168.10.20:9443");
        assert_eq!(endpoint.server_name(), Some("node-a"));
        assert_eq!(endpoint.to_string(), "192.168.10.20:9443");
    }

    #[test]
    fn accepts_an_ipv6_unicast_address() {
        let endpoint = NodeEndpoint::tcp("fd00::10", 9443, "node-a").expect("valid IPv6 endpoint");
        assert_eq!(endpoint.dial_target(), "[fd00::10]:9443");
    }

    #[test]
    fn shared_unicast_predicate_accepts_and_rejects_exactly_the_adr_rule() {
        for accepted in ["192.168.10.20", "10.0.0.1", "fd00::10", "2001:db8::10"] {
            let addr: IpAddr = accepted.parse().unwrap();
            assert!(
                is_unicast_endpoint_host(addr),
                "{accepted} must be accepted as a unicast endpoint host"
            );
        }

        for rejected in [
            // v4: loopback, unspecified, link-local, multicast, broadcast.
            "127.0.0.1",
            "0.0.0.0",
            "169.254.1.1",
            "224.0.0.1",
            "255.255.255.255",
            // v6: loopback, unspecified, link-local, multicast.
            "::1",
            "::",
            "fe80::1",
            "ff02::1",
        ] {
            let addr: IpAddr = rejected.parse().unwrap();
            assert!(
                !is_unicast_endpoint_host(addr),
                "{rejected} must be rejected as a non-unicast endpoint host"
            );
        }
    }

    #[test]
    fn rejects_loopback_hosts() {
        assert!(matches!(
            NodeEndpoint::tcp("127.0.0.1", 9443, "node-a"),
            Err(NodeEndpointError::InvalidHost { .. })
        ));
        assert!(matches!(
            NodeEndpoint::tcp("::1", 9443, "node-a"),
            Err(NodeEndpointError::InvalidHost { .. })
        ));
    }

    #[test]
    fn rejects_unspecified_hosts() {
        assert!(matches!(
            NodeEndpoint::tcp("0.0.0.0", 9443, "node-a"),
            Err(NodeEndpointError::InvalidHost { .. })
        ));
        assert!(matches!(
            NodeEndpoint::tcp("::", 9443, "node-a"),
            Err(NodeEndpointError::InvalidHost { .. })
        ));
    }

    #[test]
    fn rejects_link_local_hosts() {
        assert!(matches!(
            NodeEndpoint::tcp("169.254.10.20", 9443, "node-a"),
            Err(NodeEndpointError::InvalidHost { .. })
        ));
        assert!(matches!(
            NodeEndpoint::tcp("fe80::1", 9443, "node-a"),
            Err(NodeEndpointError::InvalidHost { .. })
        ));
    }

    #[test]
    fn rejects_multicast_hosts() {
        assert!(matches!(
            NodeEndpoint::tcp("224.0.0.1", 9443, "node-a"),
            Err(NodeEndpointError::InvalidHost { .. })
        ));
        assert!(matches!(
            NodeEndpoint::tcp("ff02::1", 9443, "node-a"),
            Err(NodeEndpointError::InvalidHost { .. })
        ));
    }

    #[test]
    fn rejects_a_zero_port() {
        assert_eq!(
            NodeEndpoint::tcp("192.168.10.20", 0, "node-a"),
            Err(NodeEndpointError::ZeroPort)
        );
    }

    #[test]
    fn rejects_an_empty_or_whitespace_server_name() {
        assert_eq!(
            NodeEndpoint::tcp("192.168.10.20", 9443, ""),
            Err(NodeEndpointError::EmptyServerName)
        );
        assert_eq!(
            NodeEndpoint::tcp("192.168.10.20", 9443, "   "),
            Err(NodeEndpointError::EmptyServerName)
        );
    }

    #[test]
    fn unix_and_tcp_display_only_their_own_target() {
        let unix = NodeEndpoint::unix("/run/chv/chv-agent.sock");
        assert_eq!(unix.dial_target(), "/run/chv/chv-agent.sock");
        assert_eq!(unix.server_name(), None);
        assert_eq!(unix.to_string(), "/run/chv/chv-agent.sock");

        let tcp = NodeEndpoint::tcp("192.168.10.20", 9443, "node-a").expect("valid endpoint");
        assert!(!tcp.to_string().contains("/run/chv"));
        assert!(!unix.to_string().contains(":9443"));
    }

    #[test]
    fn node_transport_round_trips() {
        assert_eq!("unix".parse::<NodeTransport>(), Ok(NodeTransport::Unix));
        assert_eq!("tcp".parse::<NodeTransport>(), Ok(NodeTransport::Tcp));
        assert!("tls".parse::<NodeTransport>().is_err());
        assert_eq!(NodeTransport::Unix.to_string(), "unix");
        assert_eq!(NodeTransport::Tcp.to_string(), "tcp");
    }
}
