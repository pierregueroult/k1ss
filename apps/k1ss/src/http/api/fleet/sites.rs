use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter, QuerySelect,
};
use serde::Serialize;
use uuid::Uuid;

use super::super::auth::{AuthState, input};
use super::{FleetError, NameInput, admin_transaction, now};
use crate::{
    auth::normalize_name,
    database::entity::{fleet, node, site},
};

#[derive(Serialize)]
pub(super) struct SiteBody {
    id: Uuid,
    name: String,
}

impl From<site::Model> for SiteBody {
    fn from(site: site::Model) -> Self {
        Self {
            id: site.id,
            name: site.name,
        }
    }
}

pub(super) async fn create(
    State(state): State<AuthState>,
    headers: HeaderMap,
    body: Result<Json<NameInput>, JsonRejection>,
) -> Result<(StatusCode, Json<SiteBody>), FleetError> {
    let name = normalize_name(&input(body)?.name)?;
    let transaction = admin_transaction(&state, &headers).await?;
    let fleet = fleet::Entity::find()
        .one(&transaction)
        .await?
        .ok_or(FleetError::NotFound("Fleet not found"))?;
    let now = now();
    let site = site::ActiveModel {
        id: Set(Uuid::new_v4()),
        fleet_id: Set(fleet.id),
        name: Set(name),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(&transaction)
    .await?;
    transaction.commit().await?;
    Ok((StatusCode::CREATED, Json(site.into())))
}

pub(super) async fn rename(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Result<Json<NameInput>, JsonRejection>,
) -> Result<Json<SiteBody>, FleetError> {
    let name = normalize_name(&input(body)?.name)?;
    let transaction = admin_transaction(&state, &headers).await?;
    let site = site::Entity::find_by_id(id)
        .one(&transaction)
        .await?
        .ok_or(FleetError::NotFound("Site not found"))?;
    let mut site: site::ActiveModel = site.into();
    site.name = Set(name);
    site.updated_at = Set(now());
    let site = site.update(&transaction).await?;
    transaction.commit().await?;
    Ok(Json(site.into()))
}

pub(super) async fn delete(
    State(state): State<AuthState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<super::Success>, FleetError> {
    let transaction = admin_transaction(&state, &headers).await?;
    if node::Entity::find()
        .filter(node::Column::SiteId.eq(id))
        .limit(1)
        .one(&transaction)
        .await?
        .is_some()
    {
        return Err(FleetError::Conflict(
            "Move this site's machines before deleting it",
        ));
    }
    let result = site::Entity::delete_by_id(id).exec(&transaction).await?;
    if result.rows_affected == 0 {
        return Err(FleetError::NotFound("Site not found"));
    }
    transaction.commit().await?;
    Ok(Json(super::Success { success: true }))
}
