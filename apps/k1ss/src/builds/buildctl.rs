//! Drives the BuildKit daemon of a cluster with the pinned buildctl.
//!
//! buildctl runs in the controller and talks to `buildkitd` over mutual TLS. It
//! sends the source directories, the build arguments and the secrets in the
//! BuildKit session, pushes the image with the credentials of
//! `$DOCKER_CONFIG`, and writes the image digest to the metadata file:
//! <https://github.com/moby/buildkit/blob/v0.35.2/README.md>.
//!
//! A secret in `secret` mode is passed as `--secret id=NAME,env=VAR`, so that
//! only the child environment holds its value; buildctl reads the variable when
//! the Dockerfile mounts the secret:
//! <https://github.com/moby/buildkit/blob/v0.35.2/cmd/buildctl/build/secret.go>.
//! A secret in `argument` mode is a build argument by the owner's choice: it is
//! visible in the process arguments and in the image history.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use anyhow::Context;
use tempfile::NamedTempFile;
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    process::{Child, Command},
    sync::mpsc,
    task::JoinHandle,
    time::Instant,
};

use super::{
    builder::{self, ClientPaths, Endpoint},
    log::LogSink,
    pki::Credentials,
    registry_service,
    tools::{self, Tool},
};
use crate::applications::{
    BuildInput, InputKind, connection_variables::url_password, secrets::BuildMode,
};

/// Lines of the log quoted in the error of a failed build.
const ERROR_LINES: usize = 20;
/// The system `kill`, which can signal a whole process group.
const KILL: [&str; 2] = ["/usr/bin/kill", "/bin/kill"];
/// Longest line read from buildctl; the rest of a longer line is dropped.
const MAX_READ_LINE: usize = 64 * 1024;

pub(crate) struct Request {
    pub(crate) endpoint: Endpoint,
    /// The extracted source archive.
    pub(crate) context_dir: PathBuf,
    /// The build context, relative to `context_dir`.
    pub(crate) context: String,
    /// The Dockerfile, relative to `context_dir`.
    pub(crate) dockerfile: String,
    pub(crate) image: String,
    /// Build inputs with the plain value of each secret, loaded just before the
    /// build and never logged.
    pub(crate) inputs: Vec<(BuildInput, Option<String>)>,
}

pub(crate) struct Limits {
    pub(crate) timeout: Duration,
}

#[derive(Debug, Error)]
pub(crate) enum BuildFailure {
    #[error("The build did not finish within {}", describe(*.0))]
    Timeout(Duration),
    /// buildctl failed; the message is the masked end of the log.
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    Setup(String),
}

