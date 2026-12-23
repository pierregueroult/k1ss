//! Brings a remote Agent to the controller's version: fetches the binary the
//! controller announced over the cluster transport, checks it against the
//! announced size and SHA-256, and installs it with a detached
//! `agent install`, which restarts the Agent's unit.

use std::{
    fs::{self, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::Command,
    time::timeout,
};

use super::{
    negotiation,
    state::{Answer, Failure, Hello},
};
use crate::release::{MAX_RELEASE_BYTES, RETRY_AFTER, bounded_reason};

/// Where the fetched binaries wait for their install, readable by root only.
pub(crate) const STAGING_DIR: &str = "/var/lib/k1ss-update";
/// The last install this Agent started, which outlives the restart it causes.
const ATTEMPT_FILE: &str = "attempt";
/// The unit `k1ss agent join` installs.
pub(crate) const DEFAULT_UNIT: &str = "k1ss-agent.service";
/// A fetch stops once no byte of it moved for this long, on either side, so
/// that a slow uplink still completes while a stalled peer is dropped.
pub(super) const FETCH_IDLE: Duration = Duration::from_secs(30);
/// The longest a whole fetch connection may last, however steadily it moves.
pub(super) const FETCH_LIMIT: Duration = Duration::from_secs(30 * 60);
const COPY_BUFFER: usize = 64 * 1024;
const START_DEADLINE: Duration = Duration::from_secs(30);
/// How long an install that did not restart the Agent is given before it is
/// reported as failed.
const INSTALL_GRACE: Duration = Duration::from_secs(2 * 60);

/// The binary the controller announced in `Answer::Update`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Announced {
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) size: u64,
}

impl Announced {
    /// Refuses what this Agent must not fetch: its own version, or a sum or a
    /// size no release can have.
    fn check(&self) -> Result<()> {
        ensure!(
            self.version != crate::version::VERSION,
            "k1ss {} is already running",
            self.version
        );
        ensure!(
            self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "The controller announced an invalid SHA-256 for k1ss {}",
            self.version
        );
        ensure!(
            (1..=MAX_RELEASE_BYTES).contains(&self.size),
            "The controller announced an unsupported size for k1ss {}",
            self.version
        );
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Running,
    Installing,
    Failed(String),
}

struct Attempt {
    version: String,
    /// When the attempt started, then when it ended.
    at: Instant,
    outcome: Outcome,
}

/// How an update ended without an error.
#[derive(Debug, PartialEq, Eq)]
enum Done {
    /// The install started; it restarts the Agent.
    Installing,
    /// The controller could not send the binary now: the next offer tries
    /// again, with no failure and no wait.
    Busy,
}

/// The install an Agent started, as kept in [`ATTEMPT_FILE`].
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    version: String,
    /// Seconds since the Unix epoch.
    at: u64,
}

/// The update attempts of this Agent. One runs at a time, and a version that
/// failed is tried again only after [`RETRY_AFTER`], also across the restart
/// of the Agent an install causes.
#[derive(Clone)]
pub(super) struct Updater {
    attempt: Arc<Mutex<Option<Attempt>>>,
    directory: PathBuf,
}

impl Updater {
    /// An Updater staging in `directory`, which remembers the install an
    /// earlier run started there: an Agent that runs another version than
    /// the one installed less than [`RETRY_AFTER`] ago keeps waiting before
    /// it tries that version again.
    pub(super) fn restore(directory: PathBuf, now: SystemTime, instant: Instant) -> Self {
        let attempt = match read_saved(&directory.join(ATTEMPT_FILE)) {
            Ok(saved) => saved.and_then(|saved| restored(saved, now, instant)),
            Err(error) => {
                eprintln!("K3s Agent could not read its last update attempt: {error:#}");
                None
            }
        };
        Self {
            attempt: Arc::new(Mutex::new(attempt)),
            directory,
        }
    }

