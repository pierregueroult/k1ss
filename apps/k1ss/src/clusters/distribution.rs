use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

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

pub(super) fn cached_path(directory: &Path) -> PathBuf {
    directory.join("k3s").join(VERSION).join("k3s")
}

pub(crate) fn stage(directory: &Path) -> Result<PathBuf> {
    let artifact = artifact(std::env::consts::ARCH)?;
    let directory = directory.join("k3s").join(VERSION);
    fs::create_dir_all(&directory)?;
    let destination = directory.join("k3s");

    match File::open(&destination) {
        Ok(mut file) => {
            verify(&mut file, &mut io::sink(), artifact.sha256)?;
            return Ok(destination);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let config = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(180)))
        .build();
    let url = format!("{RELEASE_ROOT}/{VERSION}/{}", artifact.name);
    let mut response = ureq::Agent::new_with_config(config)
        .get(&url)
        .call()
        .context("Failed to download the K3s binary")?;

    let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
    verify(
        response.body_mut().as_reader(),
        &mut staged,
        artifact.sha256,
    )?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    staged.as_file().sync_all()?;
    match staged.persist_noclobber(&destination) {
        Ok(_) => File::open(&directory)?.sync_all()?,
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            verify(
                &mut File::open(&destination)?,
                &mut io::sink(),
                artifact.sha256,
            )?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(destination)
}

fn verify(mut source: impl Read, target: &mut impl Write, expected: &str) -> Result<()> {
    let mut hasher = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        ensure!(
            bytes <= MAX_BINARY_BYTES,
            "K3s binary exceeds the supported download size"
        );
        hasher.update(&buffer[..read]);
        target.write_all(&buffer[..read])?;
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ensure!(digest == expected, "K3s binary SHA-256 verification failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_before_the_caller_can_publish_the_binary() -> Result<()> {
        let bytes = b"abc";
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let mut output = Vec::new();
        verify(&bytes[..], &mut output, expected)?;
        assert_eq!(output, bytes);
        assert!(verify(&b"tampered"[..], &mut io::sink(), expected).is_err());
        assert!(artifact("unsupported").is_err());
        Ok(())
    }
}