fn describe(limit: Duration) -> String {
    let seconds = limit.as_secs();
    let (count, unit) = if seconds >= 60 && seconds.is_multiple_of(60) {
        (seconds / 60, "minute")
    } else {
        (seconds, "second")
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// Returns the arguments of buildctl and the variables of its environment.
/// The environment holds the values of the secrets in `secret` mode.
pub(crate) fn command(
    request: &Request,
    sources: &Sources,
    paths: &ClientPaths,
    metadata: &Path,
) -> (Vec<OsString>, Vec<(String, String)>) {
    let endpoint = &request.endpoint;
    let context_dir = &sources.context;
    let dockerfile_dir = sources.dockerfile.parent().unwrap_or(context_dir);
    let filename = sources
        .dockerfile
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut arguments: Vec<OsString> = vec![
        "--addr".into(),
        format!("tcp://{}:{}", endpoint.address, endpoint.port).into(),
        "--tlsservername".into(),
        endpoint.server_name.clone().into(),
        "--tlscacert".into(),
        paths.ca.clone().into(),
        "--tlscert".into(),
        paths.cert.clone().into(),
        "--tlskey".into(),
        paths.key.clone().into(),
        "build".into(),
        "--frontend".into(),
        "dockerfile.v0".into(),
        "--local".into(),
        prefixed("context=", context_dir),
        "--local".into(),
        prefixed("dockerfile=", dockerfile_dir),
        "--opt".into(),
        format!("filename={filename}").into(),
        "--progress".into(),
        "plain".into(),
        "--output".into(),
        format!("type=image,name={},push=true", request.image).into(),
        "--metadata-file".into(),
        metadata.into(),
    ];
    let mut environment = vec![(
        "DOCKER_CONFIG".to_owned(),
        paths.docker_config.to_string_lossy().into_owned(),
    )];
    for (index, (input, value)) in request.inputs.iter().enumerate() {
        match (&input.kind, value) {
            (InputKind::Plain(value), _)
            | (
                InputKind::Secret {
                    mode: BuildMode::Argument,
                    ..
                },
                Some(value),
            ) => {
                arguments.push("--opt".into());
                arguments.push(format!("build-arg:{}={value}", input.name).into());
            }
            (
                InputKind::Secret {
                    mode: BuildMode::Secret,
                    ..
                }
                | InputKind::DatabaseUrl { .. },
                Some(value),
            ) => {
                let variable = format!("K1SS_BUILD_SECRET_{index}");
                arguments.push("--secret".into());
                arguments.push(format!("id={},env={variable}", input.name).into());
                environment.push((variable, value.clone()));
            }
            // `run` refuses a secret without a value before building.
            (InputKind::Secret { .. } | InputKind::DatabaseUrl { .. }, None) => {}
        }
    }
    (arguments, environment)
}

/// The build context and Dockerfile with every symbolic link resolved.
pub(crate) struct Sources {
    pub(crate) context: PathBuf,
    pub(crate) dockerfile: PathBuf,
}

/// Resolves the context and the Dockerfile of `request` inside the extracted
/// source. A repository may commit symbolic links: one leading out of the
/// source would let buildctl upload controller files into the build, so both
/// must stay inside it once resolved. Errors name the repository-relative
/// input only.
fn resolve_sources(root: &Path, context: &str, dockerfile: &str) -> Result<Sources, BuildFailure> {
    let root = root
        .canonicalize()
        .map_err(|_| BuildFailure::Setup("The extracted source is unavailable".to_owned()))?;
    let inside = |relative: &str| {
        root.join(relative)
            .canonicalize()
            .ok()
            .filter(|path| path.starts_with(&root))
    };
    let context = inside(context)
        .filter(|path| path.is_dir())
        .ok_or_else(|| {
            BuildFailure::Setup(format!(
                "The build context {context} is not a directory inside the repository"
            ))
        })?;
    let dockerfile = inside(dockerfile)
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            BuildFailure::Setup(format!(
                "The Dockerfile {dockerfile} is not a file inside the repository"
            ))
        })?;
    Ok(Sources {
        context,
        dockerfile,
    })
}

fn prefixed(prefix: &str, path: &Path) -> OsString {
    let mut argument = OsString::from(prefix);
    argument.push(path);
    argument
}

/// What a build needs from the controller host.
struct Prepared {
    binary: PathBuf,
    paths: ClientPaths,
    push_password: String,
    /// Removed when dropped, at the end of the build.
    metadata: NamedTempFile,
}

fn prepare(data: &Path) -> anyhow::Result<Prepared> {
    let build = registry_service::build_dir(data);
    // The controller runs as a dynamic user that can only write its state
    // directory, so buildctl is staged there rather than in the cache.
    let binary =
        tools::stage(Tool::Buildctl, &build.join("tools")).context("Failed to prepare buildctl")?;
    let paths = builder::client_paths(data).context("Failed to prepare the builder credentials")?;
    let push_password = Credentials::load(&build)?.push_password;
    let metadata = tempfile::Builder::new()
        .prefix("buildctl-metadata-")
        .suffix(".json")
        .tempfile_in(&build)?;
    Ok(Prepared {
        binary,
        paths,
        push_password,
        metadata,
    })
}