    /// The failure to tell the controller, until the version is tried again.
    pub(super) fn failure(&self, now: Instant) -> Option<Failure> {
        let attempt = self.attempt.lock().unwrap_or_else(PoisonError::into_inner);
        let attempt = attempt.as_ref()?;
        let elapsed = now.saturating_duration_since(attempt.at);
        let reason = match &attempt.outcome {
            Outcome::Failed(reason) if elapsed < RETRY_AFTER => reason.clone(),
            Outcome::Installing if (INSTALL_GRACE..RETRY_AFTER).contains(&elapsed) => format!(
                "k1ss {} was installed but the Agent did not restart into it, see journalctl -u {}",
                attempt.version,
                transient_unit(&attempt.version)
            ),
            _ => return None,
        };
        Some(Failure {
            version: attempt.version.clone(),
            reason,
        })
    }

    /// Installs the announced binary in the background, unless an attempt is
    /// running or this version failed too recently. Convergence goes on
    /// meanwhile.
    pub(super) fn offer(&self, announced: Announced, unit: String) {
        // The version comes back to the controller in a failure, which it
        // refuses when invalid: such a version is not tried at all.
        if !negotiation::valid_version(&announced.version) {
            eprintln!("K3s Agent ignored an update to an invalid version");
            return;
        }
        if !self.begin(&announced.version, Instant::now()) {
            return;
        }
        let updater = self.clone();
        tokio::spawn(async move {
            let result = update(&announced, &unit, &updater.directory).await;
            if let Err(error) = &result {
                eprintln!(
                    "K3s Agent could not update to k1ss {}: {error:#}",
                    announced.version
                );
            }
            updater.finish(result, Instant::now());
        });
    }

    fn begin(&self, version: &str, now: Instant) -> bool {
        let mut attempt = self.attempt.lock().unwrap_or_else(PoisonError::into_inner);
        let busy = attempt.as_ref().is_some_and(|attempt| {
            attempt.outcome == Outcome::Running
                || (attempt.version == version
                    && now.saturating_duration_since(attempt.at) < RETRY_AFTER)
        });
        if busy {
            return false;
        }
        *attempt = Some(Attempt {
            version: version.to_owned(),
            at: now,
            outcome: Outcome::Running,
        });
        true
    }

    fn finish(&self, result: Result<Done>, now: Instant) {
        let mut attempt = self.attempt.lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = match result {
            Ok(Done::Busy) => {
                *attempt = None;
                return;
            }
            Ok(Done::Installing) => Outcome::Installing,
            Err(error) => Outcome::Failed(bounded_reason(&format!("{error:#}"))),
        };
        if let Some(attempt) = attempt.as_mut() {
            attempt.at = now;
            attempt.outcome = outcome;
        }
    }
}

/// The attempt an earlier run saved, failed if this Agent does not run its
/// version, `None` once it may be tried again.
fn restored(saved: Saved, now: SystemTime, instant: Instant) -> Option<Attempt> {
    if saved.version == crate::version::VERSION || !negotiation::valid_version(&saved.version) {
        return None;
    }
    // A time this clock cannot hold is no attempt.
    let at = UNIX_EPOCH.checked_add(Duration::from_secs(saved.at))?;
    let elapsed = now.duration_since(at).unwrap_or_default();
    (elapsed < RETRY_AFTER).then(|| Attempt {
        outcome: Outcome::Failed(format!(
            "installed k1ss {} but the Agent restarted into {}",
            saved.version,
            crate::version::VERSION
        )),
        version: saved.version,
        at: instant.checked_sub(elapsed).unwrap_or(instant),
    })
}

fn read_saved(path: &Path) -> Result<Option<Saved>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Saves the install about to start, readable by root only.
fn save(directory: &Path, version: &str, now: SystemTime) -> Result<()> {
    let saved = Saved {
        version: version.to_owned(),
        at: now.duration_since(UNIX_EPOCH)?.as_secs(),
    };
    let mut file = NamedTempFile::new_in(directory)?;
    file.as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    io::Write::write_all(&mut file, &serde_json::to_vec(&saved)?)?;
    file.as_file().sync_all()?;
    file.persist(directory.join(ATTEMPT_FILE))?;
    Ok(())
}

