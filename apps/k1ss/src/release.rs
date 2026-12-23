//! Downloads a published release and stages its binary once the checksum of its
//! archive matched `SHA256SUMS`, and keeps the binaries the controller hands to
//! its Agents.

use std::{
    collections::HashMap,
    fs::{self, Permissions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use tempfile::NamedTempFile;

use crate::download::{self, Pinned};

pub(crate) const MAX_RELEASE_BYTES: u64 = 128 * 1024 * 1024;
/// How long a failed download or install waits before it is tried again.
pub(crate) const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// The longest reason kept for a failure, which is stored and shown as it is.
pub(crate) const MAX_REASON: usize = 300;
const MAX_SUMS_BYTES: u64 = 64 * 1024;
const BINARY: &str = "k1ss";

/// A published version and where to download it from.
pub(crate) struct Release {
    pub(crate) version: String,
    pub(crate) base: String,
    /// PEM file of the only root to trust, the public roots when absent.
    pub(crate) root: Option<PathBuf>,
}

/// A verified binary waiting in a staging directory.
pub(crate) struct Staged {
    pub(crate) path: PathBuf,
    pub(crate) sha256: String,
}

impl Release {
    fn url(&self) -> String {
        format!("{}/v{}", self.base.trim_end_matches('/'), self.version)
    }
}

/// Downloads the `SHA256SUMS` of `release`.
pub(crate) fn fetch_sums(release: &Release) -> Result<String> {
    validate_version(&release.version)?;
    download::fetch_text(
        "SHA256SUMS of the release",
        &format!("{}/SHA256SUMS", release.url()),
        MAX_SUMS_BYTES,
        release.root.as_deref(),
    )
}

/// Downloads the archive of `architecture`, checks it against its sum in
/// `sums`, the `SHA256SUMS` of `release`, and extracts its binary into
/// `staging`.
pub(crate) fn fetch_binary(
    release: &Release,
    architecture: &str,
    staging: &Path,
    sums: &str,
) -> Result<Staged> {
    let archive = archive_name(&release.version, architecture)?;
    let url = format!("{}/{archive}", release.url());
    let root = release.root.as_deref();
    stage(
        &archive,
        architecture,
        sums,
        staging,
        MAX_RELEASE_BYTES,
        |sha256| download::fetch(&archive_pin(&archive, &url, sha256), staging, root),
    )
}

/// Where `sudo k1ss update` and install.sh keep the `SHA256SUMS` of each
/// release they verified, world-readable and written by root only. The
/// controller service checks the archives it downloads for its Agents
/// against these files rather than against a `SHA256SUMS` downloaded again,
/// so that assets replaced on the release after the owner vetted it never
/// reach an Agent.
pub(crate) const VERIFIED_SUMS_DIR: &str = "/etc/k1ss/releases";

/// The file in `directory` holding the verified `SHA256SUMS` of `version`.
pub(crate) fn verified_sums_file(directory: &Path, version: &str) -> Result<PathBuf> {
    validate_version(version)?;
    Ok(directory.join(format!("{version}.SHA256SUMS")))
}

/// The verified `SHA256SUMS` of `version` kept in `directory`, `None` when
/// there is none.
pub(crate) fn verified_sums(directory: &Path, version: &str) -> Result<Option<String>> {
    let path = verified_sums_file(directory, version)?;
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Failed to open {}", path.display()));
        }
    };
    let mut sums = String::new();
    file.take(MAX_SUMS_BYTES + 1)
        .read_to_string(&mut sums)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    ensure!(
        sums.len() as u64 <= MAX_SUMS_BYTES,
        "{} is larger than a SHA256SUMS may be",
        path.display()
    );
    Ok(Some(sums))
}

/// Keeps `sums`, verified for `version`, in `directory`, which is made
/// world-readable whatever the umask. The file replaces any earlier one at
/// once.
pub(crate) fn keep_verified_sums(directory: &Path, version: &str, sums: &str) -> Result<PathBuf> {
    let path = verified_sums_file(directory, version)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(directory)
        .with_context(|| format!("Failed to create {}", directory.display()))?;
    fs::set_permissions(directory, Permissions::from_mode(0o755))?;
    let mut file = NamedTempFile::new_in(directory)?;
    io::Write::write_all(&mut file, sums.as_bytes())?;
    file.as_file()
        .set_permissions(Permissions::from_mode(0o644))?;
    file.as_file().sync_all()?;
    file.persist(&path)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(path)
}