/// Builds and pushes `request.image` and returns its `sha256:` digest. Every
/// secret value of the request and the push password are masked in `sink`,
/// which is finished before returning.
pub(crate) async fn run(
    request: &Request,
    limits: &Limits,
    sink: &mut LogSink,
) -> Result<String, BuildFailure> {
    mask_secrets(request, sink)?;
    let (root, context, dockerfile) = (
        request.context_dir.clone(),
        request.context.clone(),
        request.dockerfile.clone(),
    );
    let (sources, prepared) = tokio::task::spawn_blocking(move || {
        let sources = resolve_sources(&root, &context, &dockerfile)?;
        let prepared = prepare(Path::new(crate::path::DATA_DIR))
            .map_err(|error| BuildFailure::Setup(format!("{error:#}")))?;
        Ok::<_, BuildFailure>((sources, prepared))
    })
    .await
    .map_err(|error| BuildFailure::Setup(error.to_string()))??;
    sink.mask(&prepared.push_password);
    let (arguments, environment) =
        command(request, &sources, &prepared.paths, prepared.metadata.path());
    let outcome = execute(
        &prepared.binary,
        arguments,
        environment,
        prepared.metadata.path(),
        limits.timeout,
        sink,
    )
    .await;
    let finished = sink.finish();
    drop(prepared);
    let digest = outcome?;
    finished
        .map_err(|error| BuildFailure::Setup(format!("Failed to write the build log: {error}")))?;
    Ok(digest)
}

/// Masks in `sink` the value of every secret input, and the password inside
/// each database URL; refuses a secret input without a value.
fn mask_secrets(request: &Request, sink: &mut LogSink) -> Result<(), BuildFailure> {
    for (input, value) in &request.inputs {
        if let InputKind::Plain(_) = input.kind {
            continue;
        }
        let Some(value) = value else {
            return Err(BuildFailure::Setup(format!(
                "The secret bound to {} is unavailable",
                input.name
            )));
        };
        sink.mask(value);
        if let InputKind::DatabaseUrl {
            user,
            host,
            database,
            ..
        } = &input.kind
            && let Some(password) = url_password(value, user, host, database)
        {
            sink.mask(password);
        }
    }
    Ok(())
}

/// A line read from buildctl, `cut` when its end was dropped.
struct Line {
    text: String,
    cut: bool,
}

async fn execute(
    binary: &Path,
    arguments: Vec<OsString>,
    environment: Vec<(String, String)>,
    metadata: &Path,
    timeout: Duration,
    sink: &mut LogSink,
) -> Result<String, BuildFailure> {
    let deadline = Instant::now() + timeout;
    let mut child = Command::new(binary)
        .args(arguments)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own process group, so that a timeout stops every process of the
        // build; the guard below covers a cancelled build.
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| BuildFailure::Setup(format!("Failed to start buildctl: {error}")))?;
    let group = child.id();
    let mut guard = GroupGuard(group);
    let (sender, mut lines) = mpsc::channel(64);
    let readers: [JoinHandle<()>; 2] = [
        tokio::spawn(forward(child.stdout.take(), sender.clone())),
        tokio::spawn(forward(child.stderr.take(), sender)),
    ];
    let outcome = tokio::time::timeout_at(deadline, async {
        // Both pipes close when buildctl and its children have exited.
        while let Some(line) = lines.recv().await {
            let written = if line.cut {
                sink.write_cut_line(&line.text)
            } else {
                sink.write_line(&line.text)
            };
            written.map_err(|error| {
                BuildFailure::Setup(format!("Failed to write the build log: {error}"))
            })?;
        }
        child
            .wait()
            .await
            .map_err(|error| BuildFailure::Setup(format!("Failed to wait for buildctl: {error}")))
    })
    .await;
    let status = match outcome {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            stop(&mut child, &readers).await;
            guard.disarm();
            return Err(error);
        }
        Err(_) => {
            stop(&mut child, &readers).await;
            guard.disarm();
            return Err(BuildFailure::Timeout(timeout));
        }
    };
    if !status.success() {
        // buildctl is reaped, but a process it left in its group keeps the
        // group ID reserved: none of them may outlive a failed build.
        kill_group(group).await;
        guard.disarm();
        return Err(BuildFailure::Failed(failure_message(sink, status)));
    }
    // Both pipes closed and buildctl exited: the group is empty.
    guard.disarm();
    let metadata = tokio::fs::read(metadata).await.map_err(|error| {
        BuildFailure::Setup(format!("buildctl wrote no build metadata: {error}"))
    })?;
    digest(&metadata)
        .ok_or_else(|| BuildFailure::Setup("buildctl reported no valid image digest".to_owned()))
}

