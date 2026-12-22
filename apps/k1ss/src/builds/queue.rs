//! The persistent build queue.
//!
//! The Git loop records a `queued` row per build identity; this queue claims
//! them oldest first and runs at most `concurrency` of them, a setting read
//! again before each start. A build archives its commit, waits for the builder
//! of its cluster, loads its secrets and drives buildctl. Its log is written to
//! `DATA_DIR/builds/<id>.log`; a `ready` build is deployed by the Git loop.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, ErrorKind, Read, Seek, SeekFrom},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, entity::prelude::DateTimeUtc,
};
use serde::Serialize;
use tokio::{
    sync::Notify,
    task::{self, JoinError, JoinSet},
};
use uuid::Uuid;

use super::{
    buildctl::{self, BuildFailure, Limits, Request},
    builder::Builders,
    log::LogSink,
    registry_service, settings, source,
};
use crate::{
    applications::{
        Error,
        git::{self, valid_build_id},
        secrets,
    },
    database::entity::application_build as build,
    repositories,
};

pub(crate) const RESTARTED: &str = "The controller restarted during the build";
const STOPPED: &str = "The build stopped unexpectedly";
/// How many times the end of a build is written before giving up.
const FINISH_ATTEMPTS: u32 = 3;
/// The stored log stops growing there; its tail is kept behind a marker.
const LOG_CAP: u64 = 8 * 1024 * 1024;
/// The most log bytes one request returns.
const LOG_PAGE: u64 = 256 * 1024;
/// The longest error kept on a failed build.
const MAX_ERROR_BYTES: usize = 8 * 1024;
/// How often the queue looks for work without being woken.
const POLL: Duration = Duration::from_secs(5);

/// Tells the queue that a build was queued, so that it starts without waiting
/// for its next poll.
#[derive(Clone, Default)]
pub(crate) struct Wake(Arc<Notify>);

impl Wake {
    pub(crate) fn wake(&self) {
        self.0.notify_one();
    }
}

#[derive(Clone)]
pub(crate) struct Queue {
    pub(crate) db: DatabaseConnection,
    pub(crate) builders: Builders,
    pub(crate) repositories: repositories::Store,
    /// The state directory, `DATA_DIR` outside the tests.
    pub(crate) data: PathBuf,
}

/// A failed build: `logged` when the log already ends with the message.
struct Failure {
    message: String,
    logged: bool,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            logged: false,
        }
    }
}

fn now() -> DateTimeUtc {
    DateTimeUtc::from(std::time::SystemTime::now())
}

pub(crate) fn logs_dir(data: &Path) -> PathBuf {
    data.join("builds")
}

/// Fails every build that was running when the controller stopped, and
/// removes their work directories. Queued builds stay queued and start again.
/// Called before the Git loop and the queue start.
pub(crate) async fn recover(db: &impl ConnectionTrait, data: &Path) -> Result<u64, DbErr> {
    let work = logs_dir(data).join("work");
    let removed = tokio::task::spawn_blocking(move || match fs::remove_dir_all(&work) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    })
    .await;
    if let Err(error) = removed.map_err(io::Error::other).and_then(|result| result) {
        eprintln!("Failed to remove the build work directories: {error}");
    }
    let now = now();
    Ok(build::Entity::update_many()
        .set(build::ActiveModel {
            phase: Set("failed".into()),
            error: Set(Some(RESTARTED.into())),
            finished_at: Set(Some(now)),
            updated_at: Set(now),
            ..Default::default()
        })
        .filter(build::Column::Phase.eq("building"))
        .exec(db)
        .await?
        .rows_affected)
}

/// The builds in progress, with the build of each task.
#[derive(Default)]
struct Running {
    tasks: JoinSet<()>,
    builds: HashMap<task::Id, String>,
}

impl Running {
    fn len(&self) -> usize {
        self.tasks.len()
    }
}

pub(crate) async fn run(queue: Queue, wake: Wake) {
    let mut running = Running::default();
    loop {
        if let Err(error) = queue.dispatch(&mut running).await {
            eprintln!("Build queue failed: {error}");
        }
        tokio::select! {
            () = wake.0.notified() => {}
            Some(result) = running.tasks.join_next_with_id(), if !running.tasks.is_empty() => {
                queue.reap(&mut running, result).await;
            }
            () = tokio::time::sleep(POLL) => {}
        }
    }
}

