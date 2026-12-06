use std::{process::Stdio, time::Duration};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::stream;
use sea_orm::DatabaseConnection;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::OwnedSemaphorePermit,
    time::timeout,
};

use super::{Store, command, git_output, tokens, valid_name};
use crate::auth::AuthError;

const MAX_REQUEST: usize = 32 * 1024 * 1024;
const MAX_RESPONSE: usize = 128 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(60);

pub(crate) fn routes(database: DatabaseConnection, store: Store) -> Router {
    Router::new()
        .route("/{repository}/info/refs", get(discover))
        .route("/{repository}/{service}", post(exchange))
        .with_state((database, store))
}

#[derive(Clone, Copy)]
enum Service {
    Upload,
    Receive,
}

impl Service {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "git-upload-pack" => Some(Self::Upload),
            "git-receive-pack" => Some(Self::Receive),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Upload => "git-upload-pack",
            Self::Receive => "git-receive-pack",
        }
    }

    fn write(self) -> bool {
        matches!(self, Self::Receive)
    }
}

async fn discover(
    State((database, store)): State<(DatabaseConnection, Store)>,
    Path(repository): Path<String>,
    request: Request,
) -> Response {
    let Some(service) = request
        .uri()
        .query()
        .and_then(|query| query.strip_prefix("service="))
        .and_then(Service::parse)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    handle(database, store, repository, service, request).await
}

async fn exchange(
    State((database, store)): State<(DatabaseConnection, Store)>,
    Path((repository, service)): Path<(String, String)>,
    request: Request,
) -> Response {
    let Some(service) = Service::parse(&service) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let expected = format!("application/x-{}-request", service.name());
    if request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        != Some(expected.as_str())
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    handle(database, store, repository, service, request).await
}

async fn handle(
    database: DatabaseConnection,
    store: Store,
    repository: String,
    service: Service,
    request: Request,
) -> Response {
    let Some(name) = repository
        .strip_suffix(".git")
        .filter(|name| valid_name(name))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if let Err(error) = tokens::authorize(&database, authorization, name, service.write()).await {
        return match error {
            AuthError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                [(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("Basic realm=\"k1ss Git\""),
                )],
            )
                .into_response(),
            AuthError::Forbidden => StatusCode::FORBIDDEN.into_response(),
            error => error.into_response(),
        };
    }
    let Ok(permit) = store.requests.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match timeout(DEADLINE, run(&store, name, service, request, permit)).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => {
            eprintln!("Git request failed for {name}: {error:#}");
            StatusCode::BAD_GATEWAY.into_response()
        }
        Err(_) => StatusCode::GATEWAY_TIMEOUT.into_response(),
    }
}

