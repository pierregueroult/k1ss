use std::{
    fs::{self, File},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};

use crate::download::{self, Pinned};

const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Tool {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the controller drives builds with buildctl")
    )]
    Buildctl,
    Registry,
}

struct Release {
    name: &'static str,
    version: &'static str,
    root: &'static str,
    member: &'static str,
}

struct Artifact {
    archive: &'static str,
    sha256: &'static str,
}

impl Tool {
    fn release(self) -> Release {
        match self {
            Self::Buildctl => Release {
                name: "buildctl",
                version: "v0.35.2",
                root: "https://github.com/moby/buildkit/releases/download/v0.35.2",
                member: "bin/buildctl",
            },
            Self::Registry => Release {
                name: "registry",
                version: "v3.1.4",
                root: "https://github.com/distribution/distribution/releases/download/v3.1.4",
                member: "registry",
            },
        }
    }
}

fn artifact(tool: Tool, architecture: &str) -> Result<Artifact> {
    let (archive, sha256) = match (tool, architecture) {
        (Tool::Buildctl, "x86_64") => (
            "buildkit-v0.35.2.linux-amd64.tar.gz",
            "4c4f173e211d644cc02b04f6af5701d570888edcc28509e2b2835fa1cff49b67",
        ),
        (Tool::Buildctl, "aarch64") => (
            "buildkit-v0.35.2.linux-arm64.tar.gz",
            "57def7822b3159b49843bcce41adde80f5622d0f28352acd5779a082b6ab9eb1",
        ),
        (Tool::Registry, "x86_64") => (
            "registry_3.1.4_linux_amd64.tar.gz",
            "e8bca42afb26203cab3c82dff2fafdc043d8d7e58e01171fa1726162a4f7d24e",
        ),
        (Tool::Registry, "aarch64") => (
            "registry_3.1.4_linux_arm64.tar.gz",
            "5354f954868bf14072f9720d284fa52329ac281339ef427ba844d416935f1bc6",
        ),
        _ => bail!(
            "{} is unavailable for {architecture} in this release of k1ss",
            tool.release().name
        ),
    };
    Ok(Artifact { archive, sha256 })
}

/// Returns the cached binary of `tool`, downloading and verifying its pinned
/// release archive on first use.
pub(crate) fn stage(tool: Tool, cache: &Path) -> Result<PathBuf> {
    let release = tool.release();
    let artifact = artifact(tool, std::env::consts::ARCH)?;
    let directory = cache.join(release.name).join(release.version);
    let destination = directory.join(release.name);
    // The binary is only ever published by an atomic rename after the archive
    // checksum matched, so its presence means a complete, verified extraction.
    if fs::symlink_metadata(&destination).is_ok_and(|metadata| metadata.is_file()) {
        return Ok(destination);
    }
    fs::create_dir_all(&directory)?;

    let url = format!("{}/{}", release.root, artifact.archive);
    let label = format!("{} archive", release.name);
    let archive = download::fetch(
        &Pinned {
            label: &label,
            url: &url,
            sha256: artifact.sha256,
            max_bytes: MAX_ARCHIVE_BYTES,
        },
        &directory,
    )?;
    let extraction = tempfile::tempdir_in(&directory)?;
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(archive.path())
        .arg("-C")
        .arg(extraction.path())
        .arg("--no-same-owner")
        .arg("--")
        .arg(release.member)
        .status()
        .context("Failed to run tar")?;
    ensure!(
        status.success(),
        "Failed to extract {} from {}",
        release.member,
        artifact.archive
    );
    let extracted = extraction.path().join(release.member);
    ensure!(
        fs::symlink_metadata(&extracted).is_ok_and(|metadata| metadata.is_file()),
        "{} in {} is not a regular file",
        release.member,
        artifact.archive
    );
    fs::set_permissions(&extracted, fs::Permissions::from_mode(0o755))?;
    File::open(&extracted)?.sync_all()?;
    fs::rename(&extracted, &destination)?;
    File::open(&directory)?.sync_all()?;
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_pinned_for_each_supported_architecture() -> anyhow::Result<()> {
        for tool in [Tool::Buildctl, Tool::Registry] {
            for architecture in ["x86_64", "aarch64"] {
                let artifact = artifact(tool, architecture)?;
                assert_eq!(artifact.sha256.len(), 64);
                assert!(
                    artifact
                        .sha256
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                );
            }
            assert!(artifact(tool, "riscv64").is_err());
        }
        Ok(())
    }
}
