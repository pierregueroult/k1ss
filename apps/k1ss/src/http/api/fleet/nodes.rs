use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::HeaderMap,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ConnectionTrait, DbBackend, DbErr, EntityTrait,
    FromQueryResult, Statement,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::super::auth::{AuthState, input};
use super::{FleetError, Success, admin_transaction, now};
use crate::{
    auth::{AuthError, normalize_name},
    clusters::negotiation::{Recorded, UpdateState},
    database::entity::{
        node::{self, ApplicationPlacement},
        node_role::{self, NodeRole},
        site,
    },
    exposure::PrivateAddresses,
    network::{
        address_for_slot,
        public::{AddressSource, accepts, effective_address},
    },
};

#[derive(FromQueryResult)]
struct NodeRow {
    id: Uuid,
    name: String,
    hostname: String,
    site: String,
    site_id: Uuid,
    address_slot: Option<u16>,
    role: Option<NodeRole>,
    revoked: bool,
    observed_ipv4: Option<String>,
    observed_ipv6: Option<String>,
    ipv4_override: Option<String>,
    ipv6_override: Option<String>,
    application_placement: ApplicationPlacement,
    agent_version: Option<String>,
    agent_architecture: Option<String>,
    update_state: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct PublicAddress<T> {
    address: T,
    source: AddressSource,
}

fn public_address<T: std::str::FromStr>(
    observed: Option<String>,
    overridden: Option<String>,
) -> Option<PublicAddress<T>> {
    effective_address(observed, overridden)
        .map(|(address, source)| PublicAddress { address, source })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NodeBody {
    id: Uuid,
    name: String,
    hostname: String,
    site: String,
    site_id: Uuid,
    address: Option<Ipv4Addr>,
    roles: Vec<NodeRole>,
    revoked: bool,
    public_ipv4: Option<PublicAddress<Ipv4Addr>>,
    public_ipv6: Option<PublicAddress<Ipv6Addr>>,
    application_placement: ApplicationPlacement,
    /// The k1ss version and architecture of the machine's Agent, `None` until
    /// it connects with a release that reports them.
    version: Option<String>,
    architecture: Option<String>,
    update_state: Option<UpdateState>,
}

/// The update state of a machine against the version the controller runs
/// now. The state recorded at the last `Hello` holds only while the
/// controller still runs the version it was computed against; otherwise a
/// machine on the controller version is up to date and any other shows its
/// gap without a reason until it connects again.
fn update_state(
    version: Option<&str>,
    recorded: Option<&str>,
    controller: &str,
) -> Option<UpdateState> {
    let version = version?;
    if version == controller {
        return Some(UpdateState::UpToDate);
    }
    recorded
        .and_then(|recorded| serde_json::from_str::<Recorded>(recorded).ok())
        .filter(|recorded| recorded.controller == controller)
        .map(|recorded| recorded.state)
        .filter(|state| *state != UpdateState::UpToDate)
}

pub(super) async fn list(
    State(state): State<AuthState>,
    headers: HeaderMap,
) -> Result<Json<Vec<NodeBody>>, AuthError> {
    state.require_identity(&headers).await?;
    Ok(Json(read(&state.database).await?))
}

pub(super) async fn read(database: &impl ConnectionTrait) -> Result<Vec<NodeBody>, DbErr> {
    let rows = database
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT nodes.id, nodes.name, nodes.hostname, sites.id AS site_id, sites.name AS site,
                node_network.address_slot, node_roles.role, nodes.revoked_at IS NOT NULL AS revoked,
                nodes.observed_ipv4, nodes.observed_ipv6, nodes.ipv4_override, nodes.ipv6_override,
                nodes.application_placement, nodes.agent_version, nodes.agent_architecture,
                nodes.update_state
         FROM nodes
         JOIN sites ON sites.id = nodes.site_id
         LEFT JOIN node_network ON node_network.node_id = nodes.id
         LEFT JOIN node_roles ON node_roles.node_id = nodes.id
         ORDER BY sites.name COLLATE NOCASE, nodes.name COLLATE NOCASE, nodes.id, node_roles.role",
        ))
        .await?;

    let mut nodes: Vec<NodeBody> = Vec::new();
    for row in rows {
        let row = NodeRow::from_query_result(&row, "")?;
        if let Some(node) = nodes.last_mut()
            && node.id == row.id
        {
            node.roles.extend(row.role);
        } else {
            nodes.push(NodeBody {
                id: row.id,
                name: row.name,
                hostname: row.hostname,
                site: row.site,
                site_id: row.site_id,
                address: row.address_slot.map(address_for_slot),
                roles: row.role.into_iter().collect(),
                revoked: row.revoked,
                public_ipv4: public_address(row.observed_ipv4, row.ipv4_override),
                public_ipv6: public_address(row.observed_ipv6, row.ipv6_override),
                application_placement: row.application_placement,
                update_state: update_state(
                    row.agent_version.as_deref(),
                    row.update_state.as_deref(),
                    crate::version::VERSION,
                ),
                version: row.agent_version,
                architecture: row.agent_architecture,
            });
        }
    }

