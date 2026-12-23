pub(super) mod exposure;
#[cfg(test)]
pub(crate) use exposure::record as record_routes;
mod kubernetes;
mod lifecycle;
pub(super) mod networking;
pub(super) mod reconciliation;
pub(super) mod registry;
mod rollback;
mod runtime_secrets;
mod storage;
mod workload_update;

use std::net::Ipv4Addr;

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseTransaction, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
    entity::prelude::DateTimeUtc,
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
    /// The public routes to serve, filled in by [`Job::prepare_routes`];
    /// `None` leaves the routes of the namespace untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    routes: Option<Vec<super::routes::ActiveRoute>>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    variables: Vec<Variable>,
    #[serde(default)]
    action: Action,
    #[serde(default)]
    suspended: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct Variable {
    component: Uuid,
    name: String,
    value: String,
}

fn runtime_variables(environment: &super::configuration::Environment) -> Vec<Variable> {
    environment
        .runtime_variables()
        .map(|variable| Variable {
            component: variable.component_id,
            name: variable.name.clone(),
            value: variable.value.clone(),
        })
        .collect()
}

/// The variables set at run time on each component: those of the environment,
/// then those derived from PostgreSQL components, then `connections`, the
/// plain variables of connections to them.
fn plan_variables(
    configuration: &Configuration,
    environment: &super::configuration::Environment,
    connections: Vec<super::configuration::Variable>,
) -> Vec<Variable> {
    let mut variables = runtime_variables(environment);
    variables.extend(
        super::postgres::derived_variables(configuration)
            .into_iter()
            .map(|(component, name, value)| Variable {
                component,
                name: name.to_owned(),
                value,
            }),
    );
    variables.extend(connections.into_iter().map(|variable| Variable {
        component: variable.component_id,
        name: variable.name,
        value: variable.value,
    }));
    variables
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
    /// Absent for every other workload, so that older plans keep their bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    postgres: Option<super::postgres::PostgresRuntime>,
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
    for plan in latest_plans(db, previous).await? {
        check_volume_changes(&plan.volumes, &next.volumes)?;
    }
    Ok(())
}

/// The plan of the latest release of every environment of `configuration`.
/// A deployed environment cannot leave the configuration, so these are the
/// latest plans of the application.
async fn latest_plans(
    db: &DatabaseTransaction,
    configuration: &Configuration,
) -> Result<Vec<Plan>, Error> {
    let mut plans = Vec::new();
    for environment in &configuration.environments {
        if let Some(release) = release::Entity::find()
            .filter(release::Column::EnvironmentId.eq(environment.id))
            .order_by_desc(release::Column::CreatedAt)
            .one(db)
            .await?
        {
            plans.push(serde_json::from_str(&release.plan)?);
        }
    }
    Ok(plans)
}