/// A verified binary of the release cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cached {
    pub(crate) path: PathBuf,
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

type Fetcher = dyn Fn(&str, &str, &Path) -> Result<Staged> + Send + Sync;

enum Entry {
    Downloading,
    Ready(Cached),
    Failed { reason: String, at: Instant },
}

/// The binaries of `<directory>/<version>/<architecture>/k1ss`, each verified
/// against the `SHA256SUMS` of its release when it was downloaded.
#[derive(Clone)]
pub(crate) struct Cache {
    directory: PathBuf,
    fetch: Arc<Fetcher>,
    entries: Arc<Mutex<HashMap<(String, String), Entry>>>,
}

impl Cache {
    /// A cache downloading from `base`, trusting only `root` when it is set.
    /// The archive of a version whose `SHA256SUMS` was verified by root in
    /// `verified` is checked against that file, any other against the
    /// `SHA256SUMS` downloaded with it.
    pub(crate) fn new(
        directory: PathBuf,
        base: String,
        root: Option<PathBuf>,
        verified: PathBuf,
    ) -> Self {
        Self::with_fetcher(directory, move |version, architecture, staging| {
            let release = Release {
                version: version.to_owned(),
                base: base.clone(),
                root: root.clone(),
            };
            let kept = verified_sums_file(&verified, version)?;
            let Some(sums) = verified_sums(&verified, version)? else {
                return fetch_binary(&release, architecture, staging, &fetch_sums(&release)?);
            };
            fetch_binary(&release, architecture, staging, &sums).with_context(|| {
                format!(
                    "checked against {}, the SHA256SUMS that root verified",
                    kept.display()
                )
            })
        })
    }

    fn with_fetcher(
        directory: PathBuf,
        fetch: impl Fn(&str, &str, &Path) -> Result<Staged> + Send + Sync + 'static,
    ) -> Self {
        Self {
            directory,
            fetch: Arc::new(fetch),
            entries: Arc::default(),
        }
    }

    /// Answers from memory only, with the binary or the reason it is not
    /// available. A binary missing from memory is loaded in the background,
    /// from the disk where an earlier run left it or else from its release, at
    /// most once at a time per version and architecture; a failure is tried
    /// again only after [`RETRY_AFTER`].
    pub(crate) fn lookup(&self, version: &str, architecture: &str) -> Result<Cached, String> {
        let key = (version.to_owned(), architecture.to_owned());
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match entries.get(&key) {
            Some(Entry::Ready(cached)) => return Ok(cached.clone()),
            Some(Entry::Downloading) => return Err(downloading(version)),
            Some(Entry::Failed { reason, at }) if at.elapsed() < RETRY_AFTER => {
                return Err(reason.clone());
            }
            _ => {}
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Err(format!("the release of {version} cannot be downloaded now"));
        };
        entries.insert(key.clone(), Entry::Downloading);
        drop(entries);
        let cache = self.clone();
        runtime.spawn_blocking(move || {
            let (version, architecture) = &key;
            let entry = match cache.load(version, architecture) {
                Ok(cached) => Entry::Ready(cached),
                Err(error) => {
                    eprintln!("The release of k1ss {version} for {architecture} could not be downloaded: {error:#}");
                    Entry::Failed {
                        reason: bounded_reason(&format!(
                            "the release of {version} could not be downloaded: {error:#}"
                        )),
                        at: Instant::now(),
                    }
                }
            };
            cache
                .entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, entry);
        });
        Err(downloading(version))
    }

    /// Drops a ready binary and deletes its file, so that the next lookup
    /// downloads it again rather than hashing a file that changed.
    pub(crate) fn forget(&self, version: &str, architecture: &str) {
        let key = (version.to_owned(), architecture.to_owned());
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(Entry::Ready(cached)) = entries.get(&key) else {
            return;
        };
        // One unlink, under the lock so that no load of this binary starts
        // before the file is gone.
        if let Err(error) = fs::remove_file(&cached.path)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("Failed to remove {}: {error}", cached.path.display());
        }
        entries.remove(&key);
    }

    fn load(&self, version: &str, architecture: &str) -> Result<Cached> {
        archive_name(version, architecture)?;
        let staging = self.directory.join(version).join(architecture);
        match reuse(&staging.join(BINARY)) {
            Ok(Some(cached)) => return Ok(cached),
            Ok(None) => {}
            Err(error) => eprintln!("The cached k1ss {version} is downloaded again: {error:#}"),
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&staging)
            .with_context(|| format!("Failed to create {}", staging.display()))?;
        let staged = (self.fetch)(version, architecture, &staging)?;
        let size = fs::metadata(&staged.path)?.len();
        Ok(Cached {
            path: staged.path,
            sha256: staged.sha256,
            size,
        })
    }
}