async fn run(
    store: &Store,
    name: &str,
    service: Service,
    request: Request,
    permit: OwnedSemaphorePermit,
) -> Result<Response> {
    let (parts, body) = request.into_parts();
    let discovery = parts.method == Method::GET;
    let body = if discovery {
        Bytes::new()
    } else {
        match to_bytes(body, MAX_REQUEST).await {
            Ok(body) => body,
            Err(_) => return Ok(StatusCode::PAYLOAD_TOO_LARGE.into_response()),
        }
    };
    let path = store.path(name);
    let _push = if service.write() && !discovery {
        Some(store.pushes.lock().await)
    } else {
        None
    };
    let stage = if tokio::fs::try_exists(&path).await? {
        None
    } else if service.write() {
        Some(store.stage(name).await?)
    } else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let root = stage
        .as_ref()
        .map_or_else(|| store.root.as_path(), |directory| directory.path());
    let endpoint = if discovery {
        "info/refs"
    } else {
        service.name()
    };
    let mut command = command();
    command
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("GIT_CONFIG_COUNT", "4")
        .env("GIT_CONFIG_KEY_0", "transfer.hideRefs")
        .env("GIT_CONFIG_VALUE_0", "refs/")
        .env("GIT_CONFIG_KEY_1", "transfer.hideRefs")
        .env("GIT_CONFIG_VALUE_1", "!refs/heads/")
        .env("GIT_CONFIG_KEY_2", "receive.maxInputSize")
        .env("GIT_CONFIG_VALUE_2", MAX_REQUEST.to_string())
        .env("GIT_CONFIG_KEY_3", "http.maxRequestBuffer")
        .env("GIT_CONFIG_VALUE_3", MAX_REQUEST.to_string())
        .env("PATH_INFO", format!("/{name}.git/{endpoint}"))
        .env("REMOTE_USER", "k1ss")
        .env("REQUEST_METHOD", parts.method.as_str())
        .env("CONTENT_LENGTH", body.len().to_string())
        .env("QUERY_STRING", parts.uri.query().unwrap_or(""))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    for (header, environment) in [
        ("content-type", "CONTENT_TYPE"),
        ("content-encoding", "HTTP_CONTENT_ENCODING"),
        ("git-protocol", "HTTP_GIT_PROTOCOL"),
    ] {
        if let Some(value) = parts
            .headers
            .get(header)
            .and_then(|value| value.to_str().ok())
        {
            command.env(environment, value);
        }
    }
    let mut child = command
        .spawn()
        .context("Failed to start git http-backend")?;
    let mut input = child.stdin.take().context("Missing Git stdin")?;
    let output = child.stdout.take().context("Missing Git stdout")?;
    let write = async move {
        if let Err(error) = input.write_all(&body).await
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(error);
        }
        Ok(())
    };
    let read = async move {
        let mut bytes = Vec::new();
        output
            .take(MAX_RESPONSE as u64 + 1)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > MAX_RESPONSE {
            return Err(std::io::Error::other(
                "Git response exceeds the configured limit",
            ));
        }
        Ok(bytes)
    };
    let (_, bytes) = tokio::try_join!(write, read)?;
    let status = child.wait().await?;
    ensure!(status.success(), "Git HTTP backend failed ({status})");
    let response = response(bytes, permit)?;
    if !discovery
        && response.status().is_success()
        && let Some(stage) = stage
    {
        let candidate = stage.path().join(format!("{name}.git"));
        let branches = Store::branches(&candidate).await?;
        if let Some(first) = branches.first() {
            if !branches.iter().any(|branch| branch.name == "main") {
                git_output(command_git_dir(&candidate).args([
                    "symbolic-ref",
                    "HEAD",
                    &format!("refs/heads/{}", first.name),
                ]))
                .await?;
            }
            tokio::fs::rename(candidate, path).await?;
        }
    }
    Ok(response)
}

fn command_git_dir(path: &std::path::Path) -> tokio::process::Command {
    let mut command = command();
    command.arg("--git-dir").arg(path);
    command
}

fn response(bytes: Vec<u8>, permit: OwnedSemaphorePermit) -> Result<Response> {
    let boundary = bytes
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .filter(|offset| *offset <= 8192)
        .context("Invalid Git CGI headers")?;
    let headers = std::str::from_utf8(&bytes[..boundary])?;
    let mut response = Response::builder().header(header::CACHE_CONTROL, "no-store");
    for line in headers.lines() {
        let (name, value) = line.split_once(':').context("Invalid Git CGI header")?;
        if name.eq_ignore_ascii_case("status") {
            let code = value
                .split_whitespace()
                .next()
                .context("Missing Git CGI status")?;
            response = response.status(StatusCode::from_bytes(code.as_bytes())?);
        } else if name.eq_ignore_ascii_case("content-type") {
            response = response.header(header::CONTENT_TYPE, value.trim());
        }
    }
    let body = Bytes::from(bytes).slice(boundary + 4..);
    let stream = stream::unfold((body, permit), |(mut bytes, permit)| async move {
        if bytes.is_empty() {
            return None;
        }
        let chunk = bytes.split_to(bytes.len().min(64 * 1024));
        Some((Ok::<_, std::io::Error>(chunk), (bytes, permit)))
    });
    Ok(response.body(Body::from_stream(stream))?)
}

#[cfg(test)]
mod tests {
    use axum::{Router, http::StatusCode};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use hyper::server::conn::http1;
    use hyper_util::{rt::TokioIo, service::TowerToHyperService};
    use sea_orm::{ActiveValue::Set, EntityTrait, prelude::DateTimeUtc};
    use tokio::{net::TcpListener, process::Command};
    use uuid::Uuid;

    use super::*;
    use crate::{database::entity::user, repositories::tokens::IssueToken};

