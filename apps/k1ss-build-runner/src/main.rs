mod artifact;

use std::{env, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_rustls::TlsAcceptor;

const CAPACITY: usize = 16 * 1024 * 1024;

struct Runner {
    token: String,
    image: String,
    cache: PathBuf,
    slot: Semaphore,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let token = env::var("K1SS_BUILD_RUNNER_TOKEN").context("Missing runner token")?;
    let image = env::var("K1SS_BUILD_IMAGE").context("Missing published image repository")?;
    ensure!(
        !token.is_empty() && valid_image(&image),
        "A runner token and a Docker Hub image repository are required"
    );
    let cache = PathBuf::from(env::var_os("K1SS_BUILD_CACHE").context("Missing build cache path")?);
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&cache)?;
    let cert = env::var_os("K1SS_BUILD_TLS_CERT").context("Missing TLS certificate path")?;
    let key = env::var_os("K1SS_BUILD_TLS_KEY").context("Missing TLS private key path")?;
    let cert = CertificateDer::pem_file_iter(cert)?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(key)?;
    let tls = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(cert, key)?;
    let tls = TlsAcceptor::from(Arc::new(tls));
    let bind = env::var("K1SS_BUILD_BIND").unwrap_or_else(|_| "127.0.0.1".into());
    let listener = TcpListener::bind((bind.as_str(), 8443)).await?;
    let runner = Arc::new(Runner {
        token,
        image,
        cache,
        slot: Semaphore::new(1),
    });
    let router = Router::new()
        .route("/build", post(build))
        .with_state(runner);
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = connections.join_next(), if !connections.is_empty() => {},
            connection = listener.accept(), if connections.len() < 16 => {
                let (stream, _) = connection?;
                let tls = tls.clone();
                let service = TowerToHyperService::new(router.clone());
                connections.spawn(async move {
                    if let Ok(Ok(stream)) = timeout(Duration::from_secs(10), tls.accept(stream)).await {
                        let _ = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(10))
                            .keep_alive(false)
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                    }
                });
            }
        }
    }
}

async fn build(
    State(runner): State<Arc<Runner>>,
    request: Request,
) -> Result<Json<Value>, StatusCode> {
    let headers = request.headers();
    let expected = format!("Bearer {}", runner.token);
    if !bool::from(
        header(headers, "authorization")
            .as_bytes()
            .ct_eq(expected.as_bytes()),
    ) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let identity = header(headers, "idempotency-key").to_owned();
    let commit = header(headers, "x-k1ss-commit");
    let context = header(headers, "x-k1ss-context").to_owned();
    let dockerfile = header(headers, "x-k1ss-dockerfile").to_owned();
    if !hex(&identity, 64)
        || !matches!(commit.len(), 40 | 64)
        || !hex(commit, commit.len())
        || context.is_empty()
        || dockerfile.is_empty()
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let size = header(headers, "content-length").parse::<usize>().ok();
    if !size.is_some_and(|size| (1..=CAPACITY).contains(&size)) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let _slot = runner
        .slot
        .try_acquire()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let body = timeout(
        Duration::from_secs(20),
        to_bytes(request.into_body(), CAPACITY),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    if Some(body.len()) != size {
        return Err(StatusCode::BAD_REQUEST);
    }
    let image = artifact::build(
        &runner.cache,
        &runner.image,
        &identity,
        &context,
        &dockerfile,
        body,
    )
    .await
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok(Json(json!({"image":image})))
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_image(image: &str) -> bool {
    let Some((account, repository)) = image
        .strip_prefix("docker.io/")
        .and_then(|value| value.split_once('/'))
    else {
        return false;
    };
    [account, repository].into_iter().all(|part| {
        part.as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            && part.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte)
            })
    })
}