fn failure_message(sink: &LogSink, status: ExitStatus) -> String {
    let tail = sink.tail(ERROR_LINES);
    if tail.is_empty() {
        format!("buildctl failed with {status}")
    } else {
        tail
    }
}

/// Kills the process group of buildctl, then buildctl itself, and reaps it.
/// The group is killed before the reap, while its ID cannot be reused.
async fn stop(child: &mut Child, readers: &[JoinHandle<()>]) {
    kill_group(child.id()).await;
    let _ = child.start_kill();
    let _ = child.wait().await;
    for reader in readers {
        reader.abort();
    }
}

/// Sends SIGKILL to the process group `group` with the system `kill`, by
/// absolute path so that `PATH` does not matter.
async fn kill_group(group: Option<u32>) {
    let Some(group) = group else {
        return;
    };
    let Some(kill) = kill_binary() else {
        return;
    };
    let _ = Command::new(kill)
        .args(["-KILL", "--", &format!("-{group}")])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

fn kill_binary() -> Option<&'static Path> {
    KILL.iter().map(Path::new).find(|path| path.is_file())
}

/// Kills the process group of buildctl when the build future is dropped
/// before it finished, at shutdown or when its task is aborted: `kill_on_drop`
/// only reaches buildctl itself. Disarmed once the group is known to be gone.
struct GroupGuard(Option<u32>);

impl GroupGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        let (Some(group), Some(kill)) = (self.0.take(), kill_binary()) else {
            return;
        };
        // A drop cannot wait asynchronously; `kill` returns at once.
        let _ = std::process::Command::new(kill)
            .args(["-KILL", "--", &format!("-{group}")])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn digest(metadata: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(metadata).ok()?;
    let digest = value.get("containerimage.digest")?.as_str()?;
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then(|| digest.to_owned())
}

/// Sends the lines of `reader` to `sender`, keeping at most
/// [`MAX_READ_LINE`] bytes of each.
async fn forward(reader: Option<impl AsyncRead + Unpin>, sender: mpsc::Sender<Line>) {
    let Some(reader) = reader else {
        return;
    };
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut cut = false;
    while let Ok(available) = reader.fill_buf().await {
        if available.is_empty() {
            if !line.is_empty() || cut {
                let _ = sender.send(finish_line(&mut line, &mut cut)).await;
            }
            break;
        }
        let (chunk, consumed, complete) = match available.iter().position(|&byte| byte == b'\n') {
            Some(end) => (&available[..end], end + 1, true),
            None => (available, available.len(), false),
        };
        let room = MAX_READ_LINE - line.len();
        if chunk.len() > room {
            cut = true;
        }
        line.extend_from_slice(&chunk[..chunk.len().min(room)]);
        reader.consume(consumed);
        if complete && sender.send(finish_line(&mut line, &mut cut)).await.is_err() {
            break;
        }
    }
}

