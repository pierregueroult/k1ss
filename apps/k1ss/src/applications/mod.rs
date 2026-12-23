mod configuration;
pub(crate) mod connection_variables;
pub(crate) mod deployment;
pub(crate) mod detection;
pub(crate) mod git;
pub(crate) mod layout;
mod networking;
pub(crate) mod observability;
pub(crate) mod postgres;
pub(crate) mod routes;
pub(crate) mod secrets;
mod volumes;

pub(crate) use configuration::{BuildInput, Configuration, InputKind};

use std::collections::HashMap;

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseTransaction, DbErr, EntityTrait,
    ExprTrait, QueryFilter, QueryOrder, entity::prelude::DateTimeUtc, sea_query::Expr,
};
use serde::Serialize;
use uuid::Uuid;

use crate::database::entity::{
    application, application_environment, application_revision, cluster,
};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("Application secret storage is unavailable")]
    Vault,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    Conflict(&'static str),
    /// A variable name that a component would receive twice.
    #[error("{name} is already defined for {component}")]
    Defined { name: String, component: String },
    /// A new PostgreSQL database on a volume that may already hold data.
    #[error("Volume {volume} already holds deployed data; attach a new volume to the database")]
    DeployedVolume { volume: String },
    #[error("Application not found")]
    NotFound,
    #[error(transparent)]
    Database(#[from] DbErr),
    #[error(transparent)]
    Snapshot(#[from] serde_json::Error),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Revision {
    application_id: Uuid,
    number: i32,
    author_id: Option<String>,
    created_at: DateTimeUtc,
    configuration: Configuration,
}

impl TryFrom<application_revision::Model> for Revision {
    type Error = Error;

    fn try_from(model: application_revision::Model) -> Result<Self, Error> {
        Ok(Self {
            application_id: model.application_id,
            number: model.number,
            author_id: model.author_id,
            created_at: model.created_at,
            configuration: serde_json::from_str(&model.snapshot)?,
        })
    }
}

pub(crate) async fn list(db: &sea_orm::DatabaseConnection) -> Result<Vec<Revision>, Error> {
    application_revision::Entity::find()
        .find_also_related(application::Entity)
        .filter(
            Expr::col((
                application_revision::Entity,
                application_revision::Column::Number,
            ))
            .eq(Expr::col((
                application::Entity,
                application::Column::Generation,
            ))),
        )
        .order_by_desc(application_revision::Column::CreatedAt)
        .all(db)
        .await?
        .into_iter()
        .map(|(revision, _)| revision.try_into())
        .collect()
}

pub(crate) async fn current(db: &sea_orm::DatabaseConnection, id: Uuid) -> Result<Revision, Error> {
    application_revision::Entity::find()
        .filter(application_revision::Column::ApplicationId.eq(id))
        .order_by_desc(application_revision::Column::Number)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?
        .try_into()
}

pub(crate) async fn history(
    db: &sea_orm::DatabaseConnection,
    id: Uuid,
) -> Result<Vec<Revision>, Error> {
    let revisions = application_revision::Entity::find()
        .filter(application_revision::Column::ApplicationId.eq(id))
        .order_by_desc(application_revision::Column::Number)
        .all(db)
        .await?;
    if revisions.is_empty() {
        return Err(Error::NotFound);
    }
    revisions.into_iter().map(TryInto::try_into).collect()
}

pub(crate) async fn save(
    db: &DatabaseTransaction,
    id: Uuid,
    previous: Option<i32>,
    author_id: String,
    configuration: Configuration,
    controller_domain: Option<&str>,
) -> Result<Revision, Error> {
    save_with_vault(
        db,
        std::path::Path::new(crate::path::DATA_DIR),
        id,
        previous,
        author_id,
        configuration,
        controller_domain,
    )
    .await
}

/// [`save`], with the directory that holds the application secret key, where
/// the generated PostgreSQL passwords are encrypted.
pub(crate) async fn save_with_vault(
    db: &DatabaseTransaction,
    vault: &std::path::Path,
    id: Uuid,
    previous: Option<i32>,
    author_id: String,
    mut configuration: Configuration,
    controller_domain: Option<&str>,
) -> Result<Revision, Error> {
    configuration.validate()?;
    secrets::validate_scope(db, id, &configuration).await?;
    let now = DateTimeUtc::from(std::time::SystemTime::now());
    let mut saved = None;
    let number = match previous {
        Some(previous) => {
            let current = application_revision::Entity::find_by_id((id, previous))
                .one(db)
                .await?;
            let application = application::Entity::find_by_id(id)
                .one(db)
                .await?
                .ok_or(Error::NotFound)?;
            if application.generation != previous {
                return Err(Error::Conflict(
                    "The application changed. Reload it before saving.",
                ));
            }
            if let Some(current) = current {
                let current = Revision::try_from(current)?;
                if current.configuration == configuration {
                    return Ok(current);
                }
                deployment::validate_volume_changes(db, &current.configuration, &configuration)
                    .await?;
                saved = Some(current.configuration);
            }
            let next = previous
                .checked_add(1)
                .ok_or(Error::Conflict("Revision limit reached"))?;
            let updated = application::Entity::update_many()
                .set(application::ActiveModel {
                    generation: Set(next),
                    ..Default::default()
                })
                .filter(application::Column::Id.eq(id))
                .filter(application::Column::Generation.eq(previous))
                .exec(db)
                .await?;
            if updated.rows_affected == 0 {
                return Err(Error::Conflict(
                    "The application changed. Reload it before saving.",
                ));
            }
            next
        }
        None => {
            application::ActiveModel {
                id: Set(id),
                generation: Set(1),
                created_at: Set(now),
                ..Default::default()
            }
            .insert(db)
            .await?;
            1
        }
    };
    postgres::prepare(db, vault, id, saved.as_ref(), &mut configuration).await?;
    sync_environments(db, id, &configuration).await?;
    routes::sync(db, id, &configuration, controller_domain).await?;
    application_revision::ActiveModel {
        application_id: Set(id),
        number: Set(number),
        snapshot: Set(serde_json::to_string(&configuration)?),
        author_id: Set(Some(author_id)),
        created_at: Set(now),
    }
    .insert(db)
    .await?
    .try_into()
}

async fn sync_environments(
    db: &DatabaseTransaction,
    id: Uuid,
    configuration: &Configuration,
) -> Result<(), Error> {
    let mut existing: HashMap<_, _> = application_environment::Entity::find()
        .filter(application_environment::Column::ApplicationId.eq(id))
        .all(db)
        .await?
        .into_iter()
        .map(|environment| (environment.id, environment))
        .collect();
    for environment in &configuration.environments {
        if let Some(current) = existing.remove(&environment.id) {
            if current.cluster_id != environment.cluster_id
                || current.namespace != environment.namespace
            {
                return Err(Error::Conflict(
                    "Changing an environment destination requires a migration",
                ));
            }
            continue;
        }
        let target = cluster::Entity::find_by_id(environment.cluster_id)
            .one(db)
            .await?
            .ok_or(Error::Invalid("Environment cluster does not exist"))?;
        if target.deletion_mode.is_some() {
            return Err(Error::Conflict("Environment cluster is being deleted"));
        }
        application_environment::ActiveModel {
            id: Set(environment.id),
            application_id: Set(id),
            cluster_id: Set(environment.cluster_id),
            namespace: Set(environment.namespace.clone()),
            suspended: Set(false),
        }
        .insert(db)
        .await
        .map_err(|error| {
            if matches!(
                error.sql_err(),
                Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
            ) {
                Error::Conflict("Environment ID or cluster namespace is already reserved")
            } else {
                error.into()
            }
        })?;
    }
    for environment in existing.into_values() {
        if deployment::has_operations(db, environment.id).await? {
            return Err(Error::Conflict(
                "A deployed environment requires controlled cleanup",
            ));
        }
        application_environment::Entity::delete_by_id(environment.id)
            .exec(db)
            .await?;
    }
    Ok(())
}

pub(crate) async fn delete(
    db: &DatabaseTransaction,
    id: Uuid,
    generation: i32,
) -> Result<(), Error> {
    if crate::database::entity::application_deployment_operation::Entity::find()
        .filter(
            crate::database::entity::application_deployment_operation::Column::ApplicationId.eq(id),
        )
        .one(db)
        .await?
        .is_some()
    {
        return Err(Error::Conflict(
            "A deployed application requires controlled cleanup",
        ));
    }
    let result = application::Entity::delete_many()
        .filter(application::Column::Id.eq(id))
        .filter(application::Column::Generation.eq(generation))
        .exec(db)
        .await?;
    if result.rows_affected == 0 {
        return Err(Error::Conflict(
            "The application changed or was deleted. Reload it.",
        ));
    }
    Ok(())
}
