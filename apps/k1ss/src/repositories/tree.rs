//! Reading one commit of a hosted bare repository: its file list and single
//! files, each bounded while git writes them.
//!
//! <https://git-scm.com/docs/git-ls-tree>, <https://git-scm.com/docs/git-cat-file>
//! and `<rev>:<path>` in <https://git-scm.com/docs/gitrevisions>.

use std::time::Duration;

use anyhow::{Result, ensure};
use tokio::time::timeout;

use super::{Store, command, git_bounded, git_output, valid_branch};

/// Largest `git ls-tree` output read for one commit.
pub(crate) const MAX_LISTING: u64 = 16 * 1024 * 1024;

/// The file list of a commit is over [`MAX_LISTING`].
#[derive(Debug, thiserror::Error)]
#[error("The file list of the branch is over the 16 MiB limit")]
pub(crate) struct TooLarge;

/// The commit at the head of `branch`, or `None` when the branch does not
/// exist.
pub(crate) async fn head(store: &Store, repository: &str, branch: &str) -> Result<Option<String>> {
    ensure!(valid_branch(branch), "Invalid branch name");
    let mut command = git(store, repository);
    command
        .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
        .arg(format!("refs/heads/{branch}^{{commit}}"));
    let output = timeout(Duration::from_secs(10), command.output()).await??;
    // `--verify --quiet` exits with 1, printing nothing, for a missing ref.
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(None);
    }
    ensure!(
        output.status.success(),
        "Git command failed ({})",
        output.status
    );
    let commit = String::from_utf8(output.stdout)?.trim().to_owned();
    ensure!(valid_commit(&commit), "Invalid commit identity");
    Ok(Some(commit))
}

/// Every file path of `commit`. Paths that are not UTF-8 are left out.
pub(crate) async fn files(store: &Store, repository: &str, commit: &str) -> Result<Vec<String>> {
    listing(store, repository, commit, MAX_LISTING).await
}

async fn listing(store: &Store, repository: &str, commit: &str, limit: u64) -> Result<Vec<String>> {
    ensure!(valid_commit(commit), "Invalid commit identity");
    let mut command = git(store, repository);
    command
        .args(["ls-tree", "-r", "-z", "--name-only", "--end-of-options"])
        .arg(commit);
    let output = git_bounded(&mut command, limit).await?.ok_or(TooLarge)?;
    Ok(output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|path| std::str::from_utf8(path).ok())
        .map(str::to_owned)
        .collect())
}

/// The content of `path` at `commit`, or `None` when it is larger than
/// `limit` bytes.
pub(crate) async fn blob(
    store: &Store,
    repository: &str,
    commit: &str,
    path: &str,
    limit: u64,
) -> Result<Option<Vec<u8>>> {
    ensure!(valid_commit(commit), "Invalid commit identity");
    ensure!(!path.is_empty() && !path.contains('\0'), "Invalid path");
    // The object name starts with the hexadecimal commit, never with `-`.
    let object = format!("{commit}:{path}");
    let mut size = git(store, repository);
    size.args(["cat-file", "-s"]).arg(&object);
    let size: u64 = String::from_utf8(git_output(&mut size).await?)?
        .trim()
        .parse()?;
    if size > limit {
        return Ok(None);
    }
    let mut content = git(store, repository);
    content.args(["cat-file", "blob"]).arg(&object);
    git_bounded(&mut content, limit).await
}

fn git(store: &Store, repository: &str) -> tokio::process::Command {
    let mut command = command();
    command.arg("--git-dir").arg(store.path(repository));
    command
}

fn valid_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use anyhow::{Context, ensure};

    use super::*;

    /// Commits `files` on `main` of a new repository `name` in `store`.
    pub(crate) async fn fixture(store: &Store, name: &str, files: &[(&str, &[u8])]) -> Result<()> {
        let work = tempfile::tempdir()?;
        git(work.path(), &["init", "-q", "-b", "main"]).await?;
        for (path, content) in files {
            let target = work.path().join(path);
            tokio::fs::create_dir_all(target.parent().context("no parent")?).await?;
            tokio::fs::write(target, content).await?;
        }
        git(work.path(), &["add", "-A"]).await?;
        git(
            work.path(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-qm",
                "First",
            ],
        )
        .await?;
        let bare = store.path(name);
        tokio::fs::create_dir_all(bare.parent().context("no parent")?).await?;
        let mut clone = super::super::command();
        clone
            .args(["clone", "-q", "--bare"])
            .arg(work.path())
            .arg(&bare);
        super::super::git_output(&mut clone).await?;
        Ok(())
    }

    async fn git(directory: &Path, args: &[&str]) -> Result<()> {
        let mut command = super::super::command();
        command.current_dir(directory).args(args);
        super::super::git_output(&mut command).await?;
        Ok(())
    }

    #[tokio::test]
    async fn lists_files_and_reads_bounded_blobs() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::new(directory.path().join("repositories"));
        let mut large = b"FROM a\nEXPOSE 8080\n".to_vec();
        large.resize(70 * 1024, b'#');
        fixture(
            &store,
            "vaulnaire",
            &[
                ("Dockerfile", b"FROM nginx\nEXPOSE 80\n"),
                ("apps/web app/Dockerfile", b"FROM node\n"),
                ("apps/api/Dockerfile", &large),
            ],
        )
        .await?;

        assert_eq!(head(&store, "vaulnaire", "missing").await?, None);
        let commit = head(&store, "vaulnaire", "main")
            .await?
            .context("no main")?;
        ensure!(commit.len() == 40, "unexpected commit {commit}");

        assert_eq!(
            files(&store, "vaulnaire", &commit).await?,
            [
                "Dockerfile",
                "apps/api/Dockerfile",
                "apps/web app/Dockerfile"
            ]
        );
        assert_eq!(
            blob(&store, "vaulnaire", &commit, "Dockerfile", 1024).await?,
            Some(b"FROM nginx\nEXPOSE 80\n".to_vec())
        );
        assert_eq!(
            blob(&store, "vaulnaire", &commit, "Dockerfile", 4).await?,
            None
        );
        assert_eq!(
            blob(
                &store,
                "vaulnaire",
                &commit,
                "apps/api/Dockerfile",
                64 * 1024
            )
            .await?,
            None
        );
        assert!(
            blob(&store, "vaulnaire", &commit, "missing", 1024)
                .await
                .is_err()
        );
        assert!(files(&store, "vaulnaire", "--output=/tmp/x").await.is_err());
        let error = listing(&store, "vaulnaire", &commit, 20)
            .await
            .expect_err("a listing over the limit fails");
        assert!(error.downcast_ref::<TooLarge>().is_some());
        Ok(())
    }
}
