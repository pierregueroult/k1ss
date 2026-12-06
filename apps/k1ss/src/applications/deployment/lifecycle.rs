use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseTransaction,
    EntityTrait, IntoActiveModel, QueryFilter, QueryOrder,
};
use serde::Serialize;
use uuid::Uuid;

use super::{Action, Error, Plan, environment, operation, queue};

#[derive(Serialize, sea_orm::FromQueryResult)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnvironmentState {
    environment_id: Uuid,
    suspended: bool,
    operation_id: Option<Uuid>,
    phase: Option<String>,
    release_id: Option<Uuid>,
}

pub(crate) async fn environment_states(
    db: &impl ConnectionTrait,
    app: Uuid,
) -> Result<Vec<EnvironmentState>, Error> {
    use sea_orm::{DbBackend, FromQueryResult, Statement};

    Ok(
        EnvironmentState::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT environment.id AS environment_id, environment.suspended,
                op.id AS operation_id, op.phase, op.release_id
         FROM application_environments AS environment
         LEFT JOIN application_deployment_operations AS op ON op.id = (
            SELECT id FROM application_deployment_operations
            WHERE environment_id = environment.id ORDER BY created_at DESC LIMIT 1
         )
         WHERE environment.application_id = ?",
            [app.into()],
        ))
        .all(db)
        .await?,
    )
}

pub(super) async fn target(
    db: &impl ConnectionTrait,
    app: Uuid,
    id: Uuid,
) -> Result<environment::Model, Error> {
    environment::Entity::find_by_id(id)
        .filter(environment::Column::ApplicationId.eq(app))
        .one(db)
        .await?
        .ok_or(Error::NotFound)
}

async fn latest(db: &DatabaseTransaction, id: Uuid) -> Result<operation::Model, Error> {
    operation::Entity::find()
        .filter(operation::Column::EnvironmentId.eq(id))
        .order_by_desc(operation::Column::CreatedAt)
        .one(db)
        .await?
        .ok_or(Error::Conflict(
            "Deploy this environment before changing its runtime state",
        ))
}

pub(crate) async fn change_state(
    db: &DatabaseTransaction,
    app: Uuid,
    id: Uuid,
    suspended: bool,
) -> Result<Uuid, Error> {
    let target = target(db, app, id).await?;
    if target.suspended == suspended {
        return Err(Error::Conflict(
            "The environment already has this desired state",
        ));
    }
    let previous = latest(db, id).await?;
    if previous.phase != "succeeded" || previous.release_id.is_none() {
        return Err(Error::Conflict(
            "Complete the latest deployment or runtime operation first",
        ));
    }
    let mut plan: Plan = serde_json::from_str(&previous.plan)?;
    plan.suspended = suspended;
    plan.action = if suspended {
        Action::Suspend
    } else {
        Action::Resume
    };
    let operation = queue(db, app, id, previous.revision, previous.release_id, &plan).await?;
    let mut updated = target.into_active_model();
    updated.suspended = Set(suspended);
    updated.update(db).await?;
    Ok(operation)
}

pub(crate) async fn retry(
    db: &DatabaseTransaction,
    app: Uuid,
    id: Uuid,
    failed: Uuid,
) -> Result<Uuid, Error> {
    let target = target(db, app, id).await?;
    let operation = latest(db, id).await?;
    if operation.id != failed || operation.phase != "failed" {
        return Err(Error::Conflict(
            "Only the latest failed operation can be retried",
        ));
    }
    let plan: Plan = serde_json::from_str(&operation.plan)?;
    if plan.suspended != target.suspended {
        return Err(Error::Conflict(
            "The environment's desired runtime state has changed",
        ));
    }
    queue(db, app, id, operation.revision, operation.release_id, &plan).await
}

#[cfg(test)]
mod tests {
    use sea_orm::TransactionTrait;

    use super::*;
    use crate::applications::deployment::{Outcome, Phase, Report, now, poll, release, revision};
    use crate::database::{
        self,
        entity::{application, cluster},
    };

    #[tokio::test]
    async fn retry_reuses_the_release_and_preserves_a_persisted_suspension() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("k1ss.db");
        let db = database::open(&path).await?;
        let tx = db.begin().await?;
        let app = Uuid::new_v4();
        let target_id = Uuid::new_v4();
        let cluster_id = Uuid::new_v4();
        let release_id = Uuid::new_v4();
        let time = now();
        application::ActiveModel {
            id: Set(app),
            generation: Set(1),
            created_at: Set(time),
            ..Default::default()
        }
        .insert(&tx)
        .await?;
        cluster::ActiveModel {
            id: Set(cluster_id),
            name: Set("Lab".into()),
            network_slot: Set(0),
            version: Set("test".into()),
            created_at: Set(time),
            ..Default::default()
        }
        .insert(&tx)
        .await?;
        environment::ActiveModel {
            id: Set(target_id),
            application_id: Set(app),
            cluster_id: Set(cluster_id),
            namespace: Set("test".into()),
            suspended: Set(false),
        }
        .insert(&tx)
        .await?;
        revision::ActiveModel {
            application_id: Set(app),
            number: Set(1),
            snapshot: Set("{}".into()),
            author_id: Set(None),
            created_at: Set(time),
        }
        .insert(&tx)
        .await?;
        let plan: Plan = serde_json::from_value(serde_json::json!({
            "environment":target_id, "namespace":"test", "workloads":[]
        }))?;
        release::ActiveModel {
            id: Set(release_id),
            environment_id: Set(target_id),
            application_id: Set(app),
            revision: Set(1),
            plan: Set(serde_json::to_string(&plan)?),
            created_at: Set(time),
        }
        .insert(&tx)
        .await?;
        let initial = queue(&tx, app, target_id, 1, Some(release_id), &plan).await?;
        poll(
            &tx,
            cluster_id,
            Some(Report {
                id: initial,
                phase: Phase::Apply,
                outcome: Outcome::Applied,
            }),
        )
        .await?;
        poll(
            &tx,
            cluster_id,
            Some(Report {
                id: initial,
                phase: Phase::Verify,
                outcome: Outcome::Ready,
            }),
        )
        .await?;
        let failed = change_state(&tx, app, target_id, true).await?;
        poll(
            &tx,
            cluster_id,
            Some(Report {
                id: failed,
                phase: Phase::Apply,
                outcome: Outcome::Failed,
            }),
        )
        .await?;
        tx.commit().await?;
        db.close().await?;

        let db = database::open(&path).await?;
        let tx = db.begin().await?;
        assert!(target(&tx, app, target_id).await?.suspended);
        let retried = retry(&tx, app, target_id, failed).await?;
        assert_ne!(retried, failed);
        assert!(matches!(
            retry(&tx, app, target_id, failed).await,
            Err(Error::Conflict(_))
        ));
        let selected = operation::Entity::find_by_id(retried)
            .one(&tx)
            .await?
            .unwrap();
        let plan: Plan = serde_json::from_str(&selected.plan)?;
        assert_eq!(selected.release_id, Some(release_id));
        assert!(plan.action == Action::Suspend && plan.suspended);
        tx.commit().await?;
        Ok(())
    }
}