fn downloading(version: &str) -> String {
    format!("downloading the release of {version}")
}

/// Hashes a binary an earlier run of the cache left, `None` when there is none.
fn reuse(path: &Path) -> Result<Option<Cached>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let size = file.metadata()?.len();
    let sha256 = download::copy_hashing(file, &mut io::sink(), BINARY, MAX_RELEASE_BYTES)?;
    Ok(Some(Cached {
        path: path.to_owned(),
        sha256,
        size,
    }))
}

/// Keeps a reason short and on one line.
pub(crate) fn bounded_reason(reason: &str) -> String {
    reason
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(MAX_REASON)
        .collect()
}

fn archive_pin<'a>(label: &'a str, url: &'a str, sha256: &'a str) -> Pinned<'a> {
    Pinned {
        label,
        url,
        sha256,
        max_bytes: MAX_RELEASE_BYTES,
    }
}

/// The version ends up in a URL and a file name, so only the characters of a
/// version number are accepted.
pub(crate) fn validate_version(version: &str) -> Result<()> {
    ensure!(
        version.starts_with(|first: char| first.is_ascii_digit())
            && version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte)),
        "Invalid release version {version:?}"
    );
    Ok(())
}

/// The version of the latest published release, read from the redirect of
/// `latest`, a `.../releases/latest` URL, to `.../releases/tag/v<version>`.
pub(crate) fn latest_version(latest: &str, root: Option<&Path>) -> Result<String> {
    let location = download::redirect_location("latest release", latest, root)?;
    let version = location
        .rsplit_once("/releases/tag/v")
        .map(|(_, version)| version)
        .with_context(|| {
            format!("No published release found, {location:?} names no version: pass --version")
        })?;
    validate_version(version)?;
    Ok(version.to_owned())
}

fn archive_name(version: &str, architecture: &str) -> Result<String> {
    validate_version(version)?;
    ensure!(
        ["x86_64", "aarch64"].contains(&architecture),
        "Unsupported architecture {architecture:?}"
    );
    Ok(format!("k1ss-{version}-{architecture}-linux.tar.gz"))
}

/// Takes the archive from `obtain`, which must check it against the SHA-256 it is
/// given, and puts its binary of at most `max_bytes` in `staging`. On error the
/// binary already in `staging`, if any, is left as it was.
fn stage(
    archive_name: &str,
    architecture: &str,
    sums: &str,
    staging: &Path,
    max_bytes: u64,
    obtain: impl FnOnce(&str) -> Result<NamedTempFile>,
) -> Result<Staged> {
    let sha256 = listed_sum(sums, archive_name)
        .with_context(|| format!("SHA256SUMS lists no archive for {architecture}"))?;
    let archive = obtain(sha256)?;
    check_listing(archive.path())?;
    extract(archive.path(), staging, max_bytes)
}

fn listed_sum<'a>(sums: &'a str, archive_name: &str) -> Option<&'a str> {
    sums.lines()
        .filter_map(|line| line.split_once("  "))
        .find(|(_, name)| *name == archive_name)
        .map(|(sha256, _)| sha256)
}

/// Refuses any archive but one holding a single `k1ss` entry, reading no more of
/// the listing than it takes to tell.
fn check_listing(archive: &Path) -> Result<()> {
    let expected = format!("{BINARY}\n");
    let mut tar = spawn_tar("-tzf", archive, &[])?;
    let mut listing = Vec::new();
    let read = match tar.stdout.take() {
        Some(stdout) => stdout
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut listing),
        None => Ok(0),
    };
    if read.is_err() || listing != expected.as_bytes() {
        stop(&mut tar);
        bail!("The release archive must hold a single file named {BINARY}");
    }
    ensure!(tar.wait()?.success(), "Failed to list the release archive");
    Ok(())
}