async fn update(announced: &Announced, unit: &str, directory: &Path) -> Result<Done> {
    announced.check()?;
    let staged = directory.join(format!("k1ss-{}", announced.version));
    let result = async {
        let fetched = timeout(FETCH_LIMIT, fetch(announced, directory))
            .await
            .with_context(|| format!("Timed out fetching k1ss {}", announced.version))??;
        let Some(fetched) = fetched else {
            return Ok(Done::Busy);
        };
        let version = &announced.version;
        ensure_reports(&fetched, version).await?;
        start_install(directory, version, install(&fetched, version, unit)).await?;
        Ok(Done::Installing)
    }
    .await;
    if result.is_err() {
        // A binary staged by a fetch that timed out, or that did not start.
        if let Err(error) = tokio::fs::remove_file(&staged).await
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("K3s Agent could not remove {}: {error}", staged.display());
        }
    }
    result
}

/// Saves the attempt, then runs `install`: an install that did not start
/// leaves no attempt, so the next start of the Agent reports none.
async fn start_install(
    directory: &Path,
    version: &str,
    install: impl Future<Output = Result<()>>,
) -> Result<()> {
    let (saving, saved) = (directory.to_owned(), version.to_owned());
    tokio::task::spawn_blocking(move || save(&saving, &saved, SystemTime::now()))
        .await?
        .context("Failed to save the update attempt")?;
    let result = install.await;
    if result.is_err() {
        let attempt = directory.join(ATTEMPT_FILE);
        if let Err(error) = tokio::fs::remove_file(&attempt).await
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("K3s Agent could not remove {}: {error}", attempt.display());
        }
    }
    result
}

async fn fetch(announced: &Announced, directory: &Path) -> Result<Option<PathBuf>> {
    let mut stream = super::transport::connect().await?;
    let hello = Hello {
        fetch: Some(announced.version.clone()),
        ..Hello::current()
    };
    let answer = timeout(FETCH_IDLE, async {
        super::transport::write(&mut stream, &hello).await?;
        super::transport::read(&mut stream).await
    })
    .await
    .context("The controller did not answer the fetch")??;
    receive(&mut stream, answer, announced, directory, FETCH_IDLE).await
}

/// Copies `reader` to `writer` until `reader` ends, and fails once no byte
/// could be read or written for `idle`.
pub(super) async fn copy_idle(
    reader: &mut (impl AsyncRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    idle: Duration,
) -> Result<u64> {
    let stalled = || format!("No byte moved for {}s", idle.as_secs_f32());
    let mut buffer = vec![0; COPY_BUFFER];
    let mut copied = 0;
    loop {
        let read = timeout(idle, reader.read(&mut buffer))
            .await
            .with_context(stalled)??;
        if read == 0 {
            return Ok(copied);
        }
        timeout(idle, writer.write_all(&buffer[..read]))
            .await
            .with_context(stalled)??;
        copied += read as u64;
    }
}

/// Writes the binary that follows `answer` to `directory/k1ss-<version>`,
/// mode `0755`, once it is exactly the announced one, and gives up once the
/// controller sent nothing for `idle`. `None` when the controller answers
/// `Proceed`: it cannot send the binary now. On error nothing is left in
/// `directory`.
pub(super) async fn receive(
    stream: &mut (impl AsyncRead + Unpin),
    answer: Answer,
    announced: &Announced,
    directory: &Path,
    idle: Duration,
) -> Result<Option<PathBuf>> {
    let (version, sha256, size) = match answer {
        Answer::Binary {
            version,
            sha256,
            size,
        } => (version, sha256, size),
        Answer::Proceed => return Ok(None),
        Answer::Update { .. } => bail!("The controller answered a fetch with an update"),
    };
    ensure!(
        version == announced.version && sha256 == announced.sha256 && size == announced.size,
        "The controller sent another binary than the k1ss {} it announced",
        announced.version
    );
    let (temporary, file) = staging_file(directory)?;
    let mut file = tokio::fs::File::from_std(file);
    // Never more than the announced size, itself at most MAX_RELEASE_BYTES.
    let copied = copy_idle(&mut (&mut *stream).take(size), &mut file, idle)
        .await
        .with_context(|| format!("The controller stopped sending k1ss {version}"))?;
    ensure!(copied == size, "The binary of k1ss {version} was cut short");
    let after = timeout(idle, stream.read(&mut [0; 1]))
        .await
        .with_context(|| format!("The controller did not close the fetch of k1ss {version}"))??;
    ensure!(
        after == 0,
        "The controller sent more than the announced size of k1ss {version}"
    );
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    let path = directory.join(format!("k1ss-{version}"));
    tokio::task::spawn_blocking(move || {
        let digest = crate::download::copy_hashing(
            fs::File::open(temporary.path())?,
            &mut io::sink(),
            "k1ss",
            MAX_RELEASE_BYTES,
        )?;
        ensure!(
            digest == sha256,
            "The binary of k1ss {version} does not match its announced SHA-256"
        );
        temporary
            .as_file()
            .set_permissions(Permissions::from_mode(0o755))?;
        temporary
            .persist(&path)
            .with_context(|| format!("Failed to stage {}", path.display()))?;
        Ok(Some(path))
    })
    .await?
}

/// A new file in `directory`, created as a root-only directory if needed.
fn staging_file(directory: &Path) -> Result<(NamedTempFile, fs::File)> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("Failed to create {}", directory.display()))?;
    fs::set_permissions(directory, Permissions::from_mode(0o700))?;
    let temporary = NamedTempFile::new_in(directory)?;
    let file = temporary.as_file().try_clone()?;
    Ok((temporary, file))
}