    Ok(nodes)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpdateNode {
    name: String,
    site_id: Uuid,
}

pub(super) async fn update(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<UpdateNode>, JsonRejection>,
) -> Result<Json<Success>, FleetError> {
    let input = input(body)?;
    let name = normalize_name(&input.name)?;
    let transaction = admin_transaction(&state, &headers).await?;
    let node = node::Entity::find_by_id(id)
        .one(&transaction)
        .await?
        .ok_or(FleetError::NotFound("Machine not found"))?;
    if site::Entity::find_by_id(input.site_id)
        .one(&transaction)
        .await?
        .is_none()
    {
        return Err(FleetError::NotFound("Site not found"));
    }
    let mut node: node::ActiveModel = node.into();
    node.name = Set(name);
    node.site_id = Set(input.site_id);
    node.updated_at = Set(now());
    node.update(&transaction).await?;
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

pub(super) async fn revoke(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Success>, FleetError> {
    let transaction = admin_transaction(&state, &headers).await?;
    let node = node::Entity::find_by_id(id)
        .one(&transaction)
        .await?
        .ok_or(FleetError::NotFound("Machine not found"))?;
    if node_role::Entity::find_by_id((id, NodeRole::Controller))
        .one(&transaction)
        .await?
        .is_some()
    {
        return Err(FleetError::Conflict("The Controller cannot be revoked"));
    }
    if node.revoked_at.is_none() {
        let mut node: node::ActiveModel = node.into();
        let now = now();
        node.revoked_at = Set(Some(now));
        node.updated_at = Set(now);
        node.update(&transaction).await?;
    }
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PublicAddresses {
    ipv4: Option<Ipv4Addr>,
    ipv6: Option<Ipv6Addr>,
}

pub(super) async fn set_public_addresses(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    private_addresses: Option<Extension<PrivateAddresses>>,
    body: Result<Json<PublicAddresses>, JsonRejection>,
) -> Result<Json<Success>, FleetError> {
    let input = input(body)?;
    let private_addresses = private_addresses.is_some();
    if input
        .ipv4
        .is_some_and(|ip| !accepts(IpAddr::V4(ip), private_addresses))
        || input
            .ipv6
            .is_some_and(|ip| !accepts(IpAddr::V6(ip), private_addresses))
    {
        return Err(AuthError::Invalid("Enter a public IP address").into());
    }
    let transaction = admin_transaction(&state, &headers).await?;
    if node::Entity::find_by_id(id)
        .one(&transaction)
        .await?
        .is_none()
    {
        return Err(FleetError::NotFound("Machine not found"));
    }
    write_overrides(&transaction, id, input.ipv4, input.ipv6).await?;
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

pub(super) async fn assign_role(
    State(state): State<AuthState>,
    Path((id, role)): Path<(Uuid, String)>,
    headers: HeaderMap,
) -> Result<Json<Success>, FleetError> {
    change_gateway_role(&state, &headers, id, &role, true).await
}

pub(super) async fn remove_role(
    State(state): State<AuthState>,
    Path((id, role)): Path<(Uuid, String)>,
    headers: HeaderMap,
) -> Result<Json<Success>, FleetError> {
    change_gateway_role(&state, &headers, id, &role, false).await
}

/// Only the gateway role is assignable; the others are managed by the controller itself.
async fn change_gateway_role(
    state: &AuthState,
    headers: &HeaderMap,
    id: Uuid,
    role: &str,
    assigned: bool,
) -> Result<Json<Success>, FleetError> {
    if role != "gateway" {
        return Err(FleetError::NotFound("Role not found"));
    }
    let transaction = admin_transaction(state, headers).await?;
    let node = node::Entity::find_by_id(id)
        .one(&transaction)
        .await?
        .ok_or(FleetError::NotFound("Machine not found"))?;
    if node.revoked_at.is_some() {
        return Err(FleetError::Conflict("Revoked machines cannot change roles"));
    }
    let sql = if assigned {
        "INSERT INTO node_roles (node_id, role) VALUES (?, 'gateway') ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM node_roles WHERE node_id = ? AND role = 'gateway'"
    };
    transaction
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            sql,
            [id.into()],
        ))
        .await?;
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Placement {
    placement: ApplicationPlacement,
}

pub(super) async fn set_placement(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<Placement>, JsonRejection>,
) -> Result<Json<Success>, FleetError> {
    let input = input(body)?;
    let transaction = admin_transaction(&state, &headers).await?;
    let node = node::Entity::find_by_id(id)
        .one(&transaction)
        .await?
        .ok_or(FleetError::NotFound("Machine not found"))?;
    let mut node: node::ActiveModel = node.into();
    node.application_placement = Set(input.placement);
    node.updated_at = Set(now());
    node.update(&transaction).await?;
    transaction.commit().await?;
    Ok(Json(Success { success: true }))
}

async fn write_overrides(
    database: &impl ConnectionTrait,
    id: Uuid,
    ipv4: Option<Ipv4Addr>,
    ipv6: Option<Ipv6Addr>,
) -> Result<(), DbErr> {
    database
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE nodes SET ipv4_override = ?, ipv6_override = ?, updated_at = ? WHERE id = ?",
            [
                ipv4.map(|ip| ip.to_string()).into(),
                ipv6.map(|ip| ip.to_string()).into(),
                now().into(),
                id.into(),
            ],
        ))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{database, network::public::record_observed};
    use anyhow::Result;

    #[test]
    fn update_state_is_read_against_the_running_controller() {
        let no_release = r#"{"controller":"0.1.0","state":"noRelease","reason":"no release of 0.1.0 is available"}"#;
        assert_eq!(update_state(None, Some(no_release), "0.1.0"), None);
        assert_eq!(
            update_state(Some("0.1.0"), Some(no_release), "0.1.0"),
            Some(UpdateState::UpToDate)
        );
        assert_eq!(
            update_state(Some("0.2.0"), Some(no_release), "0.1.0"),
            Some(UpdateState::NoRelease {
                reason: "no release of 0.1.0 is available".to_owned()
            })
        );
        assert_eq!(update_state(Some("0.2.0"), Some("not json"), "0.1.0"), None);
        // A state recorded before this module stored the controller version.
        assert_eq!(
            update_state(Some("0.2.0"), Some(r#"{"state":"updating"}"#), "0.1.0"),
            None
        );
    }

    #[test]
    fn controller_upgrade_makes_an_offline_machine_state_stale() {
        // Recorded while the controller ran 0.1.0; it now runs 0.2.0 and the
        // machine has not connected since.
        let no_release = r#"{"controller":"0.1.0","state":"noRelease","reason":"no release of 0.1.0 is available"}"#;
        let updating = r#"{"controller":"0.1.0","state":"updating"}"#;
        let up_to_date = r#"{"controller":"0.1.0","state":"upToDate"}"#;
        for stale in [no_release, updating, up_to_date] {
            assert_eq!(update_state(Some("0.1.0"), Some(stale), "0.2.0"), None);
            assert_eq!(update_state(Some("0.0.9"), Some(stale), "0.2.0"), None);
        }
        // A machine that already runs the new controller version.
        assert_eq!(
            update_state(Some("0.2.0"), Some(updating), "0.2.0"),
            Some(UpdateState::UpToDate)
        );
    }

    #[tokio::test]
    async fn override_wins_over_observed_and_null_clears_it() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = database::open(&directory.path().join("k1ss.db")).await?;
        let id = Uuid::new_v4();
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO nodes (id, site_id, name, hostname, status, created_at, updated_at)
                 SELECT ?, id, 'Edge', 'edge', 'pending', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP
                 FROM sites",
                [id.into()],
            ))
            .await?;
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO node_network (node_id, public_key, address_slot)
                 VALUES (?, zeroblob(32), 2)",
                [id.into()],
            ))
            .await?;
        record_observed(&database, &[(2, "1.2.3.4".parse()?)], false).await?;

        let nodes = read(&database).await?;
        let observed = nodes[0].public_ipv4.as_ref().unwrap();
        assert_eq!(observed.address, Ipv4Addr::new(1, 2, 3, 4));
        assert!(matches!(observed.source, AddressSource::Observed));
        assert!(nodes[0].public_ipv6.is_none());

        write_overrides(&database, id, Some("203.0.114.7".parse()?), None).await?;
        let nodes = read(&database).await?;
        let overridden = nodes[0].public_ipv4.as_ref().unwrap();
        assert_eq!(overridden.address, Ipv4Addr::new(203, 0, 114, 7));
        assert!(matches!(overridden.source, AddressSource::Override));

        write_overrides(&database, id, None, None).await?;
        let nodes = read(&database).await?;
        let cleared = nodes[0].public_ipv4.as_ref().unwrap();
        assert_eq!(cleared.address, Ipv4Addr::new(1, 2, 3, 4));
        assert!(matches!(cleared.source, AddressSource::Observed));
        Ok(())
    }
}
