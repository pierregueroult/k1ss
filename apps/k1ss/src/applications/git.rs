use std::{
    collections::BTreeMap,
    path::{Component, Path},
    time::Duration,
};

use anyhow::{Result, ensure};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, entity::prelude::DateTimeUtc, sea_query::OnConflict,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::time::interval;
use uuid::Uuid;

use super::{
    BuildInput, Configuration, Error, InputKind, configuration::build_inputs, deployment,
    secrets::BuildMode,
};
use crate::{
    builds::queue::Wake,
    database::entity::{
        application as app, application_build as build, application_deployment_operation as op,
        application_environment as env, application_revision as rev, application_secret as secret,
    },
    repositories,
};

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Source {
    repository: String,
    branch: String,
    context: String,
    dockerfile: String,
}

impl Source {
    pub(super) fn validate(&self) -> Result<(), Error> {
        if !repositories::valid_name(&self.repository)
            || !repositories::valid_branch(&self.branch)
            || self.context != "." && !relative(&self.context)
            || !relative(&self.dockerfile)
        {
            return Err(Error::Invalid(
                "Invalid Git repository, branch or Dockerfile path",
            ));
        }
        Ok(())
    }
}

pub(super) fn relative(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 240
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
        && Path::new(value)
            .components()
            .all(|segment| matches!(segment, Component::Normal(_)))
}

pub(super) struct Artifact {
    pub(super) commit: String,
    pub(super) image: String,
}

/// What a queued build needs, read again from the current configuration when
/// the build starts.
pub(crate) struct BuildSpec {
    pub(crate) application: Uuid,
    pub(crate) component: Uuid,
    pub(crate) environment: Uuid,
    pub(crate) cluster: Uuid,
    pub(crate) repository: String,
    pub(crate) commit: String,
    pub(crate) context: String,
    pub(crate) dockerfile: String,
    pub(crate) inputs: Vec<BuildInput>,
}

/// One build input as it enters the build identity: a secret, or a database
/// URL that embeds one, counts by its ID and version, never by its value.
#[derive(Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
enum IdentityInput<'a> {
    Plain {
        name: &'a str,
        value: &'a str,
    },
    Secret {
        name: &'a str,
        id: Uuid,
        version: i32,
        mode: BuildMode,
    },
    DatabaseUrl {
        name: &'a str,
        id: Uuid,
        version: i32,
        user: &'a str,
        host: &'a str,
        database: &'a str,
    },
}

impl<'a> From<&'a BuildInput> for IdentityInput<'a> {
    fn from(input: &'a BuildInput) -> Self {
        match &input.kind {
            InputKind::Plain(value) => Self::Plain {
                name: &input.name,
                value,
            },
            InputKind::Secret { id, version, mode } => Self::Secret {
                name: &input.name,
                id: *id,
                version: *version,
                mode: *mode,
            },
            InputKind::DatabaseUrl {
                id,
                version,
                user,
                host,
                database,
            } => Self::DatabaseUrl {
                name: &input.name,
                id: *id,
                version: *version,
                user,
                host,
                database,
            },
        }
    }
}

/// The build ID: SHA-256 over the application, the source, the commit and the
/// build inputs. Without build inputs it is the identity builds had before
/// build inputs existed, so that upgrading reuses their images.
pub(super) fn identity(
    app: Uuid,
    source: &Source,
    commit: &str,
    inputs: &[BuildInput],
) -> Result<String, serde_json::Error> {
    let encoded = if inputs.is_empty() {
        serde_json::to_vec(&(app, source, commit))?
    } else {
        let inputs: Vec<IdentityInput<'_>> = inputs.iter().map(IdentityInput::from).collect();
        serde_json::to_vec(&(app, source, commit, inputs))?
    };
    Ok(hex(&Sha256::digest(encoded)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether `id` has the shape of a build identity.
pub(crate) fn valid_build_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) async fn run(db: DatabaseConnection, wake: Wake) {
    let store = repositories::Store::new(Path::new(crate::path::DATA_DIR).join("repositories"));
    let mut timer = interval(Duration::from_secs(12));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        if let Err(error) = tick(&db, &store, &wake).await {
            eprintln!("Git deployment reconciliation failed: {error:#}");
        }
    }
}

async fn secret_versions(db: &impl ConnectionTrait, app: Uuid) -> Result<BTreeMap<Uuid, i32>> {
    Ok(secret::Entity::find()
        .filter(secret::Column::ApplicationId.eq(app))
        .all(db)
        .await?
        .into_iter()
        .map(|secret| (secret.id, secret.version))
        .collect())
}

/// The components of `target` built from Git: an image override replaces the
/// build.
fn built_components<'a>(
    config: &'a Configuration,
    target: &'a super::configuration::Environment,
) -> impl Iterator<Item = (Uuid, &'a Source)> {
    config.components.iter().filter_map(|component| {
        component
            .git
            .as_ref()
            .filter(|_| {
                target
                    .overrides
                    .get(&component.id)
                    .is_none_or(|value| value.image.is_none())
            })
            .map(|source| (component.id, source))
    })
}