fn finish_line(line: &mut Vec<u8>, cut: &mut bool) -> Line {
    if line.last() == Some(&b'\r') && !*cut {
        line.pop();
    }
    let text = String::from_utf8_lossy(line).into_owned();
    line.clear();
    Line {
        text,
        cut: std::mem::take(cut),
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

    use uuid::Uuid;

    use super::*;
    use crate::{
        applications::{InputKind, secrets::BuildMode},
        network::address_for_slot,
    };

    const SECRET: &str = "s3cr3t-value";

    fn paths() -> ClientPaths {
        ClientPaths {
            ca: "/data/build/ca.pem".into(),
            cert: "/data/build/client.pem".into(),
            key: "/data/build/client.key".into(),
            docker_config: "/data/build/docker".into(),
        }
    }

    fn request(dockerfile: &str, inputs: Vec<(BuildInput, Option<String>)>) -> Request {
        Request {
            endpoint: Endpoint {
                address: address_for_slot(3),
                port: 1234,
                server_name: "buildkitd.k1ss.internal".into(),
            },
            context_dir: "/work/source".into(),
            context: ".".into(),
            dockerfile: dockerfile.into(),
            image: "10.77.0.1:5000/k1ss/app/web:0123456789abcdef".into(),
            inputs,
        }
    }

    /// The paths of `request` without touching the disk, for the argument tests.
    fn sources(request: &Request) -> Sources {
        Sources {
            context: request.context_dir.clone(),
            dockerfile: request.context_dir.join(&request.dockerfile),
        }
    }

    fn secret(name: &str, mode: BuildMode) -> (BuildInput, Option<String>) {
        (
            BuildInput {
                name: name.into(),
                kind: InputKind::Secret {
                    id: Uuid::new_v4(),
                    version: 1,
                    mode,
                },
            },
            Some(SECRET.into()),
        )
    }

    fn strings(arguments: &[OsString]) -> Vec<String> {
        arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    fn sink(directory: &Path) -> std::io::Result<LogSink> {
        LogSink::new(&directory.join("build.log"), Vec::new(), 1024 * 1024)
    }

    /// Whether the process whose ID is in `pid_file` exits within a second.
    async fn gone(pid_file: &Path) -> std::io::Result<bool> {
        let process = PathBuf::from(format!("/proc/{}", fs::read_to_string(pid_file)?.trim()));
        for _ in 0..50 {
            let alive =
                fs::read_to_string(process.join("stat")).is_ok_and(|stat| !stat.contains(") Z "));
            if !alive {
                return Ok(true);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(false)
    }

    fn fake_buildctl(directory: &Path, script: &str) -> std::io::Result<PathBuf> {
        let path = directory.join("buildctl");
        fs::write(&path, format!("#!/bin/sh\n{script}\n"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    #[test]
    fn command_connects_with_mutual_tls_and_pushes_the_image() {
        let request = request("Dockerfile", Vec::new());
        let (arguments, environment) = command(
            &request,
            &sources(&request),
            &paths(),
            Path::new("/data/build/metadata.json"),
        );
        assert_eq!(
            strings(&arguments),
            [
                "--addr",
                "tcp://10.77.0.3:1234",
                "--tlsservername",
                "buildkitd.k1ss.internal",
                "--tlscacert",
                "/data/build/ca.pem",
                "--tlscert",
                "/data/build/client.pem",
                "--tlskey",
                "/data/build/client.key",
                "build",
                "--frontend",
                "dockerfile.v0",
                "--local",
                "context=/work/source",
                "--local",
                "dockerfile=/work/source",
                "--opt",
                "filename=Dockerfile",
                "--progress",
                "plain",
                "--output",
                "type=image,name=10.77.0.1:5000/k1ss/app/web:0123456789abcdef,push=true",
                "--metadata-file",
                "/data/build/metadata.json",
            ]
        );
        assert_eq!(
            environment,
            [("DOCKER_CONFIG".to_owned(), "/data/build/docker".to_owned())]
        );
    }

    #[test]
    fn dockerfile_path_is_split_into_frontend_inputs() -> anyhow::Result<()> {
        let source = tempfile::tempdir()?;
        let root = source.path().canonicalize()?;
        fs::create_dir_all(root.join("apps/api"))?;
        fs::write(root.join("apps/api/Dockerfile.prod"), "FROM scratch\n")?;
        let mut request = request("apps/api/Dockerfile.prod", Vec::new());
        request.context = "apps".into();
        let sources = resolve_sources(&root, &request.context, &request.dockerfile)?;
        let (arguments, _) = command(
            &request,
            &sources,
            &paths(),
            Path::new("/tmp/metadata.json"),
        );
        let arguments = strings(&arguments);
        let root = root.display();
        assert!(arguments.contains(&format!("context={root}/apps")));
        assert!(arguments.contains(&format!("dockerfile={root}/apps/api")));
        assert!(arguments.contains(&"filename=Dockerfile.prod".to_owned()));
        Ok(())
    }

    #[test]
    fn dot_context_resolves_to_the_repository_root() -> anyhow::Result<()> {
        let source = tempfile::tempdir()?;
        let root = source.path().canonicalize()?;
        fs::write(root.join("Dockerfile"), "FROM scratch\n")?;
        let sources = resolve_sources(&root, ".", "Dockerfile")?;
        assert_eq!(sources.context, root);
        assert_eq!(sources.dockerfile, root.join("Dockerfile"));
        Ok(())
    }

    #[test]
    fn symlinked_context_outside_the_repository_is_rejected() -> anyhow::Result<()> {
        let outside = tempfile::tempdir()?;
        let source = tempfile::tempdir()?;
        fs::write(source.path().join("Dockerfile"), "FROM scratch\n")?;
        std::os::unix::fs::symlink(outside.path(), source.path().join("ctx"))?;
        let Err(BuildFailure::Setup(message)) = resolve_sources(source.path(), "ctx", "Dockerfile")
        else {
            panic!("an outside context must be rejected");
        };
        assert_eq!(
            message,
            "The build context ctx is not a directory inside the repository"
        );
        Ok(())
    }

    #[test]
    fn symlinked_dockerfile_outside_the_repository_is_rejected() -> anyhow::Result<()> {
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join("Dockerfile"), "FROM scratch\n")?;
        let source = tempfile::tempdir()?;
        fs::create_dir(source.path().join("docker"))?;
        std::os::unix::fs::symlink(outside.path(), source.path().join("docker/outside"))?;
        std::os::unix::fs::symlink(
            outside.path().join("Dockerfile"),
            source.path().join("docker/Dockerfile"),
        )?;
        for dockerfile in ["docker/Dockerfile", "docker/outside/Dockerfile"] {
            let Err(BuildFailure::Setup(message)) = resolve_sources(source.path(), ".", dockerfile)
            else {
                panic!("an outside Dockerfile must be rejected: {dockerfile}");
            };
            assert_eq!(
                message,
                format!("The Dockerfile {dockerfile} is not a file inside the repository")
            );
        }
        Ok(())
    }

    #[test]
    fn dockerfile_symlink_inside_the_repository_uses_the_target() -> anyhow::Result<()> {
        let source = tempfile::tempdir()?;
        let root = source.path().canonicalize()?;
        fs::create_dir(root.join("docker"))?;
        fs::write(root.join("docker/Dockerfile.prod"), "FROM scratch\n")?;
        std::os::unix::fs::symlink("docker/Dockerfile.prod", root.join("Dockerfile"))?;
        let sources = resolve_sources(&root, ".", "Dockerfile")?;
        assert_eq!(sources.dockerfile, root.join("docker/Dockerfile.prod"));
        let request = request("Dockerfile", Vec::new());
        let (arguments, _) = command(
            &request,
            &sources,
            &paths(),
            Path::new("/tmp/metadata.json"),
        );
        let arguments = strings(&arguments);
        assert!(arguments.contains(&format!("dockerfile={}/docker", root.display())));
        assert!(arguments.contains(&"filename=Dockerfile.prod".to_owned()));
        // A directory is not a Dockerfile, a missing context is not a context.
        assert!(resolve_sources(&root, ".", "docker").is_err());
        assert!(resolve_sources(&root, "missing", "Dockerfile").is_err());
        Ok(())
    }

    #[test]
    fn secret_values_never_appear_in_arguments() {
        let request = request("Dockerfile", vec![secret("NPM_TOKEN", BuildMode::Secret)]);
        let (arguments, environment) = command(
            &request,
            &sources(&request),
            &paths(),
            Path::new("/tmp/metadata.json"),
        );
        let arguments = strings(&arguments);
        assert!(arguments.iter().all(|argument| !argument.contains(SECRET)));
        let at = arguments
            .iter()
            .position(|argument| argument == "--secret")
            .expect("secret flag");
        assert_eq!(arguments[at + 1], "id=NPM_TOKEN,env=K1SS_BUILD_SECRET_0");
        assert!(environment.contains(&("K1SS_BUILD_SECRET_0".to_owned(), SECRET.to_owned())));
    }

    #[test]
    fn argument_mode_passes_the_secret_as_build_arg() {
        let request = request("Dockerfile", vec![secret("API_KEY", BuildMode::Argument)]);
        let (arguments, environment) = command(
            &request,
            &sources(&request),
            &paths(),
            Path::new("/tmp/metadata.json"),
        );
        let arguments = strings(&arguments);
        assert!(arguments.contains(&format!("build-arg:API_KEY={SECRET}")));
        assert!(!arguments.contains(&"--secret".to_owned()));
        assert_eq!(environment.len(), 1);
    }

    #[test]
    fn plain_build_variable_becomes_build_arg() {
        let plain = BuildInput {
            name: "GREETING".into(),
            kind: InputKind::Plain("hello, world".into()),
        };
        let request = request("Dockerfile", vec![(plain, None)]);
        let (arguments, _) = command(
            &request,
            &sources(&request),
            &paths(),
            Path::new("/tmp/metadata.json"),
        );
        let arguments = strings(&arguments);
        let at = arguments
            .iter()
            .position(|argument| argument == "build-arg:GREETING=hello, world")
            .expect("build arg");
        assert_eq!(arguments[at - 1], "--opt");
    }

    #[tokio::test]
    async fn run_kills_the_build_at_the_timeout() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let child_pid = directory.path().join("child.pid");
        let binary = fake_buildctl(
            directory.path(),
            &format!(
                "echo started >&2\nsleep 30 &\necho $! > {}\nwait",
                child_pid.display()
            ),
        )?;
        let mut sink = sink(directory.path())?;
        let started = Instant::now();
        let outcome = execute(
            &binary,
            Vec::new(),
            Vec::new(),
            &directory.path().join("metadata.json"),
            Duration::from_secs(1),
            &mut sink,
        )
        .await;
        assert!(
            matches!(outcome, Err(BuildFailure::Timeout(_))),
            "{outcome:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            outcome.expect_err("timeout").to_string(),
            "The build did not finish within 1 second"
        );
        assert_eq!(sink.tail(1), "started");
        // The child of buildctl is gone too: it held the log pipes open.
        assert!(
            gone(&child_pid).await?,
            "the process group survived the timeout"
        );
        Ok(())
    }

    #[tokio::test]
    async fn dropping_the_build_kills_its_process_group() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let child_pid = directory.path().join("child.pid");
        let binary = fake_buildctl(
            directory.path(),
            &format!(
                "sleep 30 >/dev/null 2>&1 &\necho $! > {}\nwait",
                child_pid.display()
            ),
        )?;
        let metadata = directory.path().join("metadata.json");
        let mut sink = sink(directory.path())?;
        let build = tokio::spawn(async move {
            execute(
                &binary,
                Vec::new(),
                Vec::new(),
                &metadata,
                Duration::from_secs(60),
                &mut sink,
            )
            .await
        });
        for _ in 0..100 {
            if fs::read_to_string(&child_pid).is_ok_and(|pid| !pid.trim().is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        build.abort();
        assert!(build.await.is_err_and(|error| error.is_cancelled()));
        assert!(
            gone(&child_pid).await?,
            "a process of the cancelled build survived"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_reads_the_digest_and_masks_the_output() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let digest = format!("sha256:{}", "ab".repeat(32));
        let metadata = directory.path().join("metadata.json");
        let binary = fake_buildctl(
            directory.path(),
            &format!(
                "echo \"stdout $K1SS_BUILD_SECRET_0\"\necho \"#5 $K1SS_BUILD_SECRET_0\" >&2\n\
                 test -z \"$HOME\" || exit 3\n\
                 printf '{{\"containerimage.digest\": \"{digest}\"}}' > \"$2\""
            ),
        )?;
        let mut sink = sink(directory.path())?;
        sink.mask(SECRET);
        let outcome = execute(
            &binary,
            vec!["--metadata-file".into(), metadata.clone().into()],
            vec![("K1SS_BUILD_SECRET_0".into(), SECRET.into())],
            &metadata,
            Duration::from_secs(10),
            &mut sink,
        )
        .await?;
        assert_eq!(outcome, digest);
        sink.finish()?;
        let log = fs::read_to_string(directory.path().join("build.log"))?;
        assert!(!log.contains(SECRET), "{log}");
        assert!(log.contains("#5 ****"));
        assert!(log.contains("stdout ****"));
        Ok(())
    }

    #[tokio::test]
    async fn a_database_url_is_a_buildkit_secret_masked_with_its_password() -> anyhow::Result<()> {
        const PASSWORD: &str = "Vaulnaire2026password";
        let url = format!("postgresql://vaulnaire:{PASSWORD}@endpoint-0123:5432/vaulnaire");
        let input = BuildInput {
            name: "DATABASE_URL".into(),
            kind: InputKind::DatabaseUrl {
                id: Uuid::new_v4(),
                version: 1,
                user: "vaulnaire".into(),
                host: "endpoint-0123".into(),
                database: "vaulnaire".into(),
            },
        };
        let request = request("Dockerfile", vec![(input, Some(url.clone()))]);
        let (arguments, environment) = command(
            &request,
            &sources(&request),
            &paths(),
            Path::new("/tmp/metadata.json"),
        );
        let arguments = strings(&arguments);
        assert!(
            arguments
                .iter()
                .all(|argument| !argument.contains(PASSWORD))
        );
        assert!(arguments.contains(&"id=DATABASE_URL,env=K1SS_BUILD_SECRET_0".to_owned()));
        assert!(
            !arguments
                .iter()
                .any(|argument| argument.starts_with("build-arg:"))
        );
        assert!(environment.contains(&("K1SS_BUILD_SECRET_0".to_owned(), url.clone())));

        let directory = tempfile::tempdir()?;
        let digest = format!("sha256:{}", "cd".repeat(32));
        let metadata = directory.path().join("metadata.json");
        let binary = fake_buildctl(
            directory.path(),
            &format!(
                "echo \"url $K1SS_BUILD_SECRET_0\"\necho \"password {PASSWORD}\" >&2\n\
                 printf '{{\"containerimage.digest\": \"{digest}\"}}' > \"$2\""
            ),
        )?;
        let mut sink = sink(directory.path())?;
        mask_secrets(&request, &mut sink)?;
        let outcome = execute(
            &binary,
            vec!["--metadata-file".into(), metadata.clone().into()],
            vec![("K1SS_BUILD_SECRET_0".into(), url)],
            &metadata,
            Duration::from_secs(10),
            &mut sink,
        )
        .await?;
        assert_eq!(outcome, digest);
        sink.finish()?;
        let log = fs::read_to_string(directory.path().join("build.log"))?;
        assert!(!log.contains(PASSWORD), "{log}");
        assert!(log.contains("url ****"), "{log}");
        assert!(log.contains("password ****"), "{log}");
        Ok(())
    }

    #[tokio::test]
    async fn failed_build_reports_the_masked_tail() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let child_pid = directory.path().join("child.pid");
        let binary = fake_buildctl(
            directory.path(),
            &format!(
                "sleep 30 >/dev/null 2>&1 &\necho $! > {}\n\
                 echo \"error: bad token {SECRET}\" >&2\nexit 1",
                child_pid.display()
            ),
        )?;
        let mut sink = sink(directory.path())?;
        sink.mask(SECRET);
        let outcome = execute(
            &binary,
            Vec::new(),
            Vec::new(),
            &directory.path().join("metadata.json"),
            Duration::from_secs(10),
            &mut sink,
        )
        .await;
        let Err(BuildFailure::Failed(message)) = outcome else {
            panic!("expected a failure, got {outcome:?}");
        };
        assert_eq!(message, "error: bad token ****");
        assert!(
            gone(&child_pid).await?,
            "a process of the failed build survived"
        );
        Ok(())
    }

    #[tokio::test]
    async fn missing_secret_value_fails_before_buildctl_starts() {
        let mut input = secret("NPM_TOKEN", BuildMode::Secret);
        input.1 = None;
        let directory = tempfile::tempdir().expect("directory");
        let mut sink = sink(directory.path()).expect("sink");
        let outcome = run(
            &request("Dockerfile", vec![input]),
            &Limits {
                timeout: Duration::from_secs(1),
            },
            &mut sink,
        )
        .await;
        let Err(BuildFailure::Setup(message)) = outcome else {
            panic!("expected a setup failure, got {outcome:?}");
        };
        assert_eq!(message, "The secret bound to NPM_TOKEN is unavailable");
    }
}
