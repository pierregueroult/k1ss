use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, ExprTrait, QueryFilter,
    QueryOrder, QuerySelect,
    entity::prelude::DateTimeUtc,
    sea_query::{Expr, Query},
};
use serde::Serialize;
use uuid::Uuid;

use super::{ACTIVE, Action, Error, Plan, lifecycle, operation, queue, release};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReleaseSummary {
    id: Uuid,
    environment_id: Uuid,
    revision: i32,
    images: Vec<String>,
    created_at: DateTimeUtc,
}

fn verified() -> Expr {
    Expr::exists(
        Query::select()
            .expr(Expr::val(1))
            .from(operation::Entity)
            .and_where(
                Expr::col((operation::Entity, operation::Column::ReleaseId))
                    .eq(Expr::col((release::Entity, release::Column::Id))),
            )
            .and_where(operation::Column::Phase.eq("succeeded"))
            .to_owned(),
    )
}

pub(crate) async fn releases(
    db: &impl ConnectionTrait,
    app: Uuid,
) -> Result<Vec<ReleaseSummary>, Error> {
    release::Entity::find()
        .filter(release::Column::ApplicationId.eq(app))
        .filter(verified())
        .order_by_desc(release::Column::CreatedAt)
        .limit(50)
        .all(db)
        .await?
        .into_iter()
        .map(|release| {
            let plan: Plan = serde_json::from_str(&release.plan)?;
            Ok(ReleaseSummary {
                id: release.id,
                environment_id: release.environment_id,
                revision: release.revision,
                images: plan
                    .workloads
                    .into_iter()
                    .map(|workload| workload.image)
                    .collect(),
                created_at: release.created_at,
            })
        })
        .collect()
}

pub(crate) async fn restore_release(
    db: &DatabaseTransaction,
    app: Uuid,
    environment: Uuid,
    release_id: Uuid,
    expected_operation: Uuid,
) -> Result<Uuid, Error> {
    let target = lifecycle::target(db, app, environment).await?;
    if target.suspended {
        return Err(Error::Conflict(
            "Resume this environment before restoring a release",
        ));
    }
    let release = release::Entity::find_by_id(release_id)
        .filter(release::Column::ApplicationId.eq(app))
        .filter(release::Column::EnvironmentId.eq(environment))
        .filter(verified())
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let operations =
        operation::Entity::find().filter(operation::Column::EnvironmentId.eq(environment));
    let observed = operations
        .clone()
        .order_by_desc(operation::Column::CreatedAt)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    if observed.id != expected_operation {
        return Err(Error::Conflict(
            "The environment changed. Reload before restoring the release",
        ));
    }
    if ACTIVE.contains(&observed.phase.as_str()) {
        return Err(Error::Conflict("Wait until the current operation finishes"));
    }
    let latest = operations
        .filter(operation::Column::ReleaseId.is_not_null())
        .order_by_desc(operation::Column::CreatedAt)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    if latest.release_id == Some(release_id) && latest.phase == "succeeded" {
        return Err(Error::Conflict("This is already the applied release"));
    }

    let current: Plan = serde_json::from_str(&latest.plan)?;
    let mut previous: Plan = serde_json::from_str(&release.plan)?;
    retain_resources(current, &mut previous)?;
    for binding in &mut previous.bindings {
        binding.version =
            crate::applications::secrets::scoped(db, app, environment, binding.secret)
                .await?
                .version;
    }
    previous.action = Action::Rollback;
    previous.suspended = false;
    queue(
        db,
        app,
        environment,
        release.revision,
        Some(release.id),
        &previous,
    )
    .await
}

fn retain_resources(current: Plan, previous: &mut Plan) -> Result<(), Error> {
    if current.workloads.iter().any(|workload| {
        !previous
            .workloads
            .iter()
            .any(|candidate| candidate.id == workload.id && candidate.kind == workload.kind)
    }) {
        return Err(Error::Conflict(
            "This release would remove or replace a managed workload",
        ));
    }
    for mut volume in current.volumes {
        if let Some(historical) = previous
            .volumes
            .iter()
            .find(|historical| historical.id == volume.id)
        {
            if historical.size_mib != volume.size_mib {
                return Err(Error::Conflict(
                    "This release would resize a persistent volume",
                ));
            }
        } else {
            volume.mount = None;
            previous.volumes.push(volume);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::applications::deployment::Workload;

    #[test]
    fn keeps_newer_volume_claims_and_rejects_workload_removal() -> anyhow::Result<()> {
        let environment = Uuid::new_v4();
        let component = Uuid::new_v4();
        let volume_id = Uuid::new_v4();
        let workload = json!({
            "id":component,"kind":"stateful","image":"docker.io/library/example@sha256:a",
            "replicas":1,"cpu_millis":null,"memory_mib":null,"readiness":null
        });
        let mut historical: Plan = serde_json::from_value(json!({
            "environment":environment,"namespace":"test","workloads":[workload]
        }))?;
        let current: Plan = serde_json::from_value(json!({
            "environment":environment,"namespace":"test","workloads":[workload],
            "volumes":[{"id":volume_id,"name":"Data","sizeMib":1024,
                "mount":{"componentId":component,"path":"/data","readOnly":false}}]
        }))?;
        retain_resources(current, &mut historical)?;
        assert_eq!(historical.volumes[0].id, volume_id);
        assert!(historical.volumes[0].mount.is_none());

        let mut current: Plan = serde_json::from_value(json!({
            "environment":environment,"namespace":"test","workloads":[workload]
        }))?;
        current.workloads.push(Workload {
            id: Uuid::new_v4(),
            ..serde_json::from_value(workload)?
        });
        assert!(matches!(
            retain_resources(current, &mut historical),
            Err(Error::Conflict(_))
        ));
        Ok(())
    }
}
