//! Downloads a published release and stages its binary once the checksum of its
//! archive matched `SHA256SUMS`.

#![cfg_attr(
    not(test),
    expect(dead_code, reason = "used by the update flow, not wired yet")
)]

use std::{
    fs::Permissions,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use tempfile::NamedTempFile;

use crate::download::{self, Pinned};

const MAX_RELEASE_BYTES: u64 = 128 * 1024 * 1024;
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

/// Downloads the archive of `architecture` and extracts its binary into `staging`.
pub(crate) fn fetch_binary(
    release: &Release,
    architecture: &str,
    staging: &Path,
) -> Result<Staged> {
    let archive = archive_name(&release.version, architecture)?;
    let url = format!(
        "{}/v{}",
        release.base.trim_end_matches('/'),
        release.version
    );
    let root = release.root.as_deref();
    let sums = download::fetch_text(
        "SHA256SUMS of the release",
        &format!("{url}/SHA256SUMS"),
        MAX_SUMS_BYTES,
        root,
    )?;
    stage(
        &archive,
        architecture,
        &sums,
        staging,
        MAX_RELEASE_BYTES,
        |sha256| {
            let url = format!("{url}/{archive}");
            download::fetch(&archive_pin(&archive, &url, sha256), staging, root)
        },
    )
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
fn archive_name(version: &str, architecture: &str) -> Result<String> {
    ensure!(
        version.starts_with(|first: char| first.is_ascii_digit())
            && version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte)),
        "Invalid release version {version:?}"
    );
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
        let error = fetch_binary(&release, "x86_64", staging.path())
            .err()
            .unwrap();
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
            fetch_binary(&release, architecture, staging.path())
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
                let Some((_, body)) = files.iter().find(|(name, _)| name == path) else {
                    continue;
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
                stream.conn.send_close_notify();
                stream.flush().unwrap();
            }
        });
        base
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
        let staged = fetch_binary(&release, "x86_64", staging.path()).unwrap();
        assert_eq!(staged.sha256, sha256(CONTENT));

        release.root = None;
        assert!(fetch_binary(&release, "x86_64", staging.path()).is_err());
    }
}
