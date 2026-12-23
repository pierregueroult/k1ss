use std::{borrow::Cow, collections::BTreeMap};

use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    ACTIVE, Configuration, Error, Plan, application, enqueue_with_artifacts, environment,
    operation, revision,
};

pub(super) async fn schedule(db: &DatabaseTransaction, cluster: Uuid) -> Result<(), Error> {
    for target in environment::Entity::find()
        .filter(environment::Column::ClusterId.eq(cluster))
        .filter(environment::Column::Suspended.eq(false))
        .all(db)
        .await?
    {
        let Some(latest) = operation::Entity::find()
            .filter(operation::Column::EnvironmentId.eq(target.id))
            .order_by_desc(operation::Column::CreatedAt)
            .one(db)
            .await?
        else {
            continue;
        };
        if ACTIVE.contains(&latest.phase.as_str()) {
            continue;
        }
        let Some(app) = application::Entity::find_by_id(target.application_id)
            .one(db)
            .await?
        else {
            continue;
        };
        let Some(next) = revision::Entity::find_by_id((app.id, app.generation))
            .one(db)
            .await?
        else {
            continue;
        };
        if next.created_at <= latest.created_at || next.number == latest.revision {
            continue;
        }
        let observed = revision::Entity::find()
            .filter(revision::Column::ApplicationId.eq(app.id))
            .filter(revision::Column::CreatedAt.lte(latest.created_at))
            .order_by_desc(revision::Column::Number)
            .one(db)
            .await?;
        let previous = snapshot(
            db,
            app.id,
            observed.map_or(latest.revision, |revision| revision.number),
        )
        .await?;
        let next_config = serde_json::from_str(&next.snapshot)?;
        if effective(&previous, target.id) == effective(&next_config, target.id) {
            continue;
        }
        let baseline = operation::Entity::find()
            .filter(operation::Column::EnvironmentId.eq(target.id))
            .filter(operation::Column::Phase.eq("succeeded"))
            .filter(operation::Column::ReleaseId.is_not_null())
            .order_by_desc(operation::Column::CreatedAt)
            .one(db)
            .await?;
        match enqueue_with_artifacts(
            db,
            app.id,
            target.id,
            next.number,
            baseline.as_ref(),
            &Default::default(),
        )
        .await
        {
            Ok(_) | Err(Error::Invalid(_)) | Err(Error::Conflict(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) async fn reuse_images(
    db: &DatabaseTransaction,
    baseline: &operation::Model,
    plan: &mut Plan,
) -> Result<(), Error> {
    let previous: Plan = serde_json::from_str(&baseline.plan)?;
    let source = snapshot(db, baseline.application_id, baseline.revision).await?;
    for workload in &mut plan.workloads {
        if workload.git_commit.is_none()
            && effective_image(&source, plan.environment, workload.id).as_deref()
                == Some(workload.image.as_str())
            && let Some(pinned) = previous
                .workloads
                .iter()
                .find(|candidate| candidate.id == workload.id)
        {
            workload.image = pinned.image.clone();
            workload.resolved = true;
        }
    }
    Ok(())
}

async fn snapshot(
    db: &DatabaseTransaction,
    app: Uuid,
    number: i32,
) -> Result<Configuration, Error> {
    let model = revision::Entity::find_by_id((app, number))
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(serde_json::from_str(&model.snapshot)?)
}

fn effective_image(config: &Configuration, target: Uuid, component: Uuid) -> Option<Cow<'_, str>> {
    let item = config.components.iter().find(|item| item.id == component)?;
    config
        .environments
        .iter()
        .find(|env| env.id == target)
        .and_then(|env| env.overrides.get(&component))
        .and_then(|value| value.image.as_deref())
        .or(item.image.as_deref())
        .map(Cow::Borrowed)
        .or_else(|| {
            item.postgres
                .as_ref()
                .map(|postgres| Cow::Owned(postgres.image()))
        })
}

pub(in crate::applications) fn effective(config: &Configuration, target: Uuid) -> Option<Value> {
    let environment = config.environments.iter().find(|item| item.id == target)?;
    let workloads = config.components.iter().map(|component| {
        let replicas = environment.overrides.get(&component.id).and_then(|value| value.replicas)
            .unwrap_or(component.replicas);
        let mut workload = json!({
            "kind":component.kind,"replicas":replicas,"image":effective_image(config,target,component.id),
            "git":component.git,"cpu":component.cpu_millis,"memory":component.memory_mib,"probe":component.readiness
        });
        // Absent before PostgreSQL components existed, so that older
        // snapshots keep their identity.
        if let Some(postgres) = &component.postgres {
            workload["postgres"] = json!(postgres);
        }
        (component.id, workload)
    }).collect::<BTreeMap<_,_>>();
    let endpoints = config
        .network
        .endpoints
        .iter()
        .map(|item| {
            (
                item.id,
                json!({"component":item.component_id,"port":item.port,"protocol":item.protocol}),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let connections = config
        .network
        .connections
        .iter()
        .map(|item| (item.source_id, item.endpoint_id))
        .collect::<std::collections::BTreeSet<_>>();
    let volumes = config
        .volumes
        .iter()
        .map(|item| (item.id, json!({"size":item.size_mib,"mount":item.mount})))
        .collect::<BTreeMap<_, _>>();
    let bindings = environment
        .runtime_bindings()
        .map(|item| ((item.component_id, &item.variable), item.secret_id))
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut identity = json!([workloads, endpoints, connections, volumes, bindings]);
    let variables = environment
        .runtime_variables()
        .map(|item| ((item.component_id, &item.name), &item.value))
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .collect::<Vec<_>>();
    if !variables.is_empty()
        && let Some(items) = identity.as_array_mut()
    {
        items.push(json!(variables));
    }
    // Absent without connection variable overrides, so that older snapshots
    // keep their identity: a renamed variable redeploys.
    let overrides = config
        .network
        .connections
        .iter()
        .filter(|item| !item.variables.is_empty())
        .map(|item| (item.id, &item.variables))
        .collect::<BTreeMap<_, _>>();
    if !overrides.is_empty()
        && let Some(items) = identity.as_array_mut()
    {
        items.push(json!({ "connectionVariables": overrides }));
    }
    // Absent before public routes existed, so that older snapshots keep their
    // identity.
    let routes = environment
        .routes
        .iter()
        .map(|item| {
            (
                item.id,
                json!({"endpoint":item.endpoint_id,"hostname":item.hostname,"path":item.path}),
            )
        })
        .collect::<BTreeMap<_, _>>();
    if !routes.is_empty()
        && let Some(items) = identity.as_array_mut()
    {
        items.push(json!({ "routes": routes }));
    }
    Some(identity)
}

async fn latest(db: &DatabaseTransaction, id: Uuid) -> Result<Option<operation::Model>, Error> {
    Ok(operation::Entity::find()
        .filter(operation::Column::EnvironmentId.eq(id))
        .order_by_desc(operation::Column::CreatedAt)
        .one(db)
        .await?)
}

pub(super) async fn observation(
    db: &DatabaseTransaction,
    cluster: Uuid,
) -> Result<Option<super::Job>, Error> {
    let targets = environment::Entity::find()
        .filter(environment::Column::ClusterId.eq(cluster))
        .filter(environment::Column::Suspended.eq(false))
        .order_by_asc(environment::Column::Id)
        .all(db)
        .await?;
    if targets.is_empty() {
        return Ok(None);
    }
    let position = (super::now().timestamp().unsigned_abs() / 5) as usize % targets.len();
    let Some(applied) = latest(db, targets[position].id).await? else {
        return Ok(None);
    };
    if applied.phase != "succeeded" || applied.release_id.is_none() {
        return Ok(None);
    }
    Ok(Some(super::Job {
        id: applied.id,
        phase: super::Phase::Observe,
        plan: serde_json::from_str(&applied.plan)?,
        materials: Vec::new(),
        routes: None,
    }))
}

/// A failed operation that was already sent the routes active now is not
/// sent them again before this delay, so that an environment whose
/// deployments keep failing is not redeployed at every check.
const RETRY_DELAY_SECONDS: i64 = 30 * 60;

/// Deploys the environment's current release again, as a drift repair does,
/// when the routes active now that this release serves may differ from those
/// live in its namespace ([`super::exposure::may_differ`]). Nothing is queued
/// for a never deployed environment, while an operation runs, or when the
/// last operation stopped before it had a release. After a failed operation,
/// the same routes are sent again only after 30 minutes, and a failed
/// suspend or resume, which sends no route, waits for its retry. A suspended
/// environment is deployed with its workloads kept at zero, so that a removed
/// route goes offline while its hostname is free for another environment.
pub(in crate::applications) async fn converge_routes(
    db: &DatabaseTransaction,
    target: Uuid,
    active: &[crate::applications::routes::ActiveRoute],
) -> Result<(), Error> {
    let Some(applied) = latest(db, target).await? else {
        return Ok(());
    };
    if !matches!(applied.phase.as_str(), "succeeded" | "failed") || applied.release_id.is_none() {
        return Ok(());
    }
    let plan: Plan = serde_json::from_str(&applied.plan)?;
    let desired = super::exposure::select(active, &plan);
    if !super::exposure::may_differ(db, target, &desired).await? {
        return Ok(());
    }
    if applied.phase == "failed" {
        if !plan.action.applies_manifest() {
            return Ok(());
        }
        if super::exposure::sent_with(db, applied.id).await?.as_deref() == Some(&desired[..])
            && (super::now() - applied.updated_at).num_seconds() < RETRY_DELAY_SECONDS
        {
            return Ok(());
        }
    }
    repair(db, applied).await
}

/// Applies the manifests of `applied` again. A failed operation keeps its
/// action, deploy or rollback; any other is applied as a deploy. The
/// workloads keep the environment's suspension.
pub(super) async fn repair(
    db: &DatabaseTransaction,
    applied: operation::Model,
) -> Result<(), Error> {
    let target =
        super::lifecycle::target(db, applied.application_id, applied.environment_id).await?;
    if latest(db, target.id)
        .await?
        .is_none_or(|current| current.id != applied.id)
    {
        return Ok(());
    }
    let mut plan: Plan = serde_json::from_str(&applied.plan)?;
    if applied.phase != "failed" || !plan.action.applies_manifest() {
        plan.action = super::Action::Deploy;
    }
    plan.suspended = target.suspended;
    super::queue(
        db,
        applied.application_id,
        target.id,
        applied.revision,
        applied.release_id,
        &plan,
    )
    .await?;
    Ok(())
}