/// Writes the binary of `archive` to a file of our own, so that tar never writes
/// to the disk, and renames it over `staging/k1ss` once it is complete.
fn extract(archive: &Path, staging: &Path, max_bytes: u64) -> Result<Staged> {
    let mut file = NamedTempFile::new_in(staging)?;
    let mut tar = spawn_tar("-xzOf", archive, &[BINARY])?;
    let copied = tar
        .stdout
        .take()
        .context("tar has no output")
        .and_then(|stdout| download::copy_hashing(stdout, &mut file, BINARY, max_bytes));
    let sha256 = match copied {
        Ok(sha256) => sha256,
        Err(error) => {
            stop(&mut tar);
            return Err(error);
        }
    };
    ensure!(
        tar.wait()?.success(),
        "Failed to extract the release archive"
    );
    // A link or a directory named like the binary extracts to no bytes at all.
    ensure!(
        file.as_file().metadata()?.len() > 0,
        "{BINARY} in the release archive is empty or not a regular file"
    );
    file.as_file()
        .set_permissions(Permissions::from_mode(0o755))?;
    file.as_file().sync_all()?;
    let path = staging.join(BINARY);
    file.persist(&path)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(Staged { path, sha256 })
}

fn spawn_tar(mode: &str, archive: &Path, members: &[&str]) -> Result<Child> {
    Command::new("/usr/bin/tar")
        .arg(mode)
        .arg(archive)
        .args(members)
        .stdout(Stdio::piped())
        .spawn()
        .context("Failed to run tar")
}

