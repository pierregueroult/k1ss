mod kubernetes;
mod lifecycle;
mod networking;
pub(super) mod reconciliation;
pub(super) mod registry;
mod rollback;
mod runtime_secrets;
mod storage;
mod workload_update;

use std::net::Ipv4Addr;

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseTransaction, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, QuerySelect, entity::prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Configuration, Error,
    configuration::{Kind, Probe},
};
use crate::database::entity::{
    application, application_deployment_operation as operation,
    application_environment as environment, application_release as release,
    application_revision as revision,
};

const ACTIVE: [&str; 3] = ["resolving", "applying", "verifying"];

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Job {
    id: Uuid,
    phase: Phase,
    plan: Plan,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    materials: Vec<super::secrets::Material>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Resolve,
    #[serde(
        rename = "apply-rollback",
        alias = "apply-lifecycle",
        alias = "apply-secrets",
        alias = "apply-storage",
        alias = "apply-network",
        alias = "apply"
    )]
    Apply,
    Verify,
    Observe,
}

impl Phase {
    fn from_db(value: &str) -> Option<Self> {
        match value {
            "resolving" => Some(Self::Resolve),
            "applying" => Some(Self::Apply),
            "verifying" => Some(Self::Verify),
            _ => None,
        }
    }

    fn as_db(self) -> &'static str {
        match self {
            Self::Resolve => "resolving",
            Self::Apply => "applying",
            Self::Verify => "verifying",
            Self::Observe => "succeeded",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Plan {
    environment: Uuid,
    namespace: String,
    workloads: Vec<Workload>,
    #[serde(default, skip_serializing_if = "super::networking::Network::is_empty")]
    network: super::networking::Network,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    volumes: Vec<super::volumes::Volume>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bindings: Vec<super::secrets::Resolved>,
    #[serde(default)]
    action: Action,
    #[serde(default)]
    suspended: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    #[default]
    Deploy,
    Suspend,
    Resume,
    Rollback,
}

impl Action {
    fn applies_manifest(self) -> bool {
        matches!(self, Self::Deploy | Self::Rollback)
    }
}

impl Plan {
    fn replicas(&self, workload: &Workload) -> u16 {
        if self.suspended { 0 } else { workload.replicas }
    }
}

pub(super) async fn observation_target(
    db: &impl sea_orm::ConnectionTrait,
    application: Uuid,
    environment: Uuid,
) -> Result<environment::Model, Error> {
    lifecycle::target(db, application, environment).await
}

pub(crate) use lifecycle::{EnvironmentState, change_state, environment_states, retry};
pub(crate) use rollback::{ReleaseSummary, releases, restore_release};

#[derive(Deserialize, Serialize)]
struct Workload {
    id: Uuid,
    kind: Kind,
    image: String,
    replicas: u16,
    cpu_millis: Option<u32>,
    memory_mib: Option<u32>,
    readiness: Option<Probe>,
    #[serde(default)]
    resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git_commit: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Report {
    id: Uuid,
    phase: Phase,
    outcome: Outcome,
}

#[derive(Deserialize, Serialize)]
enum Outcome {
    Resolved(Vec<String>),
    Applied,
    Ready,
    Pending,
    Unavailable,
    Drift,
    Failed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    id: Uuid,
    environment_id: Uuid,
    revision: i32,
    release_id: Option<Uuid>,
    images: Vec<String>,
    action: Action,
    phase: String,
    error: Option<String>,
    created_at: DateTimeUtc,
}

pub(super) fn now() -> DateTimeUtc {
    DateTimeUtc::from(std::time::SystemTime::now())
}

fn check_volume_changes(
    previous: &[super::volumes::Volume],
    next: &[super::volumes::Volume],
) -> Result<(), Error> {
    for volume in previous {
        let current =
            next.iter()
                .find(|current| current.id == volume.id)
                .ok_or(Error::Conflict(
                    "Detach a deployed volume to keep its data and identity",
                ))?;
        if current.size_mib != volume.size_mib {
            return Err(Error::Conflict(
                "Local volume capacity is fixed after deployment",
            ));
        }
    }
    Ok(())
}

pub(super) async fn validate_volume_changes(
    db: &DatabaseTransaction,
    previous: &Configuration,
    next: &Configuration,
) -> Result<(), Error> {
    if check_volume_changes(&previous.volumes, &next.volumes).is_ok() {
        return Ok(());
    }
    for environment in &previous.environments {
        if let Some(release) = release::Entity::find()
            .filter(release::Column::EnvironmentId.eq(environment.id))
            .order_by_desc(release::Column::CreatedAt)
            .one(db)
            .await?
        {
            let plan: Plan = serde_json::from_str(&release.plan)?;
            check_volume_changes(&plan.volumes, &next.volumes)?;
        }
    }
    Ok(())
}

pub(crate) async fn enqueue(
    db: &DatabaseTransaction,
    app: Uuid,
    target: Uuid,
    generation: i32,
) -> Result<Uuid, Error> {
    enqueue_with_artifacts(db, app, target, generation, None, &Default::default()).await
}

pub(super) async fn enqueue_with_artifacts(
    db: &DatabaseTransaction,
    app: Uuid,
    target: Uuid,
    generation: i32,
    artifacts: Option<&operation::Model>,
    builds: &std::collections::BTreeMap<Uuid, super::git::Artifact>,
) -> Result<Uuid, Error> {
    if lifecycle::target(db, app, target).await?.suspended {
        return Err(Error::Conflict(
            "Resume this environment before deploying another release",
        ));
    }
    let current = application::Entity::find_by_id(app)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    if current.generation != generation {
        return Err(Error::Conflict(
            "The application changed. Reload before deploying.",
        ));
    }
    let snapshot = revision::Entity::find_by_id((app, generation))
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let configuration: Configuration = serde_json::from_str(&snapshot.snapshot)?;
    let environment = configuration
        .environments
        .iter()
        .find(|item| item.id == target)
        .ok_or(Error::NotFound)?;
    if configuration.components.is_empty() || configuration.components.len() > 10 {
        return Err(Error::Invalid(
            "OCI deployment requires between 1 and 10 components",
        ));
    }
    let workloads = configuration
        .components
        .into_iter()
        .map(|component| {
            let overrides = environment.overrides.get(&component.id);
            let override_image = overrides.and_then(|override_| override_.image.clone());
            let artifact = if component.git.is_some() && override_image.is_none() {
                Some(builds.get(&component.id).ok_or(Error::Conflict(
                    "The Git image is still waiting for a verified build",
                ))?)
            } else {
                None
            };
            let image = artifact
                .map(|artifact| artifact.image.clone())
                .or(override_image)
                .or(component.image)
                .filter(|image| registry::reference(image).is_some())
                .ok_or(Error::Invalid("Every component needs a supported image"))?;
            let replicas = overrides
                .and_then(|override_| override_.replicas)
                .unwrap_or(component.replicas);
            if replicas > 20 {
                return Err(Error::Invalid(
                    "OCI deployment supports at most 20 replicas per component",
                ));
            }
            Ok(Workload {
                id: component.id,
                kind: component.kind,
                image,
                replicas,
                cpu_millis: component.cpu_millis,
                memory_mib: component.memory_mib,
                readiness: component.readiness,
                resolved: artifact.is_some(),
                git_commit: artifact.map(|artifact| artifact.commit.clone()),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let bindings = super::secrets::resolve(db, app, environment).await?;
    let mut plan = Plan {
        environment: target,
        namespace: environment.namespace.clone(),
        workloads,
        network: configuration.network,
        volumes: configuration.volumes,
        bindings,
        action: Action::Deploy,
        suspended: false,
    };
    if let Some(previous) = release::Entity::find()
        .filter(release::Column::EnvironmentId.eq(target))
        .order_by_desc(release::Column::CreatedAt)
        .one(db)
        .await?
    {
        let previous: Plan = serde_json::from_str(&previous.plan)?;
        check_volume_changes(&previous.volumes, &plan.volumes)?;
        if previous.workloads.iter().any(|workload| {
            !plan
                .workloads
                .iter()
                .any(|candidate| candidate.id == workload.id && candidate.kind == workload.kind)
        }) {
            return Err(Error::Conflict(
                "Removing a deployed component or changing its type requires controlled cleanup",
            ));
        }
    }
    if let Some(artifacts) = artifacts {
        reconciliation::reuse_images(db, artifacts, &mut plan).await?;
    }
    if plan.workloads.iter().all(|workload| workload.resolved) {
        let release = record_release(db, app, target, generation, &plan).await?;
        return queue(db, app, target, generation, Some(release), &plan).await;
    }
    queue(db, app, target, generation, None, &plan).await
}

pub(super) fn git_matches(
    plan: &str,
    builds: &std::collections::BTreeMap<Uuid, super::git::Artifact>,
) -> Result<bool, Error> {
    let plan: Plan = serde_json::from_str(plan)?;
    Ok(builds.iter().all(|(component, build)| {
        plan.workloads.iter().any(|workload| {
            workload.id == *component
                && workload.git_commit.as_deref() == Some(build.commit.as_str())
                && workload.image == build.image
        })
    }))
}

async fn record_release(
    db: &DatabaseTransaction,
    app: Uuid,
    target: Uuid,
    generation: i32,
    plan: &Plan,
) -> Result<Uuid, Error> {
    let id = Uuid::new_v4();
    release::ActiveModel {
        id: Set(id),
        environment_id: Set(target),
        application_id: Set(app),
        revision: Set(generation),
        plan: Set(serde_json::to_string(plan)?),
        created_at: Set(now()),
    }
    .insert(db)
    .await?;
    Ok(id)
}

async fn queue(
    db: &DatabaseTransaction,
    app: Uuid,
    target: Uuid,
    generation: i32,
    release_id: Option<Uuid>,
    plan: &Plan,
) -> Result<Uuid, Error> {
    let id = Uuid::new_v4();
    let time = now();
    operation::ActiveModel {
        id: Set(id),
        environment_id: Set(target),
        application_id: Set(app),
        revision: Set(generation),
        release_id: Set(release_id),
        plan: Set(serde_json::to_string(plan)?),
        phase: Set(if release_id.is_some() {
            "applying"
        } else {
            "resolving"
        }
        .into()),
        error: Set(None),
        created_at: Set(time),
        updated_at: Set(time),
    }
    .insert(db)
    .await
    .map_err(|error| {
        if matches!(
            error.sql_err(),
            Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
        ) {
            Error::Conflict("A deployment is already in progress for this environment")
        } else {
            error.into()
        }
    })?;
    Ok(id)
}

impl Job {
    pub(crate) async fn prepare(
        &mut self,
        database: &sea_orm::DatabaseConnection,
        cluster: Uuid,
    ) -> Result<(), Error> {
        if matches!(self.phase, Phase::Apply) && self.plan.action.applies_manifest() {
            self.materials = super::secrets::materialize(
                database,
                cluster,
                self.plan.environment,
                &self.plan.bindings,
            )
            .await?;
        }
        Ok(())
    }
}

pub(super) async fn queue_secret_rotation(
    db: &DatabaseTransaction,
    app: Uuid,
    secret: Uuid,
    version: i32,
) -> Result<(), Error> {
    let targets = environment::Entity::find()
        .filter(environment::Column::ApplicationId.eq(app))
        .all(db)
        .await?;
    for target in targets {
        let latest = operation::Entity::find()
            .filter(operation::Column::EnvironmentId.eq(target.id))
            .order_by_desc(operation::Column::CreatedAt)
            .one(db)
            .await?;
        let Some(latest) = latest else { continue };
        if ACTIVE.contains(&latest.phase.as_str()) {
            return Err(Error::Conflict(
                "Wait for the current application deployments before rotating secrets",
            ));
        }
        let healthy = if latest.phase == "succeeded" {
            latest.clone()
        } else {
            let Some(healthy) = operation::Entity::find()
                .filter(operation::Column::EnvironmentId.eq(target.id))
                .filter(operation::Column::Phase.eq("succeeded"))
                .order_by_desc(operation::Column::CreatedAt)
                .one(db)
                .await?
            else {
                continue;
            };
            healthy
        };
        let mut plan: Plan = serde_json::from_str(&healthy.plan)?;
        if !plan.bindings.iter().any(|binding| binding.secret == secret) {
            continue;
        }
        if latest.phase != "succeeded" {
            return Err(Error::Conflict(
                "Resolve the failed deployment before rotating a secret it uses",
            ));
        }
        for binding in &mut plan.bindings {
            if binding.secret == secret {
                binding.version = version;
            }
        }
        plan.action = Action::Deploy;
        plan.suspended = target.suspended;
        let release_id = Uuid::new_v4();
        release::ActiveModel {
            id: Set(release_id),
            environment_id: Set(target.id),
            application_id: Set(app),
            revision: Set(healthy.revision),
            plan: Set(serde_json::to_string(&plan)?),
            created_at: Set(now()),
        }
        .insert(db)
        .await?;
        queue(
            db,
            app,
            target.id,
            healthy.revision,
            Some(release_id),
            &plan,
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn history(
    db: &sea_orm::DatabaseConnection,
    app: Uuid,
) -> Result<Vec<Status>, Error> {
    operation::Entity::find()
        .filter(operation::Column::ApplicationId.eq(app))
        .order_by_desc(operation::Column::CreatedAt)
        .limit(30)
        .all(db)
        .await?
        .into_iter()
        .map(|model| {
            let plan: Plan = serde_json::from_str(&model.plan)?;
            Ok(Status {
                id: model.id,
                environment_id: model.environment_id,
                revision: model.revision,
                images: plan
                    .workloads
                    .into_iter()
                    .map(|workload| workload.image)
                    .collect(),
                release_id: model.release_id,
                action: plan.action,
                phase: model.phase,
                error: model.error,
                created_at: model.created_at,
            })
        })
        .collect()
}

pub(crate) async fn poll(
    db: &DatabaseTransaction,
    cluster: Uuid,
    report: Option<Report>,
) -> Result<Option<Job>, Error> {
    if let Some(report) = report {
        let current = operation::Entity::find_by_id(report.id)
            .inner_join(environment::Entity)
            .filter(environment::Column::ClusterId.eq(cluster))
            .filter(operation::Column::Phase.eq(report.phase.as_db()))
            .one(db)
            .await?;
        if let Some(current) = current {
            progress(db, current, report).await?;
        }
    }
    reconciliation::schedule(db, cluster).await?;
    let job = operation::Entity::find()
        .inner_join(environment::Entity)
        .filter(environment::Column::ClusterId.eq(cluster))
        .filter(operation::Column::Phase.is_in(ACTIVE))
        .filter(
            sea_orm::Condition::any()
                .add(operation::Column::Phase.ne("applying"))
                .add(operation::Column::UpdatedAt.lte(DateTimeUtc::from(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(10),
                ))),
        )
        .order_by_asc(operation::Column::UpdatedAt)
        .one(db)
        .await?;
    if let Some(model) = job {
        return Ok(Some(Job {
            id: model.id,
            phase: Phase::from_db(&model.phase)
                .ok_or(Error::Invalid("Invalid deployment phase"))?,
            plan: serde_json::from_str(&model.plan)?,
            materials: Vec::new(),
        }));
    }
    reconciliation::observation(db, cluster).await
}

async fn progress(
    db: &DatabaseTransaction,
    current: operation::Model,
    report: Report,
) -> Result<(), Error> {
    if matches!(report.phase, Phase::Observe) {
        if matches!(report.outcome, Outcome::Drift) {
            reconciliation::repair(db, current).await?;
        }
        return Ok(());
    }
    if matches!(report.outcome, Outcome::Unavailable) {
        let mut active = current.into_active_model();
        active.updated_at = Set(now());
        active.update(db).await?;
        return Ok(());
    }
    let mut error = None;
    let mut active = current.clone().into_active_model();
    let phase = match (report.phase, report.outcome) {
        (Phase::Resolve, Outcome::Resolved(images)) => {
            let mut plan: Plan = serde_json::from_str(&current.plan)?;
            if images.len() != plan.workloads.len() {
                return Err(Error::Invalid("Incorrect number of resolved images"));
            }
            for (workload, image) in plan.workloads.iter_mut().zip(images) {
                let repository =
                    registry::reference(&workload.image).map(|(repository, _)| repository);
                if registry::reference(&image).is_none_or(|(target, digest)| {
                    Some(target) != repository || !registry::valid_digest(digest)
                }) {
                    return Err(Error::Invalid("Invalid resolved artifact"));
                }
                workload.image = image;
                workload.resolved = true;
            }
            let plan = serde_json::to_string(&plan)?;
            let id = Uuid::new_v4();
            release::ActiveModel {
                id: Set(id),
                environment_id: Set(current.environment_id),
                application_id: Set(current.application_id),
                revision: Set(current.revision),
                plan: Set(plan.clone()),
                created_at: Set(now()),
            }
            .insert(db)
            .await?;
            active.plan = Set(plan);
            active.release_id = Set(Some(id));
            "applying"
        }
        (Phase::Apply, Outcome::Applied) => "verifying",
        (Phase::Verify, Outcome::Ready) => "succeeded",
        (Phase::Verify, Outcome::Pending) if (now() - current.updated_at).num_seconds() < 300 => {
            return Ok(());
        }
        (phase, _) => {
            error = Some(
                match phase {
                    Phase::Resolve => "Could not resolve every image to a registry digest",
                    Phase::Apply => {
                        "Kubernetes rejected the deployment. Check the cluster Agent journal."
                    }
                    Phase::Verify => "Workloads did not become ready before the deadline",
                    Phase::Observe => unreachable!(),
                }
                .to_owned(),
            );
            "failed"
        }
    };
    active.phase = Set(phase.to_owned());
    active.error = Set(error);
    active.updated_at = Set(now());
    active.update(db).await?;
    Ok(())
}

pub(crate) async fn has_operations(db: &DatabaseTransaction, target: Uuid) -> Result<bool, Error> {
    Ok(operation::Entity::find()
        .filter(operation::Column::EnvironmentId.eq(target))
        .one(db)
        .await?
        .is_some())
}

pub(crate) fn execute(address: Ipv4Addr, job: Job) -> Report {
    let result = match job.phase {
        Phase::Resolve => job
            .plan
            .workloads
            .iter()
            .map(|workload| {
                if workload.resolved {
                    Ok(workload.image.clone())
                } else {
                    registry::resolve(&workload.image)
                }
            })
            .collect::<anyhow::Result<Vec<_>>>()
            .map(Outcome::Resolved),
        Phase::Apply | Phase::Verify if !kubernetes::api_available(address) => {
            Ok(Outcome::Unavailable)
        }
        Phase::Observe => kubernetes::drifted(address, &job.plan).map(|drifted| {
            if drifted {
                Outcome::Drift
            } else {
                Outcome::Ready
            }
        }),
        Phase::Apply => if job.plan.action.applies_manifest() {
            kubernetes::apply(address, &job.plan, &job.materials)
        } else {
            kubernetes::scale(address, &job.plan)
        }
        .map(|()| Outcome::Applied),
        Phase::Verify => Ok(if kubernetes::ready(address, &job.plan) {
            Outcome::Ready
        } else {
            Outcome::Pending
        }),
    };
    let outcome = result.unwrap_or_else(|error| {
        eprintln!("Application deployment step failed: {error:#}");
        Outcome::Failed
    });
    Report {
        id: job.id,
        phase: job.phase,
        outcome,
    }
}
