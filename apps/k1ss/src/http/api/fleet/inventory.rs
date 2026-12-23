use axum::{
    Extension, Json,
    extract::{State, rejection::JsonRejection},
    http::HeaderMap,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait, QueryOrder, TransactionTrait};
use serde::Serialize;

use super::super::auth::{AuthState, input};
use super::{
    FleetError, NameInput, admin_transaction, nodes, now,
    sites::{self, SiteBody},
};
use crate::{
    auth::normalize_name,
    database::entity::{fleet, site},
    network::controller::ControllerPeer,
};

#[derive(Serialize)]
pub(super) struct FleetBody {
    name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Inventory {
    fleet: FleetBody,
    sites: Vec<SiteBody>,
    nodes: Vec<nodes::NodeBody>,
    enrollment_available: bool,
    /// The version the controller runs, which every machine should match.
    controller_version: &'static str,
}

pub(super) async fn get(
    State(state): State<AuthState>,
    network: Option<Extension<ControllerPeer>>,
    headers: HeaderMap,
) -> Result<Json<Inventory>, FleetError> {
    state.require_identity(&headers).await?;
    let transaction = state.database.begin().await?;
    let fleet = fleet::Entity::find()
        .one(&transaction)
        .await?
        .ok_or(FleetError::NotFound("Fleet not found"))?;
    let sites = site::Entity::find()
        .order_by_asc(site::Column::Name)
        .order_by_asc(site::Column::Id)
        .all(&transaction)
        .await?
        .into_iter()
        .map(sites::SiteBody::from)
        .collect();
    let nodes = nodes::read(&transaction).await?;
    transaction.commit().await?;
    Ok(Json(Inventory {
        fleet: FleetBody { name: fleet.name },
        sites,
        nodes,
        enrollment_available: network.is_some(),
        controller_version: crate::version::VERSION,
    }))
}

pub(super) async fn rename(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<NameInput>, JsonRejection>,
) -> Result<Json<FleetBody>, FleetError> {
    let name = normalize_name(&input(body)?.name)?;
    let transaction = admin_transaction(&state, &headers).await?;
    let fleet = fleet::Entity::find()
        .one(&transaction)
        .await?
        .ok_or(FleetError::NotFound("Fleet not found"))?;
    let mut fleet: fleet::ActiveModel = fleet.into();
    fleet.name = Set(name);
    fleet.updated_at = Set(now());
    let fleet = fleet.update(&transaction).await?;
    transaction.commit().await?;
    Ok(Json(FleetBody { name: fleet.name }))
}
