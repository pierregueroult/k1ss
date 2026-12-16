use std::{
    io::{Read, Write},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

/// A pinned release artifact: its HTTPS URL, its SHA-256 and the largest size accepted.
pub(crate) struct Pinned<'a> {
    pub(crate) label: &'a str,
    pub(crate) url: &'a str,
    pub(crate) sha256: &'a str,
    pub(crate) max_bytes: u64,
}

/// Downloads a pinned artifact into a temporary file inside `directory`.
/// The file is returned only once its SHA-256 matches the pin.
pub(crate) fn fetch(pinned: &Pinned<'_>, directory: &Path) -> Result<NamedTempFile> {
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(180)))
        .build();
    let mut response = ureq::Agent::new_with_config(config)
        .get(pinned.url)
        .call()
        .with_context(|| format!("Failed to download the {}", pinned.label))?;
    let mut staged = NamedTempFile::new_in(directory)?;
    verify(response.body_mut().as_reader(), &mut staged, pinned)?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

/// Copies `source` into `target` while hashing it, and fails unless the size stays
/// within the pin's limit and the SHA-256 matches.
pub(crate) fn verify(
    mut source: impl Read,
    target: &mut impl Write,
    pinned: &Pinned<'_>,
) -> Result<()> {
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
            bytes <= pinned.max_bytes,
            "{} exceeds the supported download size",
            pinned.label
        );
        hasher.update(&buffer[..read]);
        target.write_all(&buffer[..read])?;
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    ensure!(
        digest == pinned.sha256,
        "{} SHA-256 verification failed",
        pinned.label
    );
    Ok(())
}
