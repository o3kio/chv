use clap::Subcommand;
use serde_json::{json, Map, Value};

use crate::client::{BffClient, CliError};
use crate::confirmation::Confirmation;
use crate::output::{self, OutputFormat};

#[derive(Subcommand)]
pub enum NetworkCommands {
    /// List all networks
    List,
    /// Create a new network
    Create {
        /// Network name
        name: String,
        /// CIDR block (e.g. "10.0.0.0/24")
        #[arg(long)]
        cidr: String,
        /// E03: 802.1Q VLAN tag (1-4094). Omit for an untagged access network.
        #[arg(long)]
        vlan: Option<u32>,
        /// E03: physical/bond uplink carrying the VLAN.
        #[arg(long)]
        uplink: Option<String>,
        /// E03: external / chv / none.
        #[arg(long)]
        dhcp: Option<String>,
        /// E03: network MTU (1280-9000).
        #[arg(long)]
        mtu: Option<u32>,
        /// E03: operator-declared L2 segment for migratable networks.
        #[arg(long = "l2-segment")]
        l2_segment: Option<String>,
        /// E03: mark the network migratable (requires --l2-segment).
        #[arg(long)]
        migratable: bool,
        /// E03: management / migration / storage / tenant.
        #[arg(long)]
        role: Option<String>,
        /// E03: declare the access network untagged/native.
        #[arg(long)]
        untagged: bool,
    },
    /// Update a network's E03 L2 identity
    Update {
        /// Network identifier
        network_id: String,
        /// E03: 802.1Q VLAN tag (immutable after creation).
        #[arg(long)]
        vlan: Option<u32>,
        /// E03: physical/bond uplink (immutable after creation).
        #[arg(long)]
        uplink: Option<String>,
        /// E03: external / chv / none.
        #[arg(long)]
        dhcp: Option<String>,
        /// E03: network MTU (1280-9000).
        #[arg(long)]
        mtu: Option<u32>,
        /// E03: operator-declared L2 segment (immutable after creation).
        #[arg(long = "l2-segment")]
        l2_segment: Option<String>,
        /// E03: mark the network migratable.
        #[arg(long)]
        migratable: bool,
        /// E03: management / migration / storage / tenant (immutable).
        #[arg(long)]
        role: Option<String>,
        /// E03: declare the access network untagged/native.
        #[arg(long)]
        untagged: bool,
    },
    /// Delete a network
    Delete {
        /// Network identifier
        network_id: String,
    },
}

/// Build the optional E03 fields without materializing absent values, so the
/// BFF's COALESCE/immutability logic sees exactly what the operator changed.
#[allow(clippy::too_many_arguments)]
fn l2_fields(
    vlan: Option<u32>,
    uplink: Option<String>,
    dhcp: Option<String>,
    mtu: Option<u32>,
    l2_segment: Option<String>,
    migratable: bool,
    role: Option<String>,
    untagged: bool,
) -> Map<String, Value> {
    let mut fields = Map::new();
    if let Some(vlan) = vlan {
        fields.insert("vlan_id".into(), json!(vlan));
    }
    if let Some(uplink) = uplink {
        fields.insert("uplink_iface".into(), json!(uplink));
    }
    if let Some(dhcp) = dhcp {
        fields.insert("dhcp_mode".into(), json!(dhcp));
    }
    if let Some(mtu) = mtu {
        fields.insert("mtu".into(), json!(mtu));
    }
    if let Some(segment) = l2_segment {
        fields.insert("l2_segment_id".into(), json!(segment));
    }
    if migratable {
        fields.insert("migratable".into(), json!(true));
    }
    if let Some(role) = role {
        fields.insert("role".into(), json!(role));
    }
    if untagged {
        fields.insert("untagged".into(), json!(true));
    }
    fields
}

fn body_with_l2(mut base: Map<String, Value>, l2: Map<String, Value>) -> Value {
    for (key, value) in l2 {
        base.insert(key, value);
    }
    Value::Object(base)
}

pub async fn execute(
    client: &BffClient,
    command: NetworkCommands,
    format: &OutputFormat,
) -> Result<(), CliError> {
    let confirmation = Confirmation::from_terminal(false);
    execute_with_confirmation(client, command, format, &confirmation).await
}

pub async fn execute_with_confirmation(
    client: &BffClient,
    command: NetworkCommands,
    format: &OutputFormat,
    confirmation: &Confirmation,
) -> Result<(), CliError> {
    match command {
        NetworkCommands::List => {
            let resp = client.post("/v1/networks", &json!({})).await?;
            let items = resp
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            // Columns are the keys the BFF actually serves (#372 DP10).
            // E03 (#517) adds the access-mode identity columns.
            output::print_list(
                &items,
                &[
                    "network_id",
                    "name",
                    "scope",
                    "health",
                    "exposure",
                    "ipam_mode",
                    "is_default",
                    "bridge_name",
                    "vlan_id",
                    "uplink_iface",
                    "mtu",
                    "dhcp_mode",
                    "migratable",
                    "role",
                ],
                format,
            )?;
        }
        NetworkCommands::Create {
            name,
            cidr,
            vlan,
            uplink,
            dhcp,
            mtu,
            l2_segment,
            migratable,
            role,
            untagged,
        } => {
            let mut base = Map::new();
            base.insert("name".into(), json!(name));
            base.insert("cidr".into(), json!(cidr));
            let body = body_with_l2(
                base,
                l2_fields(
                    vlan, uplink, dhcp, mtu, l2_segment, migratable, role, untagged,
                ),
            );
            let resp = client.post("/v1/networks/create", &body).await?;
            output::print_status(format, "Network created.");
            output::print_value(&resp, format)?;
        }
        NetworkCommands::Update {
            network_id,
            vlan,
            uplink,
            dhcp,
            mtu,
            l2_segment,
            migratable,
            role,
            untagged,
        } => {
            let mut base = Map::new();
            base.insert("network_id".into(), json!(network_id));
            let body = body_with_l2(
                base,
                l2_fields(
                    vlan, uplink, dhcp, mtu, l2_segment, migratable, role, untagged,
                ),
            );
            let resp = client.post("/v1/networks/update", &body).await?;
            output::print_status(format, "Network updated.");
            output::print_value(&resp, format)?;
        }
        NetworkCommands::Delete { network_id } => {
            confirmation.confirm("delete network", &network_id)?;
            let body = json!({ "network_id": network_id });
            client.post("/v1/networks/delete", &body).await?;
            output::print_status(format, format!("Network {network_id} deleted."));
        }
    }
    Ok(())
}