impl Queue {
    /// Starts queued builds while fewer than `concurrency` run. Lowering the
    /// setting lets the running builds finish and starts none until the count
    /// is under the new value.
    async fn dispatch(&self, running: &mut Running) -> Result<(), DbErr> {
        while let Some(result) = running.tasks.try_join_next_with_id() {
            self.reap(running, result).await;
        }
        let limit = settings::load(&self.db).await?.concurrency();
        while running.len() < limit {
            let Some(record) = claim(&self.db).await? else {
                break;
            };
            let id = record.id.clone();
            let queue = self.clone();
            let handle = running
                .tasks
                .spawn(async move { queue.build(record).await });
            running.builds.insert(handle.id(), id);
        }
        Ok(())
    }

    /// Forgets a finished task. A task that panicked never recorded its end,
    /// so its build is failed here rather than left `building`.
    async fn reap(&self, running: &mut Running, result: Result<(task::Id, ()), JoinError>) {
        let task = match &result {
            Ok((task, ())) => *task,
            Err(error) => error.id(),
        };
        let Some(id) = running.builds.remove(&task) else {
            return;
        };
        if let Err(error) = result {
            eprintln!("Build task {id} failed: {error}");
            self.record(&id, Err(STOPPED.into())).await;
        }
    }

    async fn build(&self, record: build::Model) {
        let outcome = self.attempt(&record).await;
        self.record(&record.id, outcome).await;
    }

    /// Writes the end of a build, retrying a failed write so that the row
    /// does not stay `building` until the next restart.
    async fn record(&self, id: &str, outcome: Result<String, String>) {
        for attempt in 1..=FINISH_ATTEMPTS {
            match finish(&self.db, id, outcome.clone()).await {
                Ok(()) => return,
                Err(error) => {
                    eprintln!("Failed to record the end of build {id}: {error}");
                    if attempt < FINISH_ATTEMPTS {
                        tokio::time::sleep(Duration::from_secs(u64::from(attempt))).await;
                    }
                }
            }
        }
    }

    /// Runs one build with its log and work directory, both removed or closed
    /// on every path. Returns the image reference by digest.
    async fn attempt(&self, record: &build::Model) -> Result<String, String> {
        if !valid_build_id(&record.id) {
            return Err("Invalid build identity".into());
        }
        let settings = settings::load(&self.db)
            .await
            .map_err(|error| format!("Failed to read the build settings: {error}"))?;
        let (directory, id) = (logs_dir(&self.data), record.id.clone());
        let (mut sink, work) = tokio::task::spawn_blocking(move || {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(directory.join("work"))?;
            let sink = LogSink::new(&directory.join(format!("{id}.log")), Vec::new(), LOG_CAP)?;
            let work = tempfile::Builder::new()
                .prefix(&format!("{}-", &id[..16]))
                .tempdir_in(directory.join("work"))?;
            Ok::<_, io::Error>((sink, work))
        })
        .await
        .map_err(|error| format!("Failed to prepare the build: {error}"))?
        .map_err(|error| format!("Failed to prepare the build: {error}"))?;
        let outcome = self.steps(record, settings, work.path(), &mut sink).await;
        if let Err(failure) = &outcome
            && !failure.logged
        {
            let _ = sink.write_line(&format!("error: {}", failure.message));
        }
        let _ = sink.finish();
        let _ = tokio::task::spawn_blocking(move || work.close()).await;
        outcome.map_err(|failure| failure.message)
    }

