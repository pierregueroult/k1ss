use std::{
    fs::{self, File},
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};

use crate::download::{self, Pinned, verify};

pub(crate) const VERSION: &str = "v1.35.11+k3s1";
const RELEASE_ROOT: &str = "https://github.com/k3s-io/k3s/releases/download";
const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;

struct Artifact {
    name: &'static str,
    sha256: &'static str,
}

fn artifact(architecture: &str) -> Result<Artifact> {
    match architecture {
        "x86_64" => Ok(Artifact {
            name: "k3s",
            sha256: "d8f79c8c5773ba5ac5709f20e2ad79019f2e61c9674a3a5d60b366f597cb5e97",
        }),
        "aarch64" => Ok(Artifact {
            name: "k3s-arm64",
            sha256: "089e966dccae8165de3903b19e794b6fa64e5a23a8d9c891d2ad871c7d0daf09",
        }),
        _ => bail!("K3s is unavailable for {architecture} in this release of k1ss"),
    }
}

pub(crate) fn cached_path(directory: &Path) -> PathBuf {
    directory.join("k3s").join(VERSION).join("k3s")
}

pub(crate) fn stage(directory: &Path) -> Result<PathBuf> {
    let artifact = artifact(std::env::consts::ARCH)?;
    let directory = directory.join("k3s").join(VERSION);
    fs::create_dir_all(&directory)?;
    let destination = directory.join("k3s");
    let url = format!("{RELEASE_ROOT}/{VERSION}/{}", artifact.name);
    let pinned = pinned(&url, artifact.sha256);

    match File::open(&destination) {
        Ok(mut file) => {
            verify(&mut file, &mut io::sink(), &pinned)?;
            return Ok(destination);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let staged = download::fetch(&pinned, &directory, None)?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    staged.as_file().sync_all()?;
    match staged.persist_noclobber(&destination) {
        Ok(_) => File::open(&directory)?.sync_all()?,
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            verify(&mut File::open(&destination)?, &mut io::sink(), &pinned)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(destination)
}

fn pinned<'a>(url: &'a str, sha256: &'a str) -> Pinned<'a> {
    Pinned {
        label: "K3s binary",
        url,
        sha256,
        max_bytes: MAX_BINARY_BYTES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_before_the_caller_can_publish_the_binary() -> Result<()> {
        let bytes = b"abc";
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let pinned = pinned("https://example.invalid/k3s", expected);
        let mut output = Vec::new();
        verify(&bytes[..], &mut output, &pinned)?;
        assert_eq!(output, bytes);
        assert!(verify(&b"tampered"[..], &mut io::sink(), &pinned).is_err());
        let small = Pinned {
            max_bytes: 2,
            ..pinned
        };
        assert!(verify(&bytes[..], &mut io::sink(), &small).is_err());
        assert!(artifact("unsupported").is_err());
        Ok(())
    }
}
