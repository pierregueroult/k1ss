use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, ExprTrait,
    IntoActiveModel, QueryFilter,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::state::CreateError;
use crate::database::entity::{application_environment, cluster, cluster_node, worker_removal};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    Preserve,
    Destroy,
}

impl Mode {
    pub(super) fn from_db(value: &str) -> Option<Self> {
        match value {
            "preserve" => Some(Self::Preserve),
            "destroy" => Some(Self::Destroy),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Preserve => "preserve",
            Self::Destroy => "destroy",
        }
    }
}

pub(super) async fn active(db: &impl ConnectionTrait, id: Uuid) -> Result<(), CreateError> {
    let model = cluster::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(CreateError::Conflict("Cluster not found"))?;
    if model.deletion_mode.is_some() {
        return Err(CreateError::Conflict("Cluster deletion is in progress"));
    }
    Ok(())
}

pub(crate) async fn enqueue(
    db: &impl ConnectionTrait,
    id: Uuid,
    name: &str,
    mode: Mode,
) -> Result<(), CreateError> {
    let model = cluster::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(CreateError::Conflict("Cluster not found"))?;
    if name != model.name {
        return Err(CreateError::Invalid(
            "Enter the exact cluster name to confirm deletion",
        ));
    }
    if let Some(existing) = model.deletion_mode.as_deref() {
        if existing != mode.name() {
            return Err(CreateError::Conflict("The deletion mode is already fixed"));
        }
        cluster_node::Entity::update_many()
            .set(cluster_node::ActiveModel {
                deletion_state: Set(None),
                ..Default::default()
            })
            .filter(cluster_node::Column::ClusterId.eq(id))
            .filter(cluster_node::Column::DeletionState.eq("failed"))
            .exec(db)
            .await?;
        return Ok(());
    }

    if application_environment::Entity::find()
        .filter(application_environment::Column::ClusterId.eq(id))
        .one(db)
        .await?
        .is_some()
    {
        return Err(CreateError::Conflict(
            "Remove application environments before deleting the cluster",
        ));
    }
    if worker_removal::Entity::find()
        .filter(worker_removal::Column::ClusterId.eq(id))
        .filter(worker_removal::Column::Stage.ne("succeeded"))
        .one(db)
        .await?
        .is_some()
    {
        return Err(CreateError::Conflict(
            "Complete pending node operations before deleting the cluster",
        ));
    }
    if cluster_node::Entity::find()
        .filter(cluster_node::Column::ClusterId.eq(id))
        .filter(cluster_node::Column::Phase.ne("installed"))
        .one(db)
        .await?
        .is_some()
    {
        return Err(CreateError::Conflict(
            "Complete provisioning before deleting the cluster",
        ));
    }
    let mut model = model.into_active_model();
    model.deletion_mode = Set(Some(mode.name().to_owned()));
    model.update(db).await?;
    Ok(())
}

pub(super) async fn reconcile(
    db: &impl ConnectionTrait,
    id: Uuid,
    node: Uuid,
    server: bool,
    state: Option<&str>,
    report: Option<bool>,
) -> Result<bool, sea_orm::DbErr> {
    if state.is_some() {
        return Ok(false);
    }
    if server
        && cluster_node::Entity::find()
            .filter(cluster_node::Column::ClusterId.eq(id))
            .filter(cluster_node::Column::Role.eq("worker"))
            .filter(
                cluster_node::Column::DeletionState
                    .is_null()
                    .or(cluster_node::Column::DeletionState.ne("done")),
            )
            .one(db)
            .await?
            .is_some()
    {
        return Ok(false);
    }
    if let Some(success) = report {
        if success && server {
            cluster::Entity::delete_by_id(id).exec(db).await?;
        } else {
            cluster_node::Entity::update_many()
                .set(cluster_node::ActiveModel {
                    deletion_state: Set(Some(if success { "done" } else { "failed" }.to_owned())),
                    ..Default::default()
                })
                .filter(cluster_node::Column::NodeId.eq(node))
                .exec(db)
                .await?;
        }
        return Ok(false);
    }
    Ok(true)
}