    async fn steps(
        &self,
        record: &build::Model,
        settings: settings::Settings,
        work: &Path,
        sink: &mut LogSink,
    ) -> Result<String, Failure> {
        let spec = git::spec(&self.db, record)
            .await
            .map_err(|error| Failure::new(error.to_string()))?;
        let _ = sink.write_line(&format!(
            "Building {} at commit {}",
            spec.repository, spec.commit
        ));
        let archive = work.join("source.tar");
        source::archive(
            &self.repositories.path(&spec.repository),
            &spec.commit,
            &archive,
            settings.max_source_bytes(),
            settings.timeout(),
        )
        .await
        .map_err(Failure::new)?;
        let root = work.join("source");
        let unpacked = root.clone();
        tokio::task::spawn_blocking(move || {
            let result = source::extract(&archive, &unpacked);
            let _ = fs::remove_file(&archive);
            result
        })
        .await
        .map_err(|error| Failure::new(error.to_string()))?
        .map_err(Failure::new)?;
        let endpoint = self
            .builders
            .ensure(spec.cluster)
            .await
            .map_err(|error| Failure::new(error.to_string()))?;
        let inputs =
            secrets::build_values(&self.db, spec.application, spec.environment, spec.inputs)
                .await
                .map_err(Failure::new)?;
        let repository = format!(
            "{}/k1ss/{}/{}",
            registry_service::ADDRESS,
            spec.application,
            spec.component
        );
        let request = Request {
            endpoint,
            context_dir: root,
            context: spec.context,
            dockerfile: spec.dockerfile,
            image: format!("{repository}:{}", &record.id[..16]),
            inputs,
        };
        let limits = Limits {
            timeout: settings.timeout(),
        };
        let digest =
            buildctl::run(&request, &limits, sink)
                .await
                .map_err(|failure| match failure {
                    BuildFailure::Failed(message) => Failure {
                        message,
                        logged: true,
                    },
                    other => Failure::new(other.to_string()),
                })?;
        Ok(format!("{repository}@{digest}"))
    }
}

/// Marks the oldest queued build as building and returns it.
async fn claim(db: &DatabaseConnection) -> Result<Option<build::Model>, DbErr> {
    let Some(mut next) = build::Entity::find()
        .filter(build::Column::Phase.eq("queued"))
        .order_by_asc(build::Column::UpdatedAt)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let now = now();
    let claimed = build::Entity::update_many()
        .set(build::ActiveModel {
            phase: Set("building".into()),
            started_at: Set(Some(now)),
            updated_at: Set(now),
            ..Default::default()
        })
        .filter(build::Column::Id.eq(&next.id))
        .filter(build::Column::Phase.eq("queued"))
        .exec(db)
        .await?
        .rows_affected;
    if claimed == 0 {
        return Ok(None);
    }
    next.phase = "building".into();
    next.started_at = Some(now);
    next.updated_at = now;
    Ok(Some(next))
}

async fn finish(
    db: &DatabaseConnection,
    id: &str,
    outcome: Result<String, String>,
) -> Result<(), DbErr> {
    let now = now();
    let mut change = build::ActiveModel {
        finished_at: Set(Some(now)),
        updated_at: Set(now),
        ..Default::default()
    };
    match outcome {
        Ok(image) => {
            change.phase = Set("ready".into());
            change.image = Set(Some(image));
            change.error = Set(None);
        }
        Err(message) => {
            change.phase = Set("failed".into());
            change.error = Set(Some(shorten(message)));
        }
    }
    build::Entity::update_many()
        .set(change)
        .filter(build::Column::Id.eq(id))
        .filter(build::Column::Phase.eq("building"))
        .exec(db)
        .await?;
    Ok(())
}

/// Keeps the end of a long error, where buildctl reports the cause.
fn shorten(message: String) -> String {
    if message.len() <= MAX_ERROR_BYTES {
        return message;
    }
    let mut start = message.len() - MAX_ERROR_BYTES;
    while !message.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &message[start..])
}