async fn tick(db: &DatabaseConnection, store: &repositories::Store, wake: &Wake) -> Result<()> {
    for application in app::Entity::find().all(db).await? {
        let Some(snapshot) = rev::Entity::find_by_id((application.id, application.generation))
            .one(db)
            .await?
        else {
            continue;
        };
        let config: Configuration = serde_json::from_str(&snapshot.snapshot)?;
        if !config
            .components
            .iter()
            .any(|component| component.git.is_some())
        {
            continue;
        }
        let versions = secret_versions(db, application.id).await?;
        for environment in env::Entity::find()
            .filter(env::Column::ApplicationId.eq(application.id))
            .filter(env::Column::Suspended.eq(false))
            .all(db)
            .await?
        {
            let Some(target) = config
                .environments
                .iter()
                .find(|target| target.id == environment.id)
            else {
                continue;
            };
            let mut artifacts = BTreeMap::new();
            let mut waiting = false;
            for (component, source) in built_components(&config, target) {
                let inputs = build_inputs(&config, target.id, component, &versions);
                let requester = Requester {
                    app: application.id,
                    environment: target.id,
                    component,
                };
                match artifact(db, store, wake, &requester, source, &inputs).await? {
                    Some(artifact) => {
                        artifacts.insert(component, artifact);
                    }
                    None => waiting = true,
                }
            }
            if waiting || artifacts.is_empty() {
                continue;
            }

            let tx = crate::database::begin_write(db).await?;
            let history = op::Entity::find().filter(op::Column::EnvironmentId.eq(target.id));
            if history
                .clone()
                .filter(op::Column::Phase.is_in(["resolving", "applying", "verifying"]))
                .one(&tx)
                .await?
                .is_some()
            {
                continue;
            }
            let applied = history
                .clone()
                .filter(op::Column::Phase.eq("succeeded"))
                .order_by_desc(op::Column::CreatedAt)
                .one(&tx)
                .await?;
            let recent = history
                .order_by_desc(op::Column::CreatedAt)
                .limit(30)
                .all(&tx)
                .await?;
            let mut observed = false;
            for item in recent {
                if deployment::git_matches(&item.plan, &artifacts)?
                    && let Some(previous) = rev::Entity::find_by_id((application.id, item.revision))
                        .one(&tx)
                        .await?
                {
                    let previous = serde_json::from_str(&previous.snapshot)?;
                    if deployment::reconciliation::effective(&previous, target.id)
                        == deployment::reconciliation::effective(&config, target.id)
                    {
                        observed = true;
                        break;
                    }
                }
            }
            if observed {
                continue;
            }
            match deployment::enqueue_with_artifacts(
                &tx,
                application.id,
                target.id,
                application.generation,
                applied.as_ref(),
                &artifacts,
            )
            .await
            {
                Ok(_) => tx.commit().await?,
                Err(Error::Invalid(_) | Error::Conflict(_) | Error::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

/// The environment and component that ask for a build.
struct Requester {
    app: Uuid,
    environment: Uuid,
    component: Uuid,
}

/// The ready image of the build of `source` at the head of its branch, or
/// `None` while it is queued, building or failed. A build that does not exist
/// yet is queued.
async fn artifact(
    db: &DatabaseConnection,
    store: &repositories::Store,
    wake: &Wake,
    requester: &Requester,
    source: &Source,
    inputs: &[BuildInput],
) -> Result<Option<Artifact>> {
    let path = store.path(&source.repository);
    let mut command = repositories::command();
    command
        .arg("--git-dir")
        .arg(&path)
        .args(["rev-parse", "--verify", "--end-of-options"])
        .arg(format!("refs/heads/{}^{{commit}}", source.branch));
    let Ok(commit) = repositories::git_output(&mut command).await else {
        return Ok(None);
    };
    let commit = String::from_utf8(commit)?.trim().to_owned();
    ensure!(
        matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid commit identity"
    );
    let id = identity(requester.app, source, &commit, inputs)?;
    if let Some(existing) = build::Entity::find_by_id(&id).one(db).await? {
        return Ok((existing.phase == "ready")
            .then_some(existing.image)
            .flatten()
            .map(|image| Artifact { image, commit }));
    }
    // Several environments may ask for the same build in one pass: the first
    // insert wins, the others leave it alone.
    let inserted = build::Entity::insert(build::ActiveModel {
        id: Set(id),
        application_id: Set(requester.app),
        repository: Set(source.repository.clone()),
        commit_hash: Set(commit),
        phase: Set("queued".into()),
        image: Set(None),
        updated_at: Set(deployment::now()),
        component_id: Set(Some(requester.component)),
        environment_id: Set(Some(requester.environment)),
        error: Set(None),
        started_at: Set(None),
        finished_at: Set(None),
    })
    .on_conflict(
        OnConflict::column(build::Column::Id)
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    if inserted > 0 {
        wake.wake();
    }
    Ok(None)
}

/// The configuration a build was queued for: the recorded environment and
/// component first, then any other pair of the current configuration with the
/// same identity. A configuration that changed since gives none.
pub(crate) async fn spec(
    db: &DatabaseConnection,
    record: &build::Model,
) -> Result<BuildSpec, Error> {
    const CHANGED: Error =
        Error::Conflict("The application configuration changed since this build was queued");
    let application = app::Entity::find_by_id(record.application_id)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let snapshot = rev::Entity::find_by_id((application.id, application.generation))
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let config: Configuration = serde_json::from_str(&snapshot.snapshot)?;
    let versions = secret_versions(db, application.id)
        .await
        .map_err(|_| Error::Conflict("The application secrets are unavailable"))?;
    let mut candidates = Vec::new();
    for target in &config.environments {
        for (component, source) in built_components(&config, target) {
            let recorded =
                record.environment_id == Some(target.id) && record.component_id == Some(component);
            candidates.push((!recorded, target, component, source));
        }
    }
    candidates.sort_by_key(|(other, ..)| *other);
    for (_, target, component, source) in candidates {
        if source.repository != record.repository {
            continue;
        }
        let inputs = build_inputs(&config, target.id, component, &versions);
        if identity(application.id, source, &record.commit_hash, &inputs)? == record.id {
            return Ok(BuildSpec {
                application: application.id,
                component,
                environment: target.id,
                cluster: target.cluster_id,
                repository: source.repository.clone(),
                commit: record.commit_hash.clone(),
                context: source.context.clone(),
                dockerfile: source.dockerfile.clone(),
                inputs,
            });
        }
    }
    Err(CHANGED)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BuildSummary {
    id: String,
    component: Option<Uuid>,
    repository: String,
    commit: String,
    phase: String,
    image: Option<String>,
    /// Omitted when the build has no error or the reader may not see build
    /// output (members): an error can quote a Dockerfile or BuildKit line.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    started_at: Option<DateTimeUtc>,
    finished_at: Option<DateTimeUtc>,
}

/// The latest builds of `app`; `errors` says whether the reader may see
/// their error messages, which follow the build log permission.
pub(crate) async fn history(
    db: &DatabaseConnection,
    app: Uuid,
    errors: bool,
) -> Result<Vec<BuildSummary>, Error> {
    Ok(build::Entity::find()
        .filter(build::Column::ApplicationId.eq(app))
        .order_by_desc(build::Column::UpdatedAt)
        .limit(30)
        .all(db)
        .await?
        .into_iter()
        .map(|build| BuildSummary {
            id: build.id,
            component: build.component_id,
            repository: build.repository,
            commit: build.commit_hash,
            phase: build.phase,
            image: build.image,
            error: build.error.filter(|_| errors),
            started_at: build.started_at,
            finished_at: build.finished_at,
        })
        .collect())
}

/// A Git application with a real repository, for the build tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::{
        path::{Path, PathBuf},
        process::Command,
    };

    use anyhow::{Context, Result, ensure};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection};
    use uuid::Uuid;

    use crate::{
        database::entity::{
            application, application_environment, application_revision, application_secret, cluster,
        },
        repositories,
    };

    pub(crate) const REPOSITORY: &str = "vaulnaire";

    pub(crate) struct Fixture {
        pub(crate) app: Uuid,
        pub(crate) environment: Uuid,
        pub(crate) component: Uuid,
        pub(crate) cluster: Uuid,
        pub(crate) secret: Uuid,
        pub(crate) commit: String,
        pub(crate) store: repositories::Store,
        work: PathBuf,
    }

    fn git(directory: &Path, arguments: &[&str]) -> Result<String> {
        let output = Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
            .args(arguments)
            .current_dir(directory)
            .output()?;
        ensure!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    impl Fixture {
        /// Commits `files` on `main` and pushes them to the bare repository.
        pub(crate) fn commit(&self, files: &[(&str, &[u8])]) -> Result<String> {
            for (name, contents) in files {
                let path = self.work.join(name);
                std::fs::create_dir_all(path.parent().context("file path")?)?;
                std::fs::write(path, contents)?;
            }
            git(&self.work, &["add", "."])?;
            git(&self.work, &["commit", "-q", "-m", "change"])?;
            git(&self.work, &["push", "-q", "origin", "main"])?;
            git(&self.work, &["rev-parse", "HEAD"])
        }
    }

    /// An application whose component `api` builds `vaulnaire` on `main`, with
    /// one environment. `binding` binds the secret `NPM_TOKEN` with these
    /// `(build, runtime)` flags.
    pub(crate) async fn git_application(
        db: &DatabaseConnection,
        root: &Path,
        files: &[(&str, &[u8])],
        binding: Option<(bool, bool)>,
    ) -> Result<Fixture> {
        let store_root = root.join("repositories");
        std::fs::create_dir_all(&store_root)?;
        let bare = store_root.join(format!("{REPOSITORY}.git"));
        git(
            root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                &bare.to_string_lossy(),
            ],
        )?;
        let work = root.join("work");
        std::fs::create_dir_all(&work)?;
        git(&work, &["init", "-q", "-b", "main"])?;
        git(&work, &["remote", "add", "origin", &bare.to_string_lossy()])?;
        let (app, environment, component, cluster_id, secret) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let mut fixture = Fixture {
            app,
            environment,
            component,
            cluster: cluster_id,
            secret,
            commit: String::new(),
            store: repositories::Store::new(store_root),
            work,
        };
        fixture.commit = fixture.commit(files)?;
        let time = super::deployment::now();
        cluster::ActiveModel {
            id: Set(cluster_id),
            name: Set("Lab".into()),
            network_slot: Set(0),
            version: Set("test".into()),
            created_at: Set(time),
            ..Default::default()
        }
        .insert(db)
        .await?;
        application::ActiveModel {
            id: Set(app),
            generation: Set(1),
            created_at: Set(time),
            ..Default::default()
        }
        .insert(db)
        .await?;
        let bindings = binding.map_or_else(Vec::new, |(build, runtime)| {
            vec![serde_json::json!({
                "componentId": component, "variable": "NPM_TOKEN", "secretId": secret,
                "build": build, "runtime": runtime
            })]
        });
        let namespace = format!("k1ss-{}", environment.simple());
        let snapshot = serde_json::json!({
            "name": "Hôtel Vaulnaire", "description": "",
            "components": [{"id": component, "name": "api", "kind": "service", "image": null,
                "replicas": 1,
                "git": {"repository": REPOSITORY, "branch": "main", "context": ".",
                    "dockerfile": "Dockerfile"}}],
            "environments": [{"id": environment, "name": "Production", "clusterId": cluster_id,
                "namespace": namespace, "overrides": {}, "secretBindings": bindings}]
        });
        let _: super::Configuration = serde_json::from_value(snapshot.clone())?;
        application_revision::ActiveModel {
            application_id: Set(app),
            number: Set(1),
            snapshot: Set(snapshot.to_string()),
            author_id: Set(None),
            created_at: Set(time),
        }
        .insert(db)
        .await?;
        application_environment::ActiveModel {
            id: Set(environment),
            application_id: Set(app),
            cluster_id: Set(cluster_id),
            namespace: Set(namespace),
            suspended: Set(false),
        }
        .insert(db)
        .await?;
        if binding.is_some() {
            application_secret::ActiveModel {
                id: Set(secret),
                application_id: Set(app),
                environment_id: Set(None),
                name: Set("NPM token".into()),
                version: Set(1),
                ciphertext: Set("unused".into()),
                updated_at: Set(time),
            }
            .insert(db)
            .await?;
        }
        Ok(fixture)
    }

    /// Runs one pass of the Git loop.
    pub(crate) async fn tick(db: &DatabaseConnection, fixture: &Fixture) -> Result<()> {
        super::tick(db, &fixture.store, &crate::builds::queue::Wake::default()).await
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, ActiveValue::Set, PaginatorTrait, TransactionTrait};

    use super::*;
    use crate::database::{self, entity::application_secret};

    fn source() -> Source {
        Source {
            repository: "vaulnaire".into(),
            branch: "main".into(),
            context: ".".into(),
            dockerfile: "Dockerfile".into(),
        }
    }

    fn config(variables: serde_json::Value, bindings: serde_json::Value) -> Configuration {
        serde_json::from_value(serde_json::json!({
            "name": "Hôtel Vaulnaire", "description": "",
            "components": [{"id": "7b1f6e2d-3c4a-4d9e-8f0b-2a3b4c5d6e7f", "name": "api",
                "kind": "service", "image": null, "replicas": 1,
                "git": {"repository": "vaulnaire", "branch": "main", "context": ".",
                    "dockerfile": "Dockerfile"}}],
            "environments": [{"id": "3f1c7a52-8d4e-4b6a-9c21-5e7f0a1b2c3d", "name": "Production",
                "clusterId": "6a0e5d1c-2b3f-4c8d-9e7a-1f2b3c4d5e6f",
                "namespace": "k1ss-production", "overrides": {},
                "variables": variables, "secretBindings": bindings}]
        }))
        .expect("configuration")
    }

    fn id_of(config: &Configuration, versions: &BTreeMap<Uuid, i32>) -> String {
        let environment = config.environments[0].id;
        let component = config.components[0].id;
        let inputs = build_inputs(config, environment, component, versions);
        identity(Uuid::nil(), &source(), &"a".repeat(40), &inputs).expect("identity")
    }

    const API: &str = "7b1f6e2d-3c4a-4d9e-8f0b-2a3b4c5d6e7f";
    const SECRET: &str = "8c2a7f3e-4d5b-4e0f-9a1c-3b4c5d6e7f80";

    #[test]
    fn build_identity_ignores_runtime_only_changes() {
        let versions = BTreeMap::from([(SECRET.parse().expect("uuid"), 1)]);
        let base = config(
            serde_json::json!([{"componentId": API, "name": "MODE", "value": "a"}]),
            serde_json::json!([{"componentId": API, "variable": "DATABASE_URL", "secretId": SECRET}]),
        );
        let changed = config(
            serde_json::json!([{"componentId": API, "name": "MODE", "value": "b"},
                {"componentId": API, "name": "EXTRA", "value": "c"}]),
            serde_json::json!([{"componentId": API, "variable": "OTHER_URL", "secretId": SECRET}]),
        );
        let rotated = BTreeMap::from([(SECRET.parse().expect("uuid"), 2)]);
        assert_eq!(id_of(&base, &versions), id_of(&changed, &versions));
        assert_eq!(id_of(&base, &versions), id_of(&base, &rotated));
        // Without build inputs the identity is the one of earlier builds.
        let legacy = hex(&Sha256::digest(
            serde_json::to_vec(&(Uuid::nil(), source(), &"a".repeat(40))).expect("json"),
        ));
        assert_eq!(id_of(&base, &versions), legacy);
    }

    #[test]
    fn build_identity_changes_with_build_inputs() {
        let versions = BTreeMap::from([(SECRET.parse().expect("uuid"), 1)]);
        let plain = |value: &str| {
            config(
                serde_json::json!([{"componentId": API, "name": "GREETING", "value": value,
                    "build": true, "runtime": false}]),
                serde_json::json!([]),
            )
        };
        let secret = |mode: &str| {
            config(
                serde_json::json!([]),
                serde_json::json!([{"componentId": API, "variable": "NPM_TOKEN", "secretId": SECRET,
                    "build": true, "buildMode": mode}]),
            )
        };
        let none = config(serde_json::json!([]), serde_json::json!([]));
        let ids = [
            id_of(&none, &versions),
            id_of(&plain("hello"), &versions),
            id_of(&plain("bonjour"), &versions),
            id_of(&secret("secret"), &versions),
            id_of(&secret("argument"), &versions),
            id_of(
                &secret("secret"),
                &BTreeMap::from([(SECRET.parse().expect("uuid"), 2)]),
            ),
        ];
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
        assert!(ids.iter().all(|id| valid_build_id(id)));
    }

    #[tokio::test]
    async fn tick_queues_one_build_per_identity() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let fixture = testing::git_application(
            &db,
            directory.path(),
            &[("Dockerfile", b"FROM scratch\n")],
            None,
        )
        .await?;
        testing::tick(&db, &fixture).await?;
        testing::tick(&db, &fixture).await?;
        let builds = build::Entity::find().all(&db).await?;
        assert_eq!(builds.len(), 1);
        assert_eq!(builds[0].phase, "queued");
        assert_eq!(builds[0].commit_hash, fixture.commit);
        assert_eq!(builds[0].component_id, Some(fixture.component));
        assert_eq!(builds[0].environment_id, Some(fixture.environment));
        Ok(())
    }

    #[tokio::test]
    async fn rotating_a_build_and_runtime_secret_redeploys_then_rebuilds() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let fixture = testing::git_application(
            &db,
            directory.path(),
            &[("Dockerfile", b"FROM scratch\n")],
            Some((true, true)),
        )
        .await?;
        testing::tick(&db, &fixture).await?;
        let first = build::Entity::find().all(&db).await?;
        assert_eq!(first.len(), 1);
        let time = deployment::now();
        let plan = serde_json::json!({
            "environment": fixture.environment, "namespace": "k1ss-production", "workloads": [],
            "bindings": [{"component": fixture.component, "variable": "NPM_TOKEN",
                "secret": fixture.secret, "version": 1}]
        });
        op::ActiveModel {
            id: Set(Uuid::new_v4()),
            environment_id: Set(fixture.environment),
            application_id: Set(fixture.app),
            revision: Set(1),
            release_id: Set(None),
            plan: Set(plan.to_string()),
            phase: Set("succeeded".into()),
            error: Set(None),
            created_at: Set(time),
            updated_at: Set(time),
        }
        .insert(&db)
        .await?;

        let tx = db.begin().await?;
        deployment::queue_secret_rotation(&tx, fixture.app, fixture.secret, 2).await?;
        application_secret::ActiveModel {
            id: Set(fixture.secret),
            version: Set(2),
            ..Default::default()
        }
        .update(&tx)
        .await?;
        tx.commit().await?;
        let redeploys = op::Entity::find()
            .filter(op::Column::EnvironmentId.eq(fixture.environment))
            .count(&db)
            .await?;
        assert_eq!(redeploys, 2, "the runtime copy is redeployed at once");

        testing::tick(&db, &fixture).await?;
        let builds = build::Entity::find().all(&db).await?;
        assert_eq!(builds.len(), 2, "the new version is built");
        assert!(builds.iter().all(|build| build.phase == "queued"));
        Ok(())
    }
}
