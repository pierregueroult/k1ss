use std::net::Ipv4Addr;

use axum::{
    Json,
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
    database::entity::{
        node,
        node_role::{self, NodeRole},
        site,
    },
    network::address_for_slot,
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
                node_network.address_slot, node_roles.role, nodes.revoked_at IS NOT NULL AS revoked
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