/// The IDs of the volumes in the latest release of any environment of
/// `previous`: volumes that may hold deployed data.
pub(super) async fn deployed_volumes(
    db: &DatabaseTransaction,
    previous: &Configuration,
) -> Result<std::collections::HashSet<Uuid>, Error> {
    Ok(latest_plans(db, previous)
        .await?
        .into_iter()
        .flat_map(|plan| plan.volumes)
        .map(|volume| volume.id)
        .collect())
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
        .iter()
        .map(|component| workload(component, environment, builds))
        .collect::<Result<Vec<_>, Error>>()?;
    // Secret references come first in the container environment, so that
    // `DATABASE_URL` can expand `$(PGPASSWORD)`, a variable defined before it.
    let (connections, connection_passwords) = super::connection_variables::derive(&configuration);
    let mut passwords = super::postgres::password_bindings(&configuration)?;
    passwords.extend(connection_passwords);
    let bindings = super::secrets::resolve(db, app, environment, &passwords).await?;
    let mut plan = Plan {
        environment: target,
        namespace: environment.namespace.clone(),
        workloads,
        variables: plan_variables(&configuration, environment, connections),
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

/// The workload of `component` in `environment`, with its built image when
/// it has a Git source.
fn workload(
    component: &super::configuration::Component,
    environment: &super::configuration::Environment,
    builds: &std::collections::BTreeMap<Uuid, super::git::Artifact>,
) -> Result<Workload, Error> {
    let overrides = environment.overrides.get(&component.id);
    let override_image = overrides.and_then(|override_| override_.image.clone());
    let artifact = if component.git.is_some() && override_image.is_none() {
        Some(builds.get(&component.id).ok_or(Error::Conflict(
            "The Git image is still waiting for a verified build",
        ))?)
    } else {
        None
    };
    let image = match artifact {
        Some(artifact) => {
            Some(artifact.image.clone()).filter(|image| registry::built_reference(image).is_some())
        }
        None => override_image
            .or_else(|| component.image.clone())
            .or_else(|| {
                component
                    .postgres
                    .as_ref()
                    .map(super::postgres::Postgres::image)
            })
            .filter(|image| registry::reference(image).is_some()),
    }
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
        readiness: component.readiness.clone(),
        resolved: artifact.is_some(),
        git_commit: artifact.map(|artifact| artifact.commit.clone()),
        postgres: component
            .postgres
            .as_ref()
            .map(super::postgres::Postgres::runtime),
    })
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
    /// Computes, for an Apply of the manifests, the routes that are active
    /// now and served by the release being applied, and records them on the
    /// operation. Runs for every server Agent; on error the job must not be
    /// sent, or the Agent would remove the live routes.
    pub(crate) async fn prepare_routes(
        &mut self,
        database: &sea_orm::DatabaseConnection,
    ) -> Result<(), Error> {
        if !(matches!(self.phase, Phase::Apply) && self.plan.action.applies_manifest()) {
            return Ok(());
        }
        let active = super::routes::active(database, self.plan.environment).await?;
        let routes = exposure::select(&active, &self.plan);
        exposure::record(database, self.id, &routes).await?;
        self.routes = Some(routes);
        Ok(())
    }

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
        // Fail closed: the new value is deployed at once wherever it is used
        // at run time. A build binding also changes the build identity, so the
        // Git loop rebuilds with the new version and deploys that image after.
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
            routes: None,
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
                    registry::built_reference(&workload.image).map(|(repository, _)| repository);
                if registry::built_reference(&image).is_none_or(|(target, digest)| {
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
    if phase == "succeeded" {
        // A route that became active while the operation ran is served now.
        // A failure here must not undo the progress: the periodic checks
        // converge the routes again.
        let savepoint = db.begin().await?;
        let environment = current.environment_id;
        let outcome = async {
            let routes = super::routes::active(&savepoint, environment).await?;
            reconciliation::converge_routes(&savepoint, environment, &routes).await
        }
        .await;
        match outcome {
            Ok(()) => savepoint.commit().await?,
            Err(error) => {
                eprintln!(
                    "Failed to update the public routes of environment {environment}: {error}"
                );
            }
        }
    }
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
            kubernetes::apply(address, &job.plan, &job.materials, job.routes.as_deref())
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

#[cfg(test)]
mod tests {
    use sea_orm::{PaginatorTrait, TransactionTrait};

    use super::*;
    use crate::database::{self, entity::cluster};

    #[tokio::test]
    async fn rotation_redeploys_a_runtime_secret_even_when_it_is_also_built() -> anyhow::Result<()>
    {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let tx = db.begin().await?;
        let app = Uuid::new_v4();
        let cluster_id = Uuid::new_v4();
        let component = Uuid::new_v4();
        let secret = Uuid::new_v4();
        let built = Uuid::new_v4();
        let runtime_only = Uuid::new_v4();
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
        let environments = [(built, true), (runtime_only, false)].map(|(id, build)| {
            serde_json::json!({
                "id":id,"name":"Production","clusterId":cluster_id,"namespace":format!("k1ss-{}", id.simple()),
                "overrides":{},
                "secretBindings":[{"componentId":component,"variable":"NPM_TOKEN","secretId":secret,"build":build}]
            })
        });
        let snapshot = serde_json::json!({
            "name":"Hôtel Vaulnaire","description":"",
            "components":[{"id":component,"name":"api","kind":"service","image":null,"replicas":1,
                "git":{"repository":"vaulnaire","branch":"main","context":".","dockerfile":"Dockerfile"}}],
            "environments":environments
        });
        let _: Configuration = serde_json::from_value(snapshot.clone())?;
        revision::ActiveModel {
            application_id: Set(app),
            number: Set(1),
            snapshot: Set(snapshot.to_string()),
            author_id: Set(None),
            created_at: Set(time),
        }
        .insert(&tx)
        .await?;
        for target in [built, runtime_only] {
            environment::ActiveModel {
                id: Set(target),
                application_id: Set(app),
                cluster_id: Set(cluster_id),
                namespace: Set(format!("k1ss-{}", target.simple())),
                suspended: Set(false),
            }
            .insert(&tx)
            .await?;
            let plan = serde_json::json!({
                "environment":target,"namespace":format!("k1ss-{}", target.simple()),"workloads":[],
                "bindings":[{"component":component,"variable":"NPM_TOKEN","secret":secret,"version":1}]
            });
            operation::ActiveModel {
                id: Set(Uuid::new_v4()),
                environment_id: Set(target),
                application_id: Set(app),
                revision: Set(1),
                release_id: Set(None),
                plan: Set(plan.to_string()),
                phase: Set("succeeded".into()),
                error: Set(None),
                created_at: Set(time),
                updated_at: Set(time),
            }
            .insert(&tx)
            .await?;
        }

        queue_secret_rotation(&tx, app, secret, 2).await?;

        let count = |target: Uuid| {
            operation::Entity::find()
                .filter(operation::Column::EnvironmentId.eq(target))
                .count(&tx)
        };
        // Fail closed: the runtime copy of a build and runtime binding is
        // redeployed with the new version at once.
        assert_eq!(count(built).await?, 2);
        assert_eq!(count(runtime_only).await?, 2);
        Ok(())
    }
}
