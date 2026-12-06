use std::{
    collections::BTreeMap,
    path::{Component, Path},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    io::AsyncReadExt,
    time::{interval, timeout},
};
use uuid::Uuid;

use super::{Configuration, Error, deployment};
use crate::{
    database::entity::{
        application as app, application_build as build, application_deployment_operation as op,
        application_environment as env, application_revision as rev,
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
            || self.branch.is_empty()
            || self.branch.len() > 200
            || self.branch.contains("..")
            || self.branch.split('/').any(|part| {
                part.is_empty()
                    || part.starts_with('.')
                    || part.ends_with('.')
                    || part.ends_with(".lock")
            })
            || !self
                .branch
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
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

fn relative(value: &str) -> bool {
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

struct Runner {
    url: String,
    token: String,
}

impl Runner {
    fn configured() -> Option<Self> {
        let url = std::env::var("K1SS_BUILD_RUNNER_URL").ok()?;
        let token = std::env::var("K1SS_BUILD_RUNNER_TOKEN").ok()?;
        (url.starts_with("https://") && !token.trim().is_empty()).then_some(Self { url, token })
    }
}

pub(crate) async fn run(db: DatabaseConnection) {
    let Some(runner) = Runner::configured() else {
        return;
    };
    let store = repositories::Store::new(Path::new(crate::path::DATA_DIR).join("repositories"));
    let mut timer = interval(Duration::from_secs(12));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        if let Err(error) = tick(&db, &store, &runner).await {
            eprintln!("Git deployment reconciliation failed: {error:#}");
        }
    }
}

async fn tick(db: &DatabaseConnection, store: &repositories::Store, runner: &Runner) -> Result<()> {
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
            for component in &config.components {
                if let Some(source) = component.git.as_ref().filter(|_| {
                    target
                        .overrides
                        .get(&component.id)
                        .is_none_or(|value| value.image.is_none())
                }) {
                    let Some(artifact) =
                        artifact(db, store, runner, application.id, source).await?
                    else {
                        artifacts.clear();
                        break;
                    };
                    artifacts.insert(component.id, artifact);
                }
            }
            if artifacts.is_empty() {
                continue;
            }

            let tx = db.begin().await?;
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

async fn artifact(
    db: &DatabaseConnection,
    store: &repositories::Store,
    runner: &Runner,
    app: Uuid,
    source: &Source,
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
    let id: String = Sha256::digest(serde_json::to_vec(&(app, source, &commit))?)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let existing = build::Entity::find_by_id(&id).one(db).await?;
    if let Some(existing) = existing.as_ref() {
        if existing.phase == "ready" {
            return Ok(existing
                .image
                .clone()
                .map(|image| Artifact { image, commit }));
        }
        if existing.phase == "failed" {
            return Ok(None);
        }
    }
    let record = if let Some(existing) = existing {
        existing
    } else {
        build::ActiveModel {
            id: Set(id.clone()),
            application_id: Set(app),
            repository: Set(source.repository.clone()),
            commit_hash: Set(commit.clone()),
            phase: Set("building".into()),
            image: Set(None),
            updated_at: Set(super::deployment::now()),
        }
        .insert(db)
        .await?
    };
    let result = publish(&path, runner, source, &commit, &id).await;
    let mut update = record.into_active_model();
    update.updated_at = Set(super::deployment::now());
    match result {
        Ok(image) => {
            update.phase = Set("ready".to_owned());
            update.image = Set(Some(image.clone()));
            update.update(db).await?;
            Ok(Some(Artifact { image, commit }))
        }
        Err(_) => {
            update.phase = Set("failed".to_owned());
            update.update(db).await?;
            Ok(None)
        }
    }
}

async fn publish(
    path: &Path,
    runner: &Runner,
    source: &Source,
    commit: &str,
    id: &str,
) -> Result<String> {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let mut command = repositories::command();
    command
        .arg("--git-dir")
        .arg(path)
        .args(["archive", "--format=tar", commit])
        .stdout(std::process::Stdio::piped());
    let mut child = command.spawn()?;
    let mut out = child
        .stdout
        .take()
        .context("Git archive stdout is unavailable")?
        .take(LIMIT + 1);
    let mut archive = Vec::new();
    timeout(Duration::from_secs(20), out.read_to_end(&mut archive)).await??;
    ensure!(
        archive.len() as u64 <= LIMIT && child.wait().await?.success(),
        "Git archive exceeds its size limit or failed"
    );
    let url = runner.url.clone();
    let token = runner.token.clone();
    let dockerfile = source.dockerfile.clone();
    let context = source.context.clone();
    let commit = commit.to_owned();
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        #[derive(Deserialize)]
        struct ResultBody {
            image: String,
        }
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .https_only(true)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(180)))
                .build(),
        );
        let reply: ResultBody = agent
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/x-tar")
            .header("X-K1ss-Commit", commit)
            .header("X-K1ss-Context", context)
            .header("X-K1ss-Dockerfile", dockerfile)
            .header("Idempotency-Key", id)
            .send(&archive)?
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()?;
        ensure!(
            reply.image.contains("@sha256:"),
            "Build runner must publish an immutable image"
        );
        deployment::registry::resolve(&reply.image)
    })
    .await?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BuildSummary {
    repository: String,
    commit: String,
    phase: String,
    image: Option<String>,
}

pub(crate) async fn history(
    db: &DatabaseConnection,
    app: Uuid,
) -> Result<Vec<BuildSummary>, Error> {
    Ok(build::Entity::find()
        .filter(build::Column::ApplicationId.eq(app))
        .order_by_desc(build::Column::UpdatedAt)
        .limit(30)
        .all(db)
        .await?
        .into_iter()
        .map(|build| BuildSummary {
            repository: build.repository,
            commit: build.commit_hash,
            phase: build.phase,
            image: build.image,
        })
        .collect())
}