/// Ends a tar whose output is no longer wanted. Both calls only fail when it has
/// already exited and been waited for.
fn stop(tar: &mut Child) {
    let _ = tar.kill();
    let _ = tar.wait();
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{self, Write},
        net::TcpListener,
        sync::Arc,
        thread,
    };

    use sha2::{Digest, Sha256};
    use tempfile::TempDir;
    use tokio_rustls::rustls::{
        ServerConfig, ServerConnection, Stream, crypto::aws_lc_rs, pki_types::PrivateKeyDer,
    };

    use super::*;

    const NAME: &str = "k1ss-1.2.3-x86_64-linux.tar.gz";
    const CONTENT: &[u8] = b"#!/bin/sh\necho k1ss 1.2.3\n";

    fn sha256(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// A tar.gz holding `members`, each with [`CONTENT`].
    fn archive(members: &[&str]) -> Vec<u8> {
        let source = TempDir::new().unwrap();
        for member in members {
            fs::write(source.path().join(member), CONTENT).unwrap();
        }
        pack(source.path(), members)
    }

    fn pack(directory: &Path, members: &[&str]) -> Vec<u8> {
        let output = Command::new("/usr/bin/tar")
            .arg("-czf")
            .arg("-")
            .arg("-C")
            .arg(directory)
            .args(members)
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    }

    /// Stages `bytes` as the downloaded archive, verified as a download would be.
    fn stage_bytes(bytes: &[u8], sums: &str, max_bytes: u64, staging: &TempDir) -> Result<Staged> {
        stage(NAME, "x86_64", sums, staging.path(), max_bytes, |sha256| {
            let mut file = NamedTempFile::new_in(staging.path())?;
            download::verify(bytes, &mut file, &archive_pin(NAME, "", sha256))?;
            file.flush()?;
            Ok(file)
        })
    }

    fn sums_of(bytes: &[u8]) -> String {
        format!("{}  {NAME}\n", sha256(bytes))
    }

    /// Downloads `release` as `sudo k1ss update` does.
    fn download(release: &Release, architecture: &str, staging: &Path) -> Result<Staged> {
        fetch_binary(release, architecture, staging, &fetch_sums(release)?)
    }

    fn entries(staging: &TempDir) -> usize {
        fs::read_dir(staging.path()).unwrap().count()
    }

    #[test]
    fn extracts_the_binary_and_reports_its_sum() {
        let bytes = archive(&[BINARY]);
        let staging = TempDir::new().unwrap();
        let staged = stage_bytes(&bytes, &sums_of(&bytes), MAX_RELEASE_BYTES, &staging).unwrap();
        assert_eq!(staged.path, staging.path().join(BINARY));
        assert_eq!(fs::read(&staged.path).unwrap(), CONTENT);
        assert_eq!(staged.sha256, sha256(CONTENT));
        let mode = fs::metadata(&staged.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o755);
        assert_eq!(entries(&staging), 1);
    }

    #[test]
    fn refuses_a_checksum_mismatch() {
        let staging = TempDir::new().unwrap();
        let sums = sums_of(b"another archive");
        let error = stage_bytes(&archive(&[BINARY]), &sums, MAX_RELEASE_BYTES, &staging)
            .err()
            .unwrap();
        assert!(error.to_string().contains("SHA-256 verification failed"));
        assert_eq!(entries(&staging), 0);
    }

    #[test]
    fn refuses_an_oversized_archive() {
        let bytes = archive(&[BINARY]);
        let pinned_sum = sha256(&bytes);
        let pinned = Pinned {
            max_bytes: bytes.len() as u64 - 1,
            ..archive_pin(NAME, "", &pinned_sum)
        };
        let error = download::verify(bytes.as_slice(), &mut io::sink(), &pinned).unwrap_err();
        assert!(error.to_string().contains("exceeds"));
        assert_eq!(
            archive_pin(NAME, "", &pinned_sum).max_bytes,
            128 * 1024 * 1024
        );
    }

    #[test]
    fn refuses_a_binary_larger_than_the_limit() {
        let bytes = archive(&[BINARY]);
        let staging = TempDir::new().unwrap();
        let limit = CONTENT.len() as u64 - 1;
        let error = stage_bytes(&bytes, &sums_of(&bytes), limit, &staging)
            .err()
            .unwrap();
        assert!(error.to_string().contains("exceeds"));
        assert_eq!(entries(&staging), 0);
    }

    #[test]
    fn a_failed_stage_keeps_the_previous_binary() {
        let staging = TempDir::new().unwrap();
        let previous = staging.path().join(BINARY);
        fs::write(&previous, b"previous").unwrap();
        let bytes = archive(&[BINARY]);
        for (sums, limit) in [
            (sums_of(b"another archive"), MAX_RELEASE_BYTES),
            (sums_of(&bytes), 1),
        ] {
            assert!(stage_bytes(&bytes, &sums, limit, &staging).is_err());
            assert_eq!(fs::read(&previous).unwrap(), b"previous");
            assert_eq!(entries(&staging), 1);
        }
        stage_bytes(&bytes, &sums_of(&bytes), MAX_RELEASE_BYTES, &staging).unwrap();
        assert_eq!(fs::read(&previous).unwrap(), CONTENT);
        assert_eq!(entries(&staging), 1);
    }

    #[test]
    fn fetch_binary_bounds_the_binary_to_max_release_bytes() {
        let source = TempDir::new().unwrap();
        fs::File::create(source.path().join(BINARY))
            .unwrap()
            .set_len(MAX_RELEASE_BYTES + 1)
            .unwrap();
        let bytes = pack(source.path(), &[BINARY]);
        let directory = TempDir::new().unwrap();
        let root = directory.path().join("root.pem");
        let base = serve(release_files(bytes), &root);
        let release = Release {
            version: "1.2.3".to_owned(),
            base,
            root: Some(root),
        };
        let staging = TempDir::new().unwrap();
        let error = download(&release, "x86_64", staging.path()).err().unwrap();
        assert!(error.to_string().contains("exceeds"), "{error:#}");
        assert_eq!(entries(&staging), 0);
    }

    #[test]
    fn refuses_an_architecture_missing_from_the_sums() {
        let staging = TempDir::new().unwrap();
        let sums = format!("{}  k1ss-1.2.3-aarch64-linux.tar.gz\n", sha256(b""));
        let error = stage_bytes(b"", &sums, MAX_RELEASE_BYTES, &staging)
            .err()
            .unwrap();
        assert!(error.to_string().contains("x86_64"));
        assert_eq!(entries(&staging), 0);
    }

    #[test]
    fn refuses_an_archive_with_other_entries() {
        for members in [&[BINARY, "extra"][..], &["extra"], &[BINARY, BINARY]] {
            let bytes = archive(members);
            let staging = TempDir::new().unwrap();
            let result = stage_bytes(&bytes, &sums_of(&bytes), MAX_RELEASE_BYTES, &staging);
            assert!(result.is_err(), "{members:?}");
            assert_eq!(entries(&staging), 0, "{members:?}");
        }
    }

    #[test]
    fn refuses_a_symlink_named_like_the_binary() {
        let source = TempDir::new().unwrap();
        std::os::unix::fs::symlink("/bin/sh", source.path().join(BINARY)).unwrap();
        let bytes = pack(source.path(), &[BINARY]);
        let staging = TempDir::new().unwrap();
        let error = stage_bytes(&bytes, &sums_of(&bytes), MAX_RELEASE_BYTES, &staging)
            .err()
            .unwrap();
        assert!(error.to_string().contains("not a regular file"));
        assert_eq!(entries(&staging), 0);
    }

    #[test]
    fn refuses_a_version_or_architecture_unfit_for_a_url() {
        let staging = TempDir::new().unwrap();
        let fetch = |version: &str, architecture: &str| {
            let release = Release {
                version: version.to_owned(),
                base: "https://127.0.0.1:1".to_owned(),
                root: None,
            };
            fetch_binary(&release, architecture, staging.path(), "")
                .err()
                .unwrap()
                .to_string()
        };
        for version in ["", "v1.2.3", "1.2.3/..", "1.2.3?x", "1.2.3 4", "1.2.3\n"] {
            assert!(
                fetch(version, "x86_64").contains("Invalid release version"),
                "{version:?}"
            );
        }
        assert!(fetch("1.2.3", "riscv64").contains("Unsupported architecture"));
        assert_eq!(
            archive_name("1.2.3-rc.1+build", "aarch64").unwrap(),
            "k1ss-1.2.3-rc.1+build-aarch64-linux.tar.gz"
        );
    }

    fn release_files(bytes: Vec<u8>) -> Vec<(String, Vec<u8>)> {
        vec![
            (
                "/v1.2.3/SHA256SUMS".to_owned(),
                sums_of(&bytes).into_bytes(),
            ),
            (format!("/v1.2.3/{NAME}"), bytes),
        ]
    }

    /// Answers one request per connection with the file named by its path.
    fn serve(files: Vec<(String, Vec<u8>)>, root: &Path) -> String {
        let answers = files
            .into_iter()
            .map(|(path, body)| {
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n", body.len());
                (path, head, body)
            })
            .collect();
        serve_answers(answers, root)
    }

    /// Answers one request per connection with the status line and headers then
    /// the body given for its path.
    fn serve_answers(answers: Vec<(String, String, Vec<u8>)>, root: &Path) -> String {
        let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        fs::write(root, certified.cert.pem()).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certified.cert.der().clone()],
                PrivateKeyDer::try_from(certified.key_pair.serialize_der()).unwrap(),
            )
            .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let mut connection = ServerConnection::new(config.clone()).unwrap();
                let mut stream = Stream::new(&mut connection, &mut socket);
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match io::Read::read(&mut stream, &mut buffer) {
                        Ok(read) if read > 0 => request.extend_from_slice(&buffer[..read]),
                        _ => break,
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let path = request.split(' ').nth(1).unwrap_or_default();
                let Some((_, head, body)) = answers.iter().find(|(name, ..)| name == path) else {
                    continue;
                };
                let head = format!("{head}Connection: close\r\n\r\n");
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
                stream.conn.send_close_notify();
                stream.flush().unwrap();
            }
        });
        base
    }

    /// A fetcher writing [`CONTENT`] as the binary once `release` lets it,
    /// counting its calls.
    fn counting_fetcher(
        calls: Arc<std::sync::atomic::AtomicUsize>,
        release: Arc<std::sync::Barrier>,
    ) -> impl Fn(&str, &str, &Path) -> Result<Staged> + Send + Sync + 'static {
        move |_, _, staging| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            release.wait();
            let path = staging.join(BINARY);
            fs::write(&path, CONTENT)?;
            Ok(Staged {
                path,
                sha256: sha256(CONTENT),
            })
        }
    }

    /// Asks the cache until it holds the binary.
    async fn ready(cache: &Cache, version: &str, architecture: &str) -> Cached {
        for _ in 0..500 {
            if let Ok(cached) = cache.lookup(version, architecture) {
                return cached;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the cache never held k1ss {version} for {architecture}");
    }

    #[tokio::test]
    async fn one_download_per_version_and_architecture() {
        use std::sync::{Barrier, atomic::AtomicUsize, atomic::Ordering};

        let directory = TempDir::new().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(Barrier::new(3));
        let cache = Cache::with_fetcher(
            directory.path().to_owned(),
            counting_fetcher(calls.clone(), release.clone()),
        );
        for _ in 0..3 {
            assert_eq!(
                cache.lookup("1.2.3", "x86_64"),
                Err("downloading the release of 1.2.3".to_owned())
            );
        }
        assert!(cache.lookup("1.2.3", "aarch64").is_err());
        // Both downloads are running: the barrier lets them finish together.
        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        let cached = ready(&cache, "1.2.3", "x86_64").await;
        assert_eq!(
            cached,
            Cached {
                path: directory.path().join("1.2.3/x86_64/k1ss"),
                sha256: sha256(CONTENT),
                size: CONTENT.len() as u64,
            }
        );
        ready(&cache, "1.2.3", "aarch64").await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // A forgotten binary loses its file, the other one stays.
        cache.forget("1.2.3", "x86_64");
        assert!(!cached.path.exists());
        assert!(directory.path().join("1.2.3/aarch64/k1ss").exists());
        assert!(cache.lookup("1.2.3", "aarch64").is_ok());
        // An unknown binary is nothing to forget.
        cache.forget("4.5.6", "x86_64");
        let mode = fs::metadata(directory.path().join("1.2.3/x86_64"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o700);
    }

    #[tokio::test]
    async fn a_forgotten_binary_is_downloaded_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let directory = TempDir::new().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let cache = Cache::with_fetcher(directory.path().to_owned(), move |_, _, staging| {
            counted.fetch_add(1, Ordering::SeqCst);
            let path = staging.join(BINARY);
            fs::write(&path, CONTENT)?;
            Ok(Staged {
                path,
                sha256: sha256(CONTENT),
            })
        });
        let cached = ready(&cache, "1.2.3", "x86_64").await;
        // The file changed since it was verified: its size no longer matches.
        fs::write(&cached.path, b"cut").unwrap();
        cache.forget("1.2.3", "x86_64");
        assert!(cache.lookup("1.2.3", "x86_64").is_err());
        assert_eq!(ready(&cache, "1.2.3", "x86_64").await, cached);
        assert_eq!(fs::read(&cached.path).unwrap(), CONTENT);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_cached_binary_is_reused_after_a_restart() {
        let directory = TempDir::new().unwrap();
        let staging = directory.path().join("1.2.3/aarch64");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join(BINARY), CONTENT).unwrap();
        let cache = Cache::with_fetcher(directory.path().to_owned(), |_, _, _| {
            bail!("no download expected")
        });
        let cached = ready(&cache, "1.2.3", "aarch64").await;
        assert_eq!(cached.sha256, sha256(CONTENT));
        assert_eq!(cached.size, CONTENT.len() as u64);
    }

    #[tokio::test]
    async fn a_failed_download_is_not_retried_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let directory = TempDir::new().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let cache = Cache::with_fetcher(directory.path().to_owned(), move |_, _, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            bail!("the release server is down")
        });
        assert!(cache.lookup("1.2.3", "x86_64").is_err());
        let mut reason = String::new();
        for _ in 0..500 {
            reason = cache.lookup("1.2.3", "x86_64").unwrap_err();
            if !reason.starts_with("downloading") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            reason,
            "the release of 1.2.3 could not be downloaded: the release server is down"
        );
        assert_eq!(cache.lookup("1.2.3", "x86_64"), Err(reason));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // A version unfit for a path is refused before any download.
        let empty = TempDir::new().unwrap();
        let invalid = Cache::with_fetcher(empty.path().to_owned(), |_, _, _| {
            bail!("no download expected")
        });
        assert!(invalid.lookup("../1.2.3", "x86_64").is_err());
        let reason = loop {
            let reason = invalid.lookup("../1.2.3", "x86_64").unwrap_err();
            if !reason.starts_with("downloading") {
                break reason;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        assert!(reason.contains("Invalid release version"), "{reason}");
        assert_eq!(fs::read_dir(empty.path()).unwrap().count(), 0);
    }

    /// Asks the cache until it holds the binary or the reason it has none.
    async fn settled(cache: &Cache, version: &str, architecture: &str) -> Result<Cached, String> {
        for _ in 0..500 {
            match cache.lookup(version, architecture) {
                Err(reason) if reason.starts_with("downloading") => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                settled => return settled,
            }
        }
        panic!("the cache never settled on k1ss {version} for {architecture}");
    }

    #[tokio::test]
    async fn the_cache_checks_a_vetted_release_against_the_sums_root_kept() {
        let vetted = archive(&[BINARY]);
        // The release assets replaced since, SHA256SUMS included.
        let source = TempDir::new().unwrap();
        fs::write(source.path().join(BINARY), b"#!/bin/sh\necho replaced\n").unwrap();
        let replaced = pack(source.path(), &[BINARY]);
        let directory = TempDir::new().unwrap();
        let root = directory.path().join("root.pem");
        let base = serve(release_files(replaced), &root);
        let cache = |verified: &Path| {
            Cache::new(
                verified.join("cache"),
                base.clone(),
                Some(root.clone()),
                verified.to_owned(),
            )
        };

        let verified = TempDir::new().unwrap();
        let kept = keep_verified_sums(verified.path(), "1.2.3", &sums_of(&vetted)).unwrap();
        assert_eq!(kept, verified.path().join("1.2.3.SHA256SUMS"));
        let reason = settled(&cache(verified.path()), "1.2.3", "x86_64")
            .await
            .unwrap_err();
        assert!(reason.contains("SHA-256 verification failed"), "{reason}");
        assert!(
            reason.contains("the SHA256SUMS that root verified"),
            "{reason}"
        );

        // Without a vetted SHA256SUMS, the one of the release is used.
        let none = TempDir::new().unwrap();
        let cached = settled(&cache(none.path()), "1.2.3", "x86_64")
            .await
            .unwrap();
        assert_eq!(cached.sha256, sha256(b"#!/bin/sh\necho replaced\n"));
        // Another version is not covered by the vetted file.
        assert_eq!(verified_sums(verified.path(), "1.2.4").unwrap(), None);
    }

    #[test]
    fn vetted_sums_are_world_readable_and_bounded() {
        let parent = TempDir::new().unwrap();
        let directory = parent.path().join("releases");
        let path = keep_verified_sums(&directory, "1.2.3", "sums\n").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o644
        );
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o7777,
            0o755
        );
        assert_eq!(
            verified_sums(&directory, "1.2.3").unwrap().as_deref(),
            Some("sums\n")
        );
        // Replaced at once, never appended to.
        keep_verified_sums(&directory, "1.2.3", "other\n").unwrap();
        assert_eq!(
            verified_sums(&directory, "1.2.3").unwrap().as_deref(),
            Some("other\n")
        );
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);

        fs::File::create(&path)
            .unwrap()
            .set_len(MAX_SUMS_BYTES + 1)
            .unwrap();
        assert!(verified_sums(&directory, "1.2.3").is_err());
        assert!(verified_sums(&directory, "../1.2.3").is_err());
        assert!(keep_verified_sums(&directory, "1.2.3/..", "sums\n").is_err());
    }

    #[test]
    fn fetches_a_release_from_a_server_trusted_by_its_root() {
        let bytes = archive(&[BINARY]);
        let directory = TempDir::new().unwrap();
        let root = directory.path().join("root.pem");
        let base = serve(release_files(bytes), &root);
        let mut release = Release {
            version: "1.2.3".to_owned(),
            base: format!("{base}/"),
            root: Some(root),
        };
        let staging = TempDir::new().unwrap();
        let staged = download(&release, "x86_64", staging.path()).unwrap();
        assert_eq!(staged.sha256, sha256(CONTENT));

        release.root = None;
        assert!(download(&release, "x86_64", staging.path()).is_err());
    }

    #[test]
    fn latest_version_follows_the_redirect_to_the_release_tag() {
        let redirect = |location: &str| {
            format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n")
        };
        let tags = "https://github.com/pierregueroult/k1ss/releases";
        let answers = vec![
            (
                "/latest".to_owned(),
                redirect(&format!("{tags}/tag/v1.2.3")),
                Vec::new(),
            ),
            ("/no-tag".to_owned(), redirect(tags), Vec::new()),
            (
                "/bad-tag".to_owned(),
                redirect(&format!("{tags}/tag/v1.2.3%20;")),
                Vec::new(),
            ),
            (
                "/not-a-tag".to_owned(),
                redirect(&format!("{tags}/tag/latest")),
                Vec::new(),
            ),
            (
                "/found".to_owned(),
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n".to_owned(),
                b"ok".to_vec(),
            ),
            (
                "/none".to_owned(),
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n".to_owned(),
                Vec::new(),
            ),
        ];
        let directory = TempDir::new().unwrap();
        let root = directory.path().join("root.pem");
        let base = serve_answers(answers, &root);
        let latest = |path: &str| latest_version(&format!("{base}{path}"), Some(&root));

        assert_eq!(latest("/latest").unwrap(), "1.2.3");
        for path in ["/no-tag", "/bad-tag", "/not-a-tag", "/found", "/none"] {
            assert!(latest(path).is_err(), "{path}");
        }
        assert!(latest_version(&format!("{base}/latest"), None).is_err());
    }
}
