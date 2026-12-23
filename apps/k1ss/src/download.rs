use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use ureq::tls::{PemItem, RootCerts, TlsConfig};

/// A pinned release artifact: its HTTPS URL, its SHA-256 and the largest size accepted.
pub(crate) struct Pinned<'a> {
    pub(crate) label: &'a str,
    pub(crate) url: &'a str,
    pub(crate) sha256: &'a str,
    pub(crate) max_bytes: u64,
}

/// Downloads a pinned artifact into a temporary file inside `directory`.
/// The file is returned only once its SHA-256 matches the pin.
/// `root` is a PEM file replacing the public roots.
pub(crate) fn fetch(
    pinned: &Pinned<'_>,
    directory: &Path,
    root: Option<&Path>,
) -> Result<NamedTempFile> {
    let mut response = agent(root, true)?
        .get(pinned.url)
        .call()
        .with_context(|| format!("Failed to download the {}", pinned.label))?;
    let mut staged = NamedTempFile::new_in(directory)?;
    verify(response.body_mut().as_reader(), &mut staged, pinned)?;
    staged.as_file().sync_all()?;
    Ok(staged)
}

/// Downloads a small text file that no pin covers, such as a list of checksums.
pub(crate) fn fetch_text(
    label: &str,
    url: &str,
    max_bytes: u64,
    root: Option<&Path>,
) -> Result<String> {
    agent(root, true)?
        .get(url)
        .call()
        .and_then(|mut response| {
            response
                .body_mut()
                .with_config()
                .limit(max_bytes)
                .read_to_string()
        })
        .with_context(|| format!("Failed to download the {label}"))
}

/// Requests `url` without following its redirect, and returns where it points.
pub(crate) fn redirect_location(label: &str, url: &str, root: Option<&Path>) -> Result<String> {
    let response = agent(root, false)?
        .get(url)
        .call()
        .with_context(|| format!("Failed to find the {label}"))?;
    ensure!(
        response.status().is_redirection(),
        "Failed to find the {label}: {url} answered {} instead of a redirect",
        response.status()
    );
    let location = response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .with_context(|| format!("Failed to find the {label}: the redirect has no location"))?;
    Ok(location.to_owned())
}

/// An HTTPS agent; with `follow_redirects` false, a redirect is returned as
/// the response.
fn agent(root: Option<&Path>, follow_redirects: bool) -> Result<ureq::Agent> {
    let mut config = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(180)));
    if !follow_redirects {
        config = config.max_redirects(0);
    }
    if let Some(path) = root {
        let roots = TlsConfig::builder()
            .root_certs(root_certificates(path)?)
            .build();
        config = config.tls_config(roots);
    }
    Ok(ureq::Agent::new_with_config(config.build()))
}

fn root_certificates(path: &Path) -> Result<RootCerts> {
    let invalid = || format!("Invalid root certificate {}", path.display());
    let pem = fs::read(path).with_context(invalid)?;
    let mut certificates = Vec::new();
    for item in ureq::tls::parse_pem(&pem) {
        if let PemItem::Certificate(certificate) = item.with_context(invalid)? {
            certificates.push(certificate);
        }
    }
    ensure!(!certificates.is_empty(), invalid());
    Ok(RootCerts::from(certificates))
}

/// Copies `source` into `target` while hashing it, and fails unless the size stays
/// within the pin's limit and the SHA-256 matches.
pub(crate) fn verify(
    source: impl Read,
    target: &mut impl Write,
    pinned: &Pinned<'_>,
) -> Result<()> {
    let digest = copy_hashing(source, target, pinned.label, pinned.max_bytes)?;
    ensure!(
        digest == pinned.sha256,
        "{} SHA-256 verification failed",
        pinned.label
    );
    Ok(())
}

/// Copies at most `max_bytes` of `source` into `target` and returns their SHA-256.
pub(crate) fn copy_hashing(
    mut source: impl Read,
    target: &mut (impl Write + ?Sized),
    label: &str,
    max_bytes: u64,
) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        bytes += read as u64;
        ensure!(
            bytes <= max_bytes,
            "{label} exceeds the supported download size"
        );
        hasher.update(&buffer[..read]);
        target.write_all(&buffer[..read])?;
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}
