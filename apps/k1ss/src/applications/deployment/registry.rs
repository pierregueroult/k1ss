use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::tls::{Certificate, RootCerts, TlsConfig};

use crate::builds::{pki::Credentials, registry_service};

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

/// The repository and version of an image deployed from a build: a pinned
/// private reference, or a Docker Hub one for builds made before the private
/// registry. User-typed images only go through [`reference`].
pub(super) fn built_reference(input: &str) -> Option<(String, &str)> {
    match private_reference(input) {
        Some((path, digest)) => Some((format!("{}/{path}", registry_service::ADDRESS), digest)),
        None => reference(input),
    }
}

/// Parses `10.77.0.1:5000/k1ss/<application>/<component>@sha256:<hex>`, the
/// only form accepted for the private registry: pinned and under `k1ss/`.
fn private_reference(input: &str) -> Option<(&str, &str)> {
    let (path, digest) = input
        .strip_prefix(registry_service::ADDRESS)?
        .strip_prefix('/')?
        .split_once('@')?;
    let parts: Vec<&str> = path.split('/').collect();
    let valid = valid_digest(digest)
        && path.len() <= 255
        && parts.len() == 3
        && parts[0] == "k1ss"
        && parts.iter().all(|part| {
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
        });
    valid.then_some((path, digest))
}

/// Checks that the private registry holds `repository@digest`, trusting only
/// the internal CA and authenticating with the pull account.
fn resolve_private(
    host: &str,
    repository: &str,
    digest: &str,
    ca_pem: &[u8],
    user: &str,
    password: &str,
) -> Result<String> {
    let ca = Certificate::from_pem(ca_pem).context("Invalid build CA certificate")?;
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::Specific(Arc::new(vec![ca])))
        .build();
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(8)))
        .tls_config(tls)
        .build();
    let response = ureq::Agent::new_with_config(config)
        .head(format!("https://{host}/v2/{repository}/manifests/{digest}"))
        .header("Accept", ACCEPT)
        .header(
            "Authorization",
            format!("Basic {}", STANDARD.encode(format!("{user}:{password}"))),
        )
        .call()
        .context("Private registry manifest is unavailable")?;
    let returned = response
        .headers()
        .get("docker-content-digest")
        .and_then(|header| header.to_str().ok());
    ensure!(
        returned == Some(digest),
        "Registry returned another image digest"
    );
    Ok(format!("{host}/{repository}@{digest}"))
}