    #[tokio::test]
    async fn first_push_creates_private_repository_and_scopes_tokens() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("repositories");
        let store = Store::new(root);
        let database = crate::database::open(&directory.path().join("test.db")).await?;
        let now = DateTimeUtc::UNIX_EPOCH;
        user::Entity::insert(user::ActiveModel {
            id: Set("test-owner".to_owned()),
            name: Set("Owner".to_owned()),
            email: Set("owner@example.test".to_owned()),
            role: Set("owner".to_owned()),
            email_verified: Set(false),
            created_at: Set(now),
            updated_at: Set(now),
        })
        .exec(&database)
        .await?;

        let issue = async |name: &str, can_push: bool| -> Result<_> {
            let token = tokens::issue(
                &database,
                "test-owner".to_owned(),
                IssueToken {
                    repository: name.to_owned(),
                    can_push,
                },
            )
            .await?;
            let value = serde_json::to_value(token)?;
            let id: Uuid = serde_json::from_value(value["id"].clone())?;
            let secret = value["token"].as_str().context("missing token")?;
            Ok((id, STANDARD.encode(format!("k1ss:{secret}"))))
        };
        let (writer_id, writer) = issue("demo", true).await?;
        let (_, reader) = issue("demo", false).await?;
        let (_, other) = issue("other", true).await?;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let router = Router::new().nest("/git", routes(database.clone(), store.clone()));
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let router = router.clone();
                tokio::spawn(async move {
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router))
                        .await;
                });
            }
        });
        let remote = format!("http://{address}/git/demo.git");
        let anonymous_url = format!("{remote}/info/refs?service=git-upload-pack");
        let anonymous =
            tokio::task::spawn_blocking(move || ureq::get(&anonymous_url).call()).await?;
        assert!(
            matches!(anonymous, Err(ureq::Error::StatusCode(code)) if code == StatusCode::UNAUTHORIZED.as_u16())
        );

        let work = directory.path().join("work");
        tokio::fs::create_dir(&work).await?;
        git(&work, None, &["init", "-b", "main"], true).await?;
        git(
            &work,
            None,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "--allow-empty",
                "-m",
                "First",
            ],
            true,
        )
        .await?;

        git(&work, Some(&reader), &["push", &remote, "HEAD:main"], false).await?;
        git(&work, Some(&other), &["push", &remote, "HEAD:main"], false).await?;
        assert!(store.list().await?.is_empty());
        git(&work, Some(&writer), &["push", &remote, "HEAD:main"], true).await?;
        git(
            &work,
            Some(&writer),
            &["push", &remote, "HEAD:refs/heads/feature/demo"],
            true,
        )
        .await?;
        assert_eq!(store.list().await?, ["demo"]);
        let branches = Store::branches(&store.path("demo")).await?;
        assert_eq!(
            branches
                .into_iter()
                .map(|branch| branch.name)
                .collect::<Vec<_>>(),
            ["feature/demo", "main"]
        );
        git(&work, Some(&reader), &["clone", &remote, "clone"], true).await?;
        git(
            &work,
            Some(&reader),
            &["push", &remote, "HEAD:blocked"],
            false,
        )
        .await?;

        git(
            &work.join("clone"),
            None,
            &["rev-parse", "--verify", "HEAD"],
            true,
        )
        .await?;
        git(
            &work,
            Some(&writer),
            &["push", &remote, "HEAD:refs/tags/blocked"],
            false,
        )
        .await?;
        git(
            &work,
            Some(&writer),
            &["push", &remote, ":refs/heads/feature/demo"],
            true,
        )
        .await?;
        git(
            &work.join("clone"),
            Some(&reader),
            &["fetch", "--prune"],
            true,
        )
        .await?;
        assert_eq!(Store::branches(&store.path("demo")).await?.len(), 1);

        tokens::revoke(&database, writer_id).await?;
        git(&work, Some(&writer), &["ls-remote", &remote], false).await?;
        git(&work, Some(&reader), &["ls-remote", &remote], true).await?;
        server.abort();
        Ok(())
    }

    async fn git(
        directory: &std::path::Path,
        token: Option<&str>,
        args: &[&str],
        success: bool,
    ) -> Result<()> {
        let mut command = Command::new("git");
        command
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .kill_on_drop(true);
        if let Some(token) = token {
            command.args([
                "-c",
                &format!("http.extraHeader=Authorization: Basic {token}"),
            ]);
        }
        let output = timeout(Duration::from_secs(10), command.args(args).output()).await??;
        ensure!(
            output.status.success() == success,
            "Unexpected result for git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }
}