/// Puts a failed build of `app` back in the queue. Any other phase is a
/// conflict.
pub(crate) async fn retry(db: &impl ConnectionTrait, app: Uuid, id: &str) -> Result<(), Error> {
    if !valid_build_id(id) {
        return Err(Error::NotFound);
    }
    let now = now();
    let requeued = build::Entity::update_many()
        .set(build::ActiveModel {
            phase: Set("queued".into()),
            error: Set(None),
            started_at: Set(None),
            finished_at: Set(None),
            updated_at: Set(now),
            ..Default::default()
        })
        .filter(build::Column::Id.eq(id))
        .filter(build::Column::ApplicationId.eq(app))
        .filter(build::Column::Phase.eq("failed"))
        .exec(db)
        .await?
        .rows_affected;
    if requeued == 1 {
        return Ok(());
    }
    match build::Entity::find_by_id(id)
        .filter(build::Column::ApplicationId.eq(app))
        .one(db)
        .await?
    {
        Some(_) => Err(Error::Conflict("Only a failed build can be retried")),
        None => Err(Error::NotFound),
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LogPage {
    text: String,
    next_offset: u64,
    complete: bool,
}

/// One page of the log of build `id` of `app`, from byte `offset`.
pub(crate) async fn log_page(
    db: &impl ConnectionTrait,
    data: &Path,
    app: Uuid,
    id: &str,
    offset: u64,
) -> Result<LogPage, Error> {
    if !valid_build_id(id) {
        return Err(Error::NotFound);
    }
    let record = build::Entity::find_by_id(id)
        .filter(build::Column::ApplicationId.eq(app))
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let finished = matches!(record.phase.as_str(), "ready" | "failed");
    let path = logs_dir(data).join(format!("{}.log", record.id));
    tokio::task::spawn_blocking(move || read_log(&path, offset, finished))
        .await
        .map_err(|_| Error::Conflict("The build log is unavailable"))?
        .map_err(|_| Error::Conflict("The build log is unavailable"))
}

/// Reads at most [`LOG_PAGE`] bytes of the log at `path` from `offset` and
/// cuts them at a character boundary. `nextOffset` counts the bytes returned;
/// the log is complete once the build finished and every byte was read.
fn read_log(path: &Path, offset: u64, finished: bool) -> io::Result<LogPage> {
    let empty = |next_offset| LogPage {
        text: String::new(),
        next_offset,
        complete: finished,
    };
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(empty(offset)),
        Err(error) => return Err(error),
    };
    let size = file.metadata()?.len();
    if offset >= size {
        return Ok(empty(offset));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(LOG_PAGE).read_to_end(&mut bytes)?;
    let at_end = offset + bytes.len() as u64 >= size;
    // An offset inside a character starts at the next one.
    let skipped = bytes
        .iter()
        .take(3)
        .take_while(|byte| (0x80..0xc0).contains(*byte))
        .count();
    let body = &bytes[skipped..];
    let (text, consumed) = match std::str::from_utf8(body) {
        Ok(text) => (text.to_owned(), body.len()),
        // A character cut by the page end, or still being written.
        Err(error) if error.error_len().is_none() && !(at_end && finished) => {
            let valid = error.valid_up_to();
            (String::from_utf8_lossy(&body[..valid]).into_owned(), valid)
        }
        Err(_) => (String::from_utf8_lossy(body).into_owned(), body.len()),
    };
    let next_offset = offset + (skipped + consumed) as u64;
    Ok(LogPage {
        text,
        next_offset,
        complete: finished && next_offset >= size,
    })
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    use super::*;
    use crate::{
        applications::{
            BuildInput, InputKind,
            git::testing::{self, Fixture},
            secrets::BuildMode,
        },
        database,
    };

    fn queue(db: &DatabaseConnection, fixture: &Fixture, data: &Path) -> Queue {
        Queue {
            db: db.clone(),
            builders: Builders::default(),
            repositories: fixture.store.clone(),
            data: data.to_path_buf(),
        }
    }

    async fn only_build(db: &DatabaseConnection) -> anyhow::Result<build::Model> {
        let mut builds = build::Entity::find().all(db).await?;
        anyhow::ensure!(builds.len() == 1, "expected one build, got {builds:?}");
        Ok(builds.remove(0))
    }

    fn row(app: Uuid, phase: &str) -> build::ActiveModel {
        build::ActiveModel {
            id: Set(format!("{:064x}", rand_id())),
            application_id: Set(app),
            repository: Set(testing::REPOSITORY.into()),
            commit_hash: Set("a".repeat(40)),
            phase: Set(phase.into()),
            image: Set(None),
            updated_at: Set(now()),
            component_id: Set(None),
            environment_id: Set(None),
            error: Set(None),
            started_at: Set(None),
            finished_at: Set(None),
        }
    }

    fn rand_id() -> u128 {
        Uuid::new_v4().as_u128()
    }

    #[tokio::test]
    async fn interrupted_builds_fail_on_startup() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let fixture = testing::git_application(
            &db,
            directory.path(),
            &[("Dockerfile", b"FROM scratch\n")],
            None,
        )
        .await?;
        let mut ids = Vec::new();
        for phase in ["queued", "building", "ready", "failed"] {
            ids.push(row(fixture.app, phase).insert(&db).await?.id);
        }
        let data = directory.path().join("data");
        let leftover = logs_dir(&data).join("work").join("0123456789abcdef-x");
        fs::create_dir_all(&leftover)?;
        fs::write(leftover.join("source.tar"), b"partial")?;
        assert_eq!(recover(&db, &data).await?, 1);
        assert!(!logs_dir(&data).join("work").exists());
        let phases: Vec<(String, Option<String>)> = {
            let mut found = Vec::new();
            for id in &ids {
                let model = build::Entity::find_by_id(id).one(&db).await?;
                let model = model.ok_or_else(|| anyhow::anyhow!("build {id} missing"))?;
                found.push((model.phase, model.error));
            }
            found
        };
        assert_eq!(
            phases,
            [
                ("queued".to_owned(), None),
                ("failed".to_owned(), Some(RESTARTED.to_owned())),
                ("ready".to_owned(), None),
                ("failed".to_owned(), None),
            ]
        );
        assert_eq!(RESTARTED, "The controller restarted during the build");
        Ok(())
    }

    #[tokio::test]
    async fn panicked_build_does_not_stay_building() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let fixture = testing::git_application(
            &db,
            directory.path(),
            &[("Dockerfile", b"FROM scratch\n")],
            None,
        )
        .await?;
        let record = row(fixture.app, "building").insert(&db).await?;
        let queue = queue(&db, &fixture, &directory.path().join("data"));
        let mut running = Running::default();
        let handle = running
            .tasks
            .spawn(async { panic!("the build task panicked") });
        running.builds.insert(handle.id(), record.id.clone());
        let result = running
            .tasks
            .join_next_with_id()
            .await
            .ok_or_else(|| anyhow::anyhow!("no task"))?;
        queue.reap(&mut running, result).await;
        assert!(running.builds.is_empty());
        let failed = only_build(&db).await?;
        assert_eq!(failed.phase, "failed");
        assert_eq!(failed.error.as_deref(), Some(STOPPED));
        assert!(failed.finished_at.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn oversized_source_fails_with_the_limit_in_the_message() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let mut blob = vec![0; 17 * 1024 * 1024];
        getrandom::fill(&mut blob)?;
        let fixture = testing::git_application(
            &db,
            directory.path(),
            &[("Dockerfile", b"FROM scratch\n"), ("blob.bin", &blob)],
            None,
        )
        .await?;
        settings::update(
            &db,
            settings::Change {
                max_source_mib: Some(16),
                ..settings::Change::default()
            },
        )
        .await?;
        testing::tick(&db, &fixture).await?;
        let data = directory.path().join("data");
        let queue = queue(&db, &fixture, &data);
        let record = claim(&db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no build"))?;
        queue.build(record).await;
        let failed = only_build(&db).await?;
        assert_eq!(failed.phase, "failed");
        let error = failed.error.unwrap_or_default();
        assert!(error.contains("over the 16 MiB limit"), "{error}");
        assert!(
            error.starts_with("Source archive is at least 17 MiB"),
            "{error}"
        );
        assert!(failed.started_at.is_some() && failed.finished_at.is_some());
        // No truncated source is left behind.
        assert_eq!(fs::read_dir(logs_dir(&data).join("work"))?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn no_worker_fails_fast() -> anyhow::Result<()> {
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
        let data = directory.path().join("data");
        let queue = queue(&db, &fixture, &data);
        queue.builders.report_no_worker(fixture.cluster);
        let record = claim(&db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no build"))?;
        let started = std::time::Instant::now();
        queue.build(record).await;
        assert!(started.elapsed() < Duration::from_secs(5));
        let failed = only_build(&db).await?;
        assert_eq!(failed.phase, "failed");
        // The exact message: buildctl, staged under DATA_DIR, was never prepared.
        assert_eq!(
            failed.error.as_deref(),
            Some("No worker node can run the builder")
        );
        let log = fs::read_to_string(logs_dir(&data).join(format!("{}.log", failed.id)))?;
        assert!(log.contains(&format!("Building vaulnaire at commit {}", fixture.commit)));
        assert!(
            log.ends_with("error: No worker node can run the builder\n"),
            "{log}"
        );
        assert_eq!(fs::read_dir(logs_dir(&data).join("work"))?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn changed_configuration_fails_a_retried_build() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let fixture = testing::git_application(
            &db,
            directory.path(),
            &[("Dockerfile", b"FROM scratch\n")],
            None,
        )
        .await?;
        row(fixture.app, "queued").insert(&db).await?;
        let queue = queue(&db, &fixture, &directory.path().join("data"));
        let record = claim(&db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no build"))?;
        queue.build(record).await;
        let failed = only_build(&db).await?;
        assert_eq!(
            failed.error.as_deref(),
            Some("The application configuration changed since this build was queued")
        );
        Ok(())
    }

    #[tokio::test]
    async fn secret_without_version_fails_with_its_variable() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let input = BuildInput {
            name: "NPM_TOKEN".into(),
            kind: InputKind::Secret {
                id: Uuid::new_v4(),
                version: 0,
                mode: BuildMode::Secret,
            },
        };
        let Err(error) =
            secrets::build_values(&db, Uuid::new_v4(), Uuid::new_v4(), vec![input]).await
        else {
            panic!("a secret without version must fail");
        };
        assert_eq!(
            error,
            "The secret bound to NPM_TOKEN has no current version"
        );
        Ok(())
    }

    #[tokio::test]
    async fn lowering_concurrency_starts_no_new_build() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let fixture = testing::git_application(
            &db,
            directory.path(),
            &[("Dockerfile", b"FROM scratch\n")],
            None,
        )
        .await?;
        // Three commits, three builds; the builder never reports, so the
        // started builds wait for it.
        testing::tick(&db, &fixture).await?;
        fixture.commit(&[("a", b"a")])?;
        testing::tick(&db, &fixture).await?;
        fixture.commit(&[("b", b"b")])?;
        testing::tick(&db, &fixture).await?;
        let count = |phase: &'static str| {
            let db = db.clone();
            async move {
                build::Entity::find()
                    .filter(build::Column::Phase.eq(phase))
                    .all(&db)
                    .await
                    .map(|builds| builds.len())
            }
        };
        assert_eq!(count("queued").await?, 3);
        let queue = queue(&db, &fixture, &directory.path().join("data"));
        let mut running = Running::default();
        queue.dispatch(&mut running).await?;
        assert_eq!(running.len(), 2);
        assert_eq!(count("building").await?, 2);
        settings::update(
            &db,
            settings::Change {
                concurrency: Some(1),
                ..settings::Change::default()
            },
        )
        .await?;
        queue.dispatch(&mut running).await?;
        assert_eq!(running.len(), 2);
        assert_eq!(count("queued").await?, 1);
        running.tasks.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn log_endpoint_pages_by_offset() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let db = database::open(&directory.path().join("k1ss.db")).await?;
        let fixture = testing::git_application(
            &db,
            directory.path(),
            &[("Dockerfile", b"FROM scratch\n")],
            None,
        )
        .await?;
        let record = row(fixture.app, "building").insert(&db).await?;
        let data = directory.path().join("data");
        fs::create_dir_all(logs_dir(&data))?;
        let path = logs_dir(&data).join(format!("{}.log", record.id));
        fs::write(&path, "x".repeat(300 * 1024))?;

        let first = log_page(&db, &data, fixture.app, &record.id, 0).await?;
        assert_eq!(first.text.len(), 262_144);
        assert_eq!(first.next_offset, 262_144);
        assert!(!first.complete);
        let second = log_page(&db, &data, fixture.app, &record.id, first.next_offset).await?;
        assert_eq!(second.text.len(), 300 * 1024 - 262_144);
        assert_eq!(second.next_offset, 300 * 1024);
        assert!(!second.complete, "the build is still running");
        let beyond = log_page(&db, &data, fixture.app, &record.id, 1 << 40).await?;
        assert_eq!(
            beyond,
            LogPage {
                text: String::new(),
                next_offset: 1 << 40,
                complete: false
            }
        );
        // Another application, or a path-like ID, finds nothing.
        assert!(matches!(
            log_page(&db, &data, Uuid::new_v4(), &record.id, 0).await,
            Err(Error::NotFound)
        ));
        assert!(matches!(
            log_page(&db, &data, fixture.app, "../k1ss", 0).await,
            Err(Error::NotFound)
        ));
        Ok(())
    }

    #[test]
    fn log_pages_cut_at_a_character_boundary() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("build.log");
        // An "é" (two bytes) straddles the page end.
        let mut text = "x".repeat(262_143);
        text.push('é');
        text.push_str("end");
        fs::write(&path, &text)?;
        let first = read_log(&path, 0, true)?;
        assert_eq!(first.next_offset, 262_143);
        assert!(!first.complete);
        let second = read_log(&path, first.next_offset, true)?;
        assert_eq!(second.text, "éend");
        assert!(second.complete);
        // An offset inside the character starts after it.
        let inside = read_log(&path, 262_144, true)?;
        assert_eq!(inside.text, "end");
        assert_eq!(inside.next_offset, text.len() as u64);
        Ok(())
    }
}