fn resolve_private_image(repository: &str, digest: &str) -> Result<String> {
    let build = registry_service::build_dir(Path::new(crate::path::DATA_DIR));
    let ca_pem = std::fs::read(build.join("ca.pem"))
        .context("The private registry CA is only available on the controller")?;
    let credentials = Credentials::load_or_create(&build)?;
    resolve_private(
        registry_service::ADDRESS,
        repository,
        digest,
        &ca_pem,
        &credentials.pull_user,
        &credentials.pull_password,
    )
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
    if let Some((repository, digest)) = private_reference(input) {
        return resolve_private_image(repository, digest);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn private_reference_requires_a_digest_under_the_k1ss_prefix() {
        assert_eq!(
            private_reference(&format!("10.77.0.1:5000/k1ss/a/b@{DIGEST}")),
            Some(("k1ss/a/b", DIGEST))
        );
        for refused in [
            "10.77.0.1:5000/k1ss/a/b:latest".to_owned(),
            "10.77.0.1:5000/k1ss/a/b".to_owned(),
            format!("10.77.0.2:5000/k1ss/a/b@{DIGEST}"),
            format!("10.77.0.1:5001/k1ss/a/b@{DIGEST}"),
            format!("registry.example.com/k1ss/a/b@{DIGEST}"),
            format!("10.77.0.1:5000/other/a/b@{DIGEST}"),
            format!("10.77.0.1:5000/k1ss/a@{DIGEST}"),
            format!("10.77.0.1:5000/k1ss/a/b/c@{DIGEST}"),
            format!("10.77.0.1:5000/k1ss/A/b@{DIGEST}"),
            format!("10.77.0.1:5000/k1ss/../b@{DIGEST}"),
            "10.77.0.1:5000/k1ss/a/b@sha256:short".to_owned(),
        ] {
            assert_eq!(private_reference(&refused), None, "{refused}");
            assert!(reference(&refused).is_none(), "{refused}");
            assert!(resolve(&refused).is_err(), "{refused}");
        }
        assert_eq!(
            reference(&format!("docker.io/library/x@{DIGEST}")),
            Some(("library/x".to_owned(), DIGEST))
        );
        assert_eq!(
            private_reference(&format!("docker.io/library/x@{DIGEST}")),
            None
        );
    }

    /// Serves one HTTPS request with a certificate issued by `authority` for
    /// 127.0.0.1 and answers 200 with `returned` as the manifest digest when
    /// the request carries `expected_auth`, 401 otherwise.
    fn registry_stub(
        authority: &crate::builds::pki::Authority,
        returned: &'static str,
        expected_auth: String,
    ) -> Result<(String, std::thread::JoinHandle<String>)> {
        use std::io::{BufRead, BufReader, Write};
        use tokio_rustls::rustls::{
            ServerConfig, ServerConnection, StreamOwned,
            crypto::aws_lc_rs,
            pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
        };

        let issued = authority.issue(
            "k1ss-registry",
            &[crate::builds::pki::San::Ip("127.0.0.1".parse()?)],
            false,
        )?;
        let chain = vec![CertificateDer::from_pem_slice(issued.cert_pem.as_bytes())?];
        let key = PrivateKeyDer::from_pem_slice(issued.key_pem.as_bytes())?;
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(chain, key)?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let host = listener.local_addr()?.to_string();
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().expect("accept");
            let connection = ServerConnection::new(Arc::new(config)).expect("tls");
            let mut stream = StreamOwned::new(connection, socket);
            let mut request = String::new();
            let mut reader = BufReader::new(&mut stream);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            let authorized = request
                .lines()
                .any(|line| line.eq_ignore_ascii_case(&format!("authorization: {expected_auth}")));
            let response = if authorized {
                format!(
                    "HTTP/1.1 200 OK\r\nDocker-Content-Digest: {returned}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned()
            };
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            stream.conn.send_close_notify();
            let _ = stream.flush();
            request
        });
        Ok((host, server))
    }

    #[test]
    fn private_registry_is_checked_with_the_internal_ca_and_pull_account() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let authority = crate::builds::pki::Authority::load_or_create(directory.path())?;
        let auth = format!("Basic {}", STANDARD.encode("k1ss-pull:secret"));

        let (host, server) = registry_stub(&authority, DIGEST, auth.clone())?;
        let resolved = resolve_private(
            &host,
            "k1ss/a/b",
            DIGEST,
            authority.ca_pem().as_bytes(),
            "k1ss-pull",
            "secret",
        )?;
        assert_eq!(resolved, format!("{host}/k1ss/a/b@{DIGEST}"));
        let request = server.join().expect("server");
        assert!(
            request.starts_with(&format!("HEAD /v2/k1ss/a/b/manifests/{DIGEST} HTTP/1.1")),
            "{request}"
        );

        let other = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
        let (host, server) = registry_stub(&authority, other, auth.clone())?;
        let error = resolve_private(
            &host,
            "k1ss/a/b",
            DIGEST,
            authority.ca_pem().as_bytes(),
            "k1ss-pull",
            "secret",
        )
        .expect_err("a different digest is refused");
        assert!(
            error.to_string().contains("another image digest"),
            "{error:#}"
        );
        server.join().expect("server");

        let (host, server) = registry_stub(&authority, DIGEST, auth.clone())?;
        assert!(
            resolve_private(
                &host,
                "k1ss/a/b",
                DIGEST,
                authority.ca_pem().as_bytes(),
                "k1ss-pull",
                "wrong",
            )
            .is_err()
        );
        server.join().expect("server");

        let foreign = tempfile::tempdir()?;
        let foreign = crate::builds::pki::Authority::load_or_create(foreign.path())?;
        let (host, server) = registry_stub(&authority, DIGEST, auth)?;
        assert!(
            resolve_private(
                &host,
                "k1ss/a/b",
                DIGEST,
                foreign.ca_pem().as_bytes(),
                "k1ss-pull",
                "secret",
            )
            .is_err()
        );
        server.join().expect("server");
        Ok(())
    }
}
