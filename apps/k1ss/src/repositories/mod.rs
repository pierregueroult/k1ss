pub(crate) mod protocol;
pub(crate) mod tokens;
pub(crate) mod tree;

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tempfile::TempDir;
use tokio::{
    fs,
    io::AsyncReadExt,
    process::Command,
    sync::{Mutex, Semaphore},
    time::timeout,
};

#[derive(Clone)]
pub(crate) struct Store {
    root: Arc<PathBuf>,
    pushes: Arc<Mutex<()>>,
    requests: Arc<Semaphore>,
    detections: Arc<Semaphore>,
}

#[derive(Serialize)]
pub(crate) struct Branch {
    name: String,
    commit: String,
}

impl Store {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root: Arc::new(root),
            pushes: Arc::new(Mutex::new(())),
            requests: Arc::new(Semaphore::new(8)),
            detections: Arc::new(Semaphore::new(2)),
        }
    }

    /// A slot for one Dockerfile detection, or `None` while two are running:
    /// each detection starts up to 66 git processes.
    pub(crate) fn detection(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.detections.clone().try_acquire_owned().ok()
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}.git"))
    }

    pub(crate) async fn list(&self) -> Result<Vec<String>> {
        let mut entries = match fs::read_dir(self.root.as_path()).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            if entry.file_type().await?.is_dir()
                && let Some(file_name) = entry.file_name().to_str()
                && let Some(name) = file_name.strip_suffix(".git")
                && valid_name(name)
            {
                names.push(name.to_owned());
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    async fn stage(&self, name: &str) -> Result<TempDir> {
        fs::create_dir_all(self.root.as_path()).await?;
        let directory = tempfile::Builder::new()
            .prefix(".push-")
            .tempdir_in(self.root.as_path())?;
        let path = directory.path().join(format!("{name}.git"));
        git_output(
            command()
                .args(["init", "--bare", "--initial-branch=main", "--template="])
                .arg(path),
        )
        .await?;
        Ok(directory)
    }

    pub(crate) async fn branches(path: &Path) -> Result<Vec<Branch>> {
        let mut command = command();
        command.arg("--git-dir").arg(path).args([
            "for-each-ref",
            "--format=%(refname:strip=2)%09%(objectname)",
            "refs/heads/",
        ]);
        let output = git_output(&mut command).await?;
        String::from_utf8_lossy(&output)
            .lines()
            .map(|line| {
                let (name, commit) = line.split_once('\t').context("Invalid Git ref output")?;
                Ok(Branch {
                    name: name.to_owned(),
                    commit: commit.to_owned(),
                })
            })
            .collect()
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

/// Whether `branch` is a branch name an application may track: the rules of
/// `git check-ref-format` for the characters k1ss accepts.
pub(crate) fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 200
        && !branch.contains("..")
        && branch.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.ends_with(".lock")
        })
        && branch
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
}

pub(crate) fn command() -> Command {
    let mut command = Command::new("git");
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .kill_on_drop(true)
        .stderr(Stdio::null());
    command
}

pub(crate) async fn git_output(command: &mut Command) -> Result<Vec<u8>> {
    let output = timeout(Duration::from_secs(10), command.output()).await??;
    ensure!(
        output.status.success(),
        "Git command failed ({})",
        output.status
    );
    Ok(output.stdout)
}

/// Runs git like [`git_output`] but reads its output while it runs: past
/// `limit` bytes git is killed and the result is `None`, so at most
/// `limit + 1` bytes are ever held in memory.
pub(crate) async fn git_bounded(command: &mut Command, limit: u64) -> Result<Option<Vec<u8>>> {
    let work = async {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().context("Git has no output")?;
        let mut output = Vec::new();
        stdout
            .take(limit.saturating_add(1))
            .read_to_end(&mut output)
            .await?;
        if output.len() as u64 > limit {
            // Git may already have exited; it is reaped either way.
            let _ = child.start_kill();
            child.wait().await?;
            return Ok(None);
        }
        let status = child.wait().await?;
        ensure!(status.success(), "Git command failed ({status})");
        Ok(Some(output))
    };
    timeout(Duration::from_secs(10), work).await?
}
