use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json";

#[derive(Deserialize)]
struct Token {
    token: String,
}

pub(super) fn reference(input: &str) -> Option<(String, &str)> {
    let input = input.strip_prefix("docker.io/").unwrap_or(input);
    let (path, version) = if let Some((path, digest)) = input.split_once('@') {
        if !valid_digest(digest) {
            return None;
        }
        (path, digest)
    } else {
        input.rsplit_once(':').unwrap_or((input, "latest"))
    };
    if version.is_empty()
        || version.len() > 128
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:".contains(&byte))
        || path.len() > 255
        || path.split('/').count() > 2
        || !path.split('/').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                && part
                    .as_bytes()
                    .last()
                    .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                && part.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
                })
        })
        || path
            .split_once('/')
            .is_some_and(|(first, _)| first.contains('.'))
    {
        return None;
    }
    let repository = if path.contains('/') {
        path.to_owned()
    } else {
        format!("library/{path}")
    };
    Some((repository, version))
}

pub(super) fn valid_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(in crate::applications) fn resolve(input: &str) -> Result<String> {
    let (repository, version) =
        reference(input).context("Unsupported Docker Hub image reference")?;
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(8)))
        .build();
    let client = ureq::Agent::new_with_config(config);
    let token: Token = client
        .get("https://auth.docker.io/token")
        .query("service", "registry.docker.io")
        .query("scope", format!("repository:{repository}:pull"))
        .call()
        .context("Docker Hub authentication failed")?
        .body_mut()
        .with_config()
        .limit(32_768)
        .read_json()?;
    let mut response = client
        .get(format!(
            "https://registry-1.docker.io/v2/{repository}/manifests/{version}"
        ))
        .header("Accept", ACCEPT)
        .header("Authorization", format!("Bearer {}", token.token))
        .call()
        .context("Docker Hub manifest is unavailable")?;
    let expected = response
        .headers()
        .get("docker-content-digest")
        .and_then(|header| header.to_str().ok())
        .map(str::to_owned);
    let content = response
        .body_mut()
        .with_config()
        .limit(4_194_304)
        .read_to_vec()?;
    let hex: String = Sha256::digest(&content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let digest = format!("sha256:{hex}");
    ensure!(
        expected.as_deref() == Some(digest.as_str()),
        "Registry manifest digest mismatch"
    );
    ensure!(
        !valid_digest(version) || version == digest,
        "Registry returned another image digest"
    );
    Ok(format!("docker.io/{repository}@{digest}"))
}