/// Refuses a fetched binary that does not report `version`: the Agent would
/// restart into another version than the controller's, then install it
/// again every 10 minutes.
async fn ensure_reports(binary: &Path, version: &str) -> Result<()> {
    let output = timeout(
        START_DEADLINE,
        Command::new(binary)
            .arg("--version")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .with_context(|| format!("Timed out running {} --version", binary.display()))?
    .with_context(|| format!("Failed to run {} --version", binary.display()))?;
    ensure!(
        output.status.success(),
        "{} --version failed ({})",
        binary.display(),
        output.status
    );
    let printed = String::from_utf8_lossy(&output.stdout);
    let reported = crate::version::reported(&printed);
    ensure!(
        reported == Some(version),
        "The fetched binary reports {:?}, not k1ss {version}",
        bounded_reason(reported.unwrap_or(printed.trim_end()))
    );
    Ok(())
}

/// A unit name for the install of `version`: `+` is not allowed in one.
fn transient_unit(version: &str) -> String {
    format!("k1ss-update-{}", version.replace('+', "_"))
}

/// Starts the staged binary in a transient unit of its own, so that it
/// outlives the restart of the Agent's unit it triggers.
async fn install(staged: &Path, version: &str, unit: &str) -> Result<()> {
    let mut command = Command::new("systemd-run");
    command
        .args(["--quiet", "--collect", "--unit"])
        .arg(transient_unit(version))
        .arg(staged)
        .args(["agent", "install", "--unit", unit])
        .kill_on_drop(true);
    let status = timeout(START_DEADLINE, command.status())
        .await
        .context("Timed out starting the install")?
        .context("Failed to run systemd-run")?;
    ensure!(
        status.success(),
        "systemd-run could not start the install of k1ss {version} ({status})"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    use super::*;

    const BINARY: &[u8] = b"#!/bin/sh\necho k1ss 9.9.9\n";

    fn announced(bytes: &[u8]) -> Announced {
        Announced {
            version: "9.9.9".to_owned(),
            sha256: Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            size: bytes.len() as u64,
        }
    }

    fn binary_answer(announced: &Announced) -> Answer {
        Answer::Binary {
            version: announced.version.clone(),
            sha256: announced.sha256.clone(),
            size: announced.size,
        }
    }

    /// Receives `sent` after `answer`, with the controller closing the
    /// connection once it is written.
    async fn receive_bytes(
        answer: Answer,
        announced: &Announced,
        sent: &[u8],
        directory: &TempDir,
    ) -> Result<Option<PathBuf>> {
        let (mut agent, mut controller) = tokio::io::duplex(1024);
        let sent = sent.to_vec();
        let sender = tokio::spawn(async move {
            // The agent stops reading at an error: a failed write is expected then.
            let _ = controller.write_all(&sent).await;
        });
        let result = receive(&mut agent, answer, announced, directory.path(), FETCH_IDLE).await;
        sender.await?;
        result
    }

    /// Sends each chunk after its pause, then closes the stream.
    fn trickle(
        chunks: Vec<(Duration, Vec<u8>)>,
    ) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<()>) {
        let (reader, mut writer) = tokio::io::duplex(1024);
        let sender = tokio::spawn(async move {
            for (pause, chunk) in chunks {
                tokio::time::sleep(pause).await;
                if writer.write_all(&chunk).await.is_err() {
                    return;
                }
            }
        });
        (reader, sender)
    }

    fn updater() -> (TempDir, Updater) {
        let directory = TempDir::new().unwrap();
        let updater = Updater::restore(
            directory.path().to_owned(),
            SystemTime::now(),
            Instant::now(),
        );
        (directory, updater)
    }

    fn entries(directory: &TempDir) -> usize {
        fs::read_dir(directory.path()).unwrap().count()
    }

    #[tokio::test]
    async fn fetched_binary_is_staged_executable() -> Result<()> {
        let directory = TempDir::new()?;
        let announced = announced(BINARY);
        let path = receive_bytes(binary_answer(&announced), &announced, BINARY, &directory)
            .await?
            .unwrap();
        assert_eq!(path, directory.path().join("k1ss-9.9.9"));
        assert_eq!(fs::read(&path)?, BINARY);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o7777, 0o755);
        assert_eq!(
            fs::metadata(directory.path())?.permissions().mode() & 0o7777,
            0o700
        );
        assert_eq!(entries(&directory), 1);
        Ok(())
    }

    #[tokio::test]
    async fn interrupted_fetch_installs_nothing() -> Result<()> {
        let directory = TempDir::new()?;
        let announced = announced(BINARY);
        let error = receive_bytes(
            binary_answer(&announced),
            &announced,
            &BINARY[..BINARY.len() - 1],
            &directory,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("cut short"), "{error:#}");
        assert_eq!(entries(&directory), 0);

        // A controller that cannot send the binary now answers Proceed.
        assert!(
            receive_bytes(Answer::Proceed, &announced, b"", &directory)
                .await?
                .is_none()
        );
        assert_eq!(entries(&directory), 0);
        Ok(())
    }

    #[tokio::test]
    async fn fetched_binary_must_match_the_announced_sum() -> Result<()> {
        let directory = TempDir::new()?;
        let announced = announced(BINARY);
        let mut tampered = BINARY.to_vec();
        tampered[0] ^= 1;
        let error = receive_bytes(binary_answer(&announced), &announced, &tampered, &directory)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("SHA-256"), "{error:#}");
        assert_eq!(entries(&directory), 0);

        // The binary answer must name the announced binary.
        let mut other = binary_answer(&announced);
        if let Answer::Binary { sha256, .. } = &mut other {
            *sha256 = "0".repeat(64);
        }
        let error = receive_bytes(other, &announced, BINARY, &directory)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("another binary"), "{error:#}");
        assert_eq!(entries(&directory), 0);
        Ok(())
    }

    #[tokio::test]
    async fn fetch_refuses_more_than_the_announced_size() -> Result<()> {
        let directory = TempDir::new()?;
        let announced = announced(BINARY);
        let mut longer = BINARY.to_vec();
        longer.push(b'\n');
        let error = receive_bytes(binary_answer(&announced), &announced, &longer, &directory)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("more than"), "{error:#}");
        assert_eq!(entries(&directory), 0);

        // No announce may exceed the release limit.
        let oversized = Announced {
            size: MAX_RELEASE_BYTES + 1,
            ..announced.clone()
        };
        assert!(oversized.check().is_err());
        assert!(announced.check().is_ok());
        let current = Announced {
            version: crate::version::VERSION.to_owned(),
            ..announced.clone()
        };
        assert!(current.check().is_err());
        let invalid_sum = Announced {
            sha256: "Z".repeat(64),
            ..announced
        };
        assert!(invalid_sum.check().is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_slow_fetch_goes_on_while_bytes_keep_coming() -> Result<()> {
        let idle = Duration::from_millis(200);
        // Ten chunks 50 ms apart: the whole copy outlasts the idle timeout.
        let (mut reader, sender) = trickle(vec![(Duration::from_millis(50), vec![7; 100]); 10]);
        let started = Instant::now();
        let mut received = Vec::new();
        assert_eq!(copy_idle(&mut reader, &mut received, idle).await?, 1000);
        assert!(started.elapsed() > idle, "{:?}", started.elapsed());
        assert_eq!(received, vec![7; 1000]);
        sender.await?;

        // A peer that stops sending is dropped after the idle timeout.
        let (mut reader, sender) = trickle(vec![
            (Duration::ZERO, vec![7; 100]),
            (Duration::from_millis(600), vec![7; 100]),
        ]);
        let error = copy_idle(&mut reader, &mut Vec::new(), idle)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("No byte moved"), "{error:#}");
        sender.abort();

        // So is a reader that stops reading.
        let (_agent, mut controller) = tokio::io::duplex(64);
        let error = copy_idle(&mut [7; 1024].as_slice(), &mut controller, idle)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("No byte moved"), "{error:#}");
        Ok(())
    }

    #[tokio::test]
    async fn stalled_fetch_installs_nothing() -> Result<()> {
        let directory = TempDir::new()?;
        let announced = announced(BINARY);
        let (head, tail) = BINARY.split_at(4);
        let (mut agent, sender) = trickle(vec![
            (Duration::ZERO, head.to_vec()),
            (Duration::from_millis(600), tail.to_vec()),
        ]);
        let error = receive(
            &mut agent,
            binary_answer(&announced),
            &announced,
            directory.path(),
            Duration::from_millis(200),
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("No byte moved"), "{error:#}");
        assert_eq!(entries(&directory), 0);
        sender.abort();
        Ok(())
    }

    #[tokio::test]
    async fn fetched_binary_must_report_the_announced_version() -> Result<()> {
        let directory = TempDir::new()?;
        let binary = directory.path().join("k1ss-9.9.9");
        let write = |script: &str| -> Result<()> {
            fs::write(&binary, script)?;
            fs::set_permissions(&binary, Permissions::from_mode(0o755))?;
            Ok(())
        };
        write("#!/bin/sh\necho 'k1ss 9.9.9'\n")?;
        ensure_reports(&binary, "9.9.9").await?;
        write("#!/bin/sh\necho 'k1ss 9.9.8'\n")?;
        let error = ensure_reports(&binary, "9.9.9").await.unwrap_err();
        assert!(error.to_string().contains("9.9.8"), "{error:#}");
        write("#!/bin/sh\nexit 3\n")?;
        assert!(ensure_reports(&binary, "9.9.9").await.is_err());
        Ok(())
    }

    #[test]
    fn failed_version_is_retried_after_ten_minutes() {
        let (_directory, updater) = updater();
        let start = Instant::now();
        assert!(updater.begin("9.9.9", start));
        // One attempt at a time, whatever the version.
        assert!(!updater.begin("9.9.9", start));
        assert!(!updater.begin("9.9.10", start));
        assert!(updater.failure(start).is_none());

        updater.finish(Err(anyhow::anyhow!("checksum\nmismatch")), start);
        let failure = updater.failure(start).unwrap();
        assert_eq!(failure.version, "9.9.9");
        assert_eq!(failure.reason, "checksum mismatch");
        assert!(!updater.begin("9.9.9", start + RETRY_AFTER / 2));
        assert!(updater.failure(start + RETRY_AFTER).is_none());
        assert!(updater.begin("9.9.9", start + RETRY_AFTER));
    }

    #[test]
    fn another_version_is_tried_at_once_after_a_failure() {
        let (_directory, updater) = updater();
        let start = Instant::now();
        assert!(updater.begin("9.9.9", start));
        updater.finish(Err(anyhow::anyhow!("checksum mismatch")), start);
        assert!(updater.begin("9.9.10", start));
    }

    #[test]
    fn install_that_did_not_restart_the_agent_is_reported() {
        let (_directory, updater) = updater();
        let start = Instant::now();
        assert!(updater.begin("9.9.9+build", start));
        updater.finish(Ok(Done::Installing), start);
        assert!(updater.failure(start).is_none());
        let failure = updater.failure(start + INSTALL_GRACE).unwrap();
        assert!(
            failure.reason.contains("k1ss-update-9.9.9_build"),
            "{}",
            failure.reason
        );
        assert!(!updater.begin("9.9.9+build", start + INSTALL_GRACE));
        assert!(updater.begin("9.9.9+build", start + RETRY_AFTER));
    }

    #[test]
    fn busy_controller_records_no_failure() {
        let (_directory, updater) = updater();
        let start = Instant::now();
        assert!(updater.begin("9.9.9", start));
        updater.finish(Ok(Done::Busy), start);
        assert!(updater.failure(start + INSTALL_GRACE).is_none());
        assert!(updater.begin("9.9.9", start));
    }

    #[test]
    fn backoff_survives_the_restart_of_the_install() -> Result<()> {
        let directory = TempDir::new()?;
        let now = SystemTime::now();
        save(directory.path(), "9.9.9", now - Duration::from_secs(60))?;
        let path = directory.path().join(ATTEMPT_FILE);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o7777, 0o600);

        let instant = Instant::now();
        let restarted = Updater::restore(directory.path().to_owned(), now, instant);
        let failure = restarted.failure(instant).unwrap();
        assert_eq!(failure.version, "9.9.9");
        assert_eq!(
            failure.reason,
            format!(
                "installed k1ss 9.9.9 but the Agent restarted into {}",
                crate::version::VERSION
            )
        );
        assert!(!restarted.begin("9.9.9", instant));
        assert!(restarted.begin("9.9.9", instant + RETRY_AFTER));

        // Older attempts, and the version now running, keep no backoff.
        save(directory.path(), "9.9.9", now - RETRY_AFTER)?;
        let later = Updater::restore(directory.path().to_owned(), now, instant);
        assert!(later.failure(instant).is_none());
        assert!(later.begin("9.9.9", instant));
        save(directory.path(), crate::version::VERSION, now)?;
        let updated = Updater::restore(directory.path().to_owned(), now, instant);
        assert!(updated.failure(instant).is_none());

        // An unreadable file is no attempt.
        fs::write(&path, b"not json")?;
        let unreadable = Updater::restore(directory.path().to_owned(), now, instant);
        assert!(unreadable.begin("9.9.9", instant));

        // Nor is a time the clock cannot hold.
        fs::write(&path, format!(r#"{{"version":"9.9.9","at":{}}}"#, u64::MAX))?;
        let overflowing = Updater::restore(directory.path().to_owned(), now, instant);
        assert!(overflowing.failure(instant).is_none());
        assert!(overflowing.begin("9.9.9", instant));
        Ok(())
    }

    #[tokio::test]
    async fn install_that_did_not_start_leaves_no_attempt() -> Result<()> {
        let directory = TempDir::new()?;
        let path = directory.path().join(ATTEMPT_FILE);
        let failed = start_install(directory.path(), "9.9.9", async {
            bail!("systemd-run could not start the install")
        });
        assert!(failed.await.is_err());
        assert!(!path.exists());

        start_install(directory.path(), "9.9.9", async { Ok(()) }).await?;
        let saved = read_saved(&path)?.unwrap();
        assert_eq!(saved.version, "9.9.9");
        Ok(())
    }
}
