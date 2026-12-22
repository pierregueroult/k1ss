//! Rootless BuildKit in each cluster.
//!
//! The controller reconciles the builder at every poll of a cluster's server
//! Agent (`clusters::transport::serve`) with [`plan`]: it chooses a node,
//! renders the manifests and compares their hash with the
//! `k1ss.dev/builder-hash` annotation the Agent read on the live Deployment.
//! The job carries the manifests only when the hashes differ, and the Agent
//! applies them with kubectl in [`reconcile`]. The outcome is kept in
//! [`Builders`]: the cluster view reads it without waiting, and
//! [`Builders::ensure`] waits on it before a build.
//!
//! The Deployment follows the BuildKit v0.35.2 rootless example:
//! <https://github.com/moby/buildkit/blob/v0.35.2/examples/kubernetes/deployment+service.rootless.yaml>
//! and <https://github.com/moby/buildkit/blob/v0.35.2/docs/rootless.md>.

use std::{
    collections::HashMap,
    fs::{self, DirBuilder},
    io::Write,
    net::Ipv4Addr,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::{sync::Notify, time::Instant};
use uuid::Uuid;

use super::{
    pki::{self, Authority, Credentials, Issued, San},
    registry_service::{self, write_if_changed},
};
use crate::{
    clusters::kubernetes::{self, Snapshot},
    network::{CONTROLLER_ADDRESS, address_for_slot},
};

pub(crate) const IMAGE: &str = "docker.io/moby/buildkit:v0.35.2-rootless@sha256:0d706fe3ed5604c894881c3c2b15a15f786f90520c3e40d3954b93c03db52585";
pub(crate) const HASH_ANNOTATION: &str = "k1ss.dev/builder-hash";
/// The name in the buildkitd certificate, passed to `buildctl --tlsservername`.
pub(crate) const SERVER_NAME: &str = "buildkitd.k1ss.internal";
pub(crate) const PORT: u16 = 1234;
const CLIENT_NAME: &str = "k1ss-controller";
const NAMESPACE: &str = "k1ss-system";
const NAME: &str = "buildkitd";
// A certificate closer than this to its expiry is replaced.
const RENEW_BEFORE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
// The server Agent polls every 5 s: an older status means it stopped reporting.
const STALE: Duration = Duration::from_secs(30);
// Consecutive trusted observations (5 s apart, so about a minute) that must
// find the builder node unusable before the builder leaves it. Shorter than a
// minute, a K3s or Agent restart or a network blip would kill a running build
// and its cache; much longer, builds keep waiting on a dead node. Operator
// actions (reserve, cordon, revoke) go through the same delay, so that a build
// in flight is not killed midway; the node stops receiving new builds at once
// because the phase turns `pending`.
const STRIKES: u32 = 12;
// The shortest delay before the same manifests are sent again.
const APPLY_RETRY: Duration = Duration::from_secs(60);
// Covers the first image pull on a slow link.
const READY_TIMEOUT: Duration = Duration::from_secs(5 * 60);

// Serializes certificate renewals so that a key and its certificate always
// come from the same issuance.
static ISSUING: Mutex<()> = Mutex::new(());

/// A cluster member as the builder placement sees it.
#[derive(Clone)]
pub(crate) struct NodeView {
    pub(crate) address: Ipv4Addr,
    /// The Kubernetes node name, matched by the `kubernetes.io/hostname` label.
    /// Empty when the inventory does not list the node.
    pub(crate) name: String,
    pub(crate) installed: bool,
    pub(crate) ready: bool,
    pub(crate) revoked: bool,
    /// Carries the `k1ss.dev/reserved` taint.
    pub(crate) reserved: bool,
    pub(crate) cordoned: bool,
    /// A server dedicated to the control plane, tainted against workloads.
    pub(crate) dedicated: bool,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "builds connect with the client certificate")
)]
pub(crate) struct ClientPaths {
    pub(crate) ca: PathBuf,
    pub(crate) cert: PathBuf,
    pub(crate) key: PathBuf,
    /// The `DOCKER_CONFIG` directory holding the push credentials.
    pub(crate) docker_config: PathBuf,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "builds wait for the builder endpoint")
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub(crate) address: Ipv4Addr,
    pub(crate) port: u16,
    /// The name buildctl expects in the buildkitd certificate.
    pub(crate) server_name: String,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "builds wait for the builder endpoint")
)]
#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum BuilderError {
    #[error("No worker node can run the builder")]
    NoWorker,
    #[error("The cluster does not report its builder")]
    Unreachable,
    #[error("The builder did not become ready in time")]
    NotReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Phase {
    Ready,
    Pending,
    NoWorker,
}

/// The builder as the cluster view shows it.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct View {
    pub(crate) phase: Phase,
    pub(crate) node: Option<String>,
}

impl View {
    pub(crate) fn pending() -> Self {
        Self {
            phase: Phase::Pending,
            node: None,
        }
    }
}

/// What the controller asks the server Agent to change.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "action")]
pub(crate) enum Job {
    Apply { hash: String, manifests: Vec<Value> },
    Remove,
}

/// The live Deployment as the server Agent read it. `hash` is `None` when
/// there is no Deployment.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observed {
    hash: Option<String>,
    ready: bool,
    /// The node the live Deployment is pinned to, read from its `hostIP`.
    #[serde(default)]
    node: Option<Ipv4Addr>,
}

#[derive(Clone)]
struct Status {
    phase: Phase,
    node: Option<(Ipv4Addr, String)>,
    at: Instant,
}

/// The last reconciliation outcome of every cluster, kept in memory: after a
/// restart the first poll of each server Agent fills it again.
#[derive(Clone, Default)]
pub(crate) struct Builders(Arc<Shared>);

#[derive(Default)]
struct Shared {
    statuses: Mutex<HashMap<Uuid, Status>>,
    tracks: Mutex<HashMap<Uuid, Track>>,
    changed: Notify,
}

/// Placement memory of one cluster across polls.
#[derive(Default)]
struct Track {
    strikes: u32,
    applied: Option<(String, Instant)>,
}

impl Builders {
    fn record(&self, cluster: Uuid, phase: Phase, node: Option<(Ipv4Addr, String)>) {
        self.0
            .statuses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                cluster,
                Status {
                    phase,
                    node,
                    at: Instant::now(),
                },
            );
        self.0.changed.notify_waiters();
    }

    /// Records `pending` and keeps the node already shown.
    fn keep_pending(&self, cluster: Uuid) {
        let node = self
            .0
            .statuses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&cluster)
            .and_then(|status| status.node.clone());
        self.record(cluster, Phase::Pending, node);
    }

    fn with_track<T>(&self, cluster: Uuid, work: impl FnOnce(&mut Track) -> T) -> T {
        work(
            self.0
                .tracks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(cluster)
                .or_default(),
        )
    }

    fn fresh(&self, cluster: Uuid) -> Option<Status> {
        self.0
            .statuses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&cluster)
            .filter(|status| status.at.elapsed() < STALE)
            .cloned()
    }

    /// Never waits: a cluster that has not reported lately shows `pending`.
    pub(crate) fn view(&self, cluster: Uuid) -> View {
        self.fresh(cluster)
            .map_or_else(View::pending, |status| View {
                phase: status.phase,
                node: status.node.map(|(_, name)| name),
            })
    }

    /// Waits until the builder of `cluster` is ready. Fails at once when no
    /// node can run it, and after 30 s when the cluster does not report.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "builds wait for the builder endpoint")
    )]
    pub(crate) async fn ensure(&self, cluster: Uuid) -> Result<Endpoint, BuilderError> {
        self.ensure_within(cluster, STALE, READY_TIMEOUT).await
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "builds wait for the builder endpoint")
    )]
    async fn ensure_within(
        &self,
        cluster: Uuid,
        report_within: Duration,
        ready_within: Duration,
    ) -> Result<Endpoint, BuilderError> {
        let start = Instant::now();
        loop {
            let notified = self.0.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let deadline = match self.fresh(cluster) {
                Some(Status {
                    phase: Phase::Ready,
                    node: Some((address, _)),
                    ..
                }) => {
                    return Ok(Endpoint {
                        address,
                        port: PORT,
                        server_name: SERVER_NAME.to_owned(),
                    });
                }
                Some(Status {
                    phase: Phase::NoWorker,
                    ..
                }) => return Err(BuilderError::NoWorker),
                Some(_) => start + ready_within,
                None => start + report_within,
            };
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Err(if self.fresh(cluster).is_some() {
                    BuilderError::NotReady
                } else {
                    BuilderError::Unreachable
                });
            }
        }
    }
}

/// The first usable node by address: installed, ready, not revoked, neither
/// reserved, cordoned nor dedicated to the control plane, and not the
/// controller host, which never gets the user namespace sysctl.
pub(crate) fn choose_node(nodes: &[NodeView]) -> Option<Ipv4Addr> {
    nodes
        .iter()
        .filter(|node| eligible(node))
        .map(|node| node.address)
        .min()
}

fn eligible(node: &NodeView) -> bool {
    node.installed
        && node.ready
        && !node.revoked
        && !node.reserved
        && !node.cordoned
        && !node.dedicated
        && node.address != CONTROLLER_ADDRESS
        && !node.name.is_empty()
}

/// Renders the builder objects. The Deployment and its pod template carry the
/// SHA-256 of everything else, so that any change, a renewed certificate
/// included, replaces the pod.
pub(crate) fn manifests(
    node: Ipv4Addr,
    hostname: &str,
    ca_pem: &str,
    server: &Issued,
) -> Vec<Value> {
    let mut items = vec![
        json!({
            "apiVersion": "v1", "kind": "Namespace",
            "metadata": {"name": NAMESPACE, "labels": {"pod-security.kubernetes.io/enforce": "privileged"}}
        }),
        json!({
            "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
            "metadata": {"name": "buildkitd-tls", "namespace": NAMESPACE},
            "data": {
                "ca.pem": STANDARD.encode(ca_pem),
                "cert.pem": STANDARD.encode(&server.cert_pem),
                "key.pem": STANDARD.encode(&server.key_pem),
            }
        }),
        json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": "buildkitd-config", "namespace": NAMESPACE},
            "data": {"buildkitd.toml": config(), "registry-ca.pem": ca_pem}
        }),
        deployment(node, hostname),
    ];
    let hash = digest(&items);
    let annotations = json!({ HASH_ANNOTATION: hash });
    let deployment = &mut items[3];
    deployment["metadata"]["annotations"] = annotations.clone();
    deployment["spec"]["template"]["metadata"]["annotations"] = annotations;
    items
}

fn config() -> String {
    format!(
        "[registry.\"{}\"]\n  ca = [\"/etc/buildkit/registry-ca.pem\"]\n",
        registry_service::ADDRESS
    )
}

fn deployment(node: Ipv4Addr, hostname: &str) -> Value {
    let labels = json!({"app.kubernetes.io/name": NAME, "app.kubernetes.io/managed-by": "k1ss"});
    let probe = json!({
        "exec": {"command": ["buildctl", "debug", "workers"]},
        "initialDelaySeconds": 5, "periodSeconds": 30
    });
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": NAME, "namespace": NAMESPACE, "labels": labels},
        "spec": {
            "replicas": 1,
            "strategy": {"type": "Recreate"},
            "selector": {"matchLabels": {"app.kubernetes.io/name": NAME}},
            "template": {
                "metadata": {"labels": labels},
                "spec": {
                    "nodeSelector": {"kubernetes.io/hostname": hostname},
                    "automountServiceAccountToken": false,
                    "enableServiceLinks": false,
                    "containers": [{
                        "name": NAME,
                        "image": IMAGE,
                        "imagePullPolicy": "IfNotPresent",
                        "args": [
                            "--addr", "unix:///run/user/1000/buildkit/buildkitd.sock",
                            "--addr", format!("tcp://0.0.0.0:{PORT}"),
                            "--tlscacert", "/certs/ca.pem",
                            "--tlscert", "/certs/cert.pem",
                            "--tlskey", "/certs/key.pem",
                            "--oci-worker-no-process-sandbox",
                            "--config", "/etc/buildkit/buildkitd.toml"
                        ],
                        "readinessProbe": probe,
                        "livenessProbe": probe,
                        "securityContext": {
                            "seccompProfile": {"type": "Unconfined"},
                            "appArmorProfile": {"type": "Unconfined"},
                            "runAsUser": 1000,
                            "runAsGroup": 1000
                        },
                        "ports": [{
                            "name": NAME, "protocol": "TCP",
                            "containerPort": PORT, "hostPort": PORT, "hostIP": node.to_string()
                        }],
                        "volumeMounts": [
                            {"name": "certs", "mountPath": "/certs", "readOnly": true},
                            {"name": "config", "mountPath": "/etc/buildkit", "readOnly": true},
                            {"name": "state", "mountPath": "/home/user/.local/share/buildkit"}
                        ]
                    }],
                    "volumes": [
                        {"name": "certs", "secret": {"secretName": "buildkitd-tls"}},
                        {"name": "config", "configMap": {"name": "buildkitd-config"}},
                        {"name": "state", "emptyDir": {}}
                    ]
                }
            }
        }
    })
}

fn digest(items: &[Value]) -> String {
    // serde_json maps are ordered by key, so equal objects hash equally.
    let bytes = serde_json::to_vec(items).expect("serializing JSON values is infallible");
    Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Renders the manifests with the persisted buildkitd certificate and returns
/// them with their hash.
fn render(data: &Path, node: Ipv4Addr, hostname: &str) -> Result<(String, Vec<Value>)> {
    let build = registry_service::build_dir(data);
    let ca_pem = pki::read_ca_pem(&build)?;
    let server = leaf(&build, "buildkitd", SERVER_NAME, false, &ca_pem)?;
    let items = manifests(node, hostname, &ca_pem, &server);
    let hash = items[3]["metadata"]["annotations"][HASH_ANNOTATION]
        .as_str()
        .context("The builder manifests have no hash")?
        .to_owned();
    Ok((hash, items))
}

/// Issues the controller client certificate for buildctl once, into
/// `DATA_DIR/build/client.{pem,key}`, writes the push credentials into
/// `DATA_DIR/build/docker/config.json` and returns the paths to pass to buildctl.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "builds connect with the client certificate")
)]
pub(crate) fn client_paths(data: &Path) -> Result<ClientPaths> {
    let build = registry_service::build_dir(data);
    let ca_pem = pki::read_ca_pem(&build)?;
    leaf(&build, "client", CLIENT_NAME, true, &ca_pem)?;
    Ok(ClientPaths {
        ca: build.join("ca.pem"),
        cert: build.join("client.pem"),
        key: build.join("client.key"),
        docker_config: write_docker_config(&build)?,
    })
}

/// Writes the Docker configuration buildctl reads from `$DOCKER_CONFIG` to
/// authenticate the push, and returns its directory. BuildKit asks the client
/// for credentials through the session, so they never reach the builder node:
/// <https://github.com/moby/buildkit/blob/v0.35.2/README.md#imageregistry>.
fn write_docker_config(build: &Path) -> Result<PathBuf> {
    let credentials = Credentials::load(build)?;
    let directory = build.join("docker");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    let auth = STANDARD.encode(format!(
        "{}:{}",
        credentials.push_user, credentials.push_password
    ));
    let config = json!({"auths": {registry_service::ADDRESS: {"auth": auth}}});
    write_if_changed(
        &directory.join("config.json"),
        &serde_json::to_vec(&config)?,
        0o600,
    )?;
    Ok(directory)
}

/// Returns the persisted `<stem>.{pem,key}` pair, issuing a new one when it is
/// missing, unreadable, signed by another CA, for another name or expiring
/// within 30 days.
fn leaf(build: &Path, stem: &str, name: &str, client: bool, ca_pem: &str) -> Result<Issued> {
    let _issuing = ISSUING.lock().unwrap_or_else(PoisonError::into_inner);
    let cert_path = build.join(format!("{stem}.pem"));
    let key_path = build.join(format!("{stem}.key"));
    if let (Ok(cert_pem), Ok(key_pem)) = (
        fs::read_to_string(&cert_path),
        fs::read_to_string(&key_path),
    ) && pki::dns_leaf_is_current(&cert_pem, &key_pem, ca_pem, name, RENEW_BEFORE)
    {
        return Ok(Issued { cert_pem, key_pem });
    }
    let authority = Authority::load_or_create(build)?;
    ensure!(
        authority.ca_pem() == ca_pem,
        "The build CA changed while issuing a certificate"
    );
    let issued = authority.issue(name, &[San::Dns(name.to_owned())], client)?;
    write_if_changed(&key_path, issued.key_pem.as_bytes(), 0o600)?;
    write_if_changed(&cert_path, issued.cert_pem.as_bytes(), 0o600)?;
    Ok(issued)
}

/// Reads the members of `cluster` with what its last inventory says about
/// them. Returns `None` when that inventory cannot be trusted: missing, older
/// than 30 s, taken while the API was not ready, or without any node (the node
/// request failed). Only a trusted inventory may move or remove the builder.
async fn load_nodes(database: &DatabaseConnection, cluster: Uuid) -> Result<Option<Vec<NodeView>>> {
    let inventory = database
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT inventory, COALESCE(observed_at >= unixepoch() - 30, 0) FROM clusters WHERE id = ?",
            [cluster.into()],
        ))
        .await?
        .context("The cluster no longer exists")?;
    let fresh: bool = inventory.try_get_by_index(1)?;
    let Some(snapshot) = inventory
        .try_get_by_index::<Option<String>>(0)?
        .filter(|_| fresh)
        .map(|json| serde_json::from_str::<Snapshot>(&json))
        .transpose()?
        .filter(|snapshot| snapshot.api_ready && !snapshot.nodes.is_empty())
    else {
        return Ok(None);
    };
    let rows = database
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT node_network.address_slot, cluster_nodes.phase = 'installed',
                    nodes.revoked_at IS NOT NULL, cluster_nodes.dedicated
             FROM cluster_nodes
             JOIN nodes ON nodes.id = cluster_nodes.node_id
             JOIN node_network ON node_network.node_id = cluster_nodes.node_id
             WHERE cluster_nodes.cluster_id = ?",
            [cluster.into()],
        ))
        .await?;
    rows.into_iter()
        .map(|row| {
            let address = address_for_slot(row.try_get_by_index(0)?);
            let observed = snapshot
                .nodes
                .iter()
                .find(|node| node.address == Some(address));
            Ok(NodeView {
                address,
                name: observed.map(|node| node.name.clone()).unwrap_or_default(),
                installed: row.try_get_by_index(1)?,
                ready: observed.is_some_and(|node| node.ready),
                revoked: row.try_get_by_index(2)?,
                reserved: observed.is_some_and(|node| node.reserved),
                cordoned: observed.is_some_and(|node| node.unschedulable),
                dedicated: row.try_get_by_index(3)?,
            })
        })
        .collect::<Result<_>>()
        .map(Some)
}

/// Where the builder should run, decided by [`place`].
#[derive(Debug, PartialEq, Eq)]
enum Placement {
    /// Nothing can be concluded from this observation: change nothing.
    Unknown,
    /// The live builder node is unusable but still within its grace period:
    /// leave it alone so that a running build can finish.
    Hold,
    /// Run, or keep running, the builder on this node.
    Run(Ipv4Addr),
    /// No node can run the builder.
    NoWorker,
}

/// Decides the placement from a trusted inventory (`None` otherwise) and the
/// node of the live Deployment. The builder stays where it runs while that node
/// is usable, even if a lower address appears. It leaves only after `STRIKES`
/// consecutive trusted observations found its node unusable; `strikes` counts
/// them and resets when the node is usable again or the builder moves. Only an
/// untrusted inventory is inconclusive: a trusted one that does not list the
/// node counts against it, otherwise a vanished node would hold the builder
/// forever.
fn place(nodes: Option<&[NodeView]>, current: Option<Ipv4Addr>, strikes: &mut u32) -> Placement {
    let Some(nodes) = nodes else {
        return Placement::Unknown;
    };
    let Some(current) = current else {
        *strikes = 0;
        return choose_node(nodes).map_or(Placement::NoWorker, Placement::Run);
    };
    match nodes.iter().find(|node| node.address == current) {
        Some(node) if eligible(node) => {
            *strikes = 0;
            return Placement::Run(current);
        }
        // Unusable, missing from a trusted inventory (Kubernetes node deleted,
        // no InternalIP, retired or revoked machine), or no longer a member.
        _ => *strikes += 1,
    }
    if *strikes < STRIKES {
        return Placement::Hold;
    }
    match choose_node(nodes) {
        Some(address) => {
            *strikes = 0;
            Placement::Run(address)
        }
        // Stays at the limit, so that a failed removal is retried.
        None => Placement::NoWorker,
    }
}

/// Decides, at a poll of the server Agent of `cluster`, what the builder needs,
/// records the outcome and returns the job for the Agent, if any.
pub(crate) async fn plan(
    database: &DatabaseConnection,
    builders: &Builders,
    cluster: Uuid,
    observed: Option<Observed>,
) -> Option<Job> {
    let data = Path::new(crate::path::DATA_DIR).to_owned();
    plan_in(data, database, builders, cluster, observed).await
}

async fn plan_in(
    data: PathBuf,
    database: &DatabaseConnection,
    builders: &Builders,
    cluster: Uuid,
    observed: Option<Observed>,
) -> Option<Job> {
    // The Agent could not read the Deployment: nothing is known to change.
    let Some(observed) = observed else {
        builders.keep_pending(cluster);
        return None;
    };
    let nodes = match load_nodes(database, cluster).await {
        Ok(nodes) => nodes,
        Err(error) => {
            eprintln!("Could not read the builder nodes: {error:#}");
            builders.keep_pending(cluster);
            return None;
        }
    };
    let live = observed.hash.is_some();
    let current = observed.node.filter(|_| live);
    let placement = builders.with_track(cluster, |track| {
        place(nodes.as_deref(), current, &mut track.strikes)
    });
    let address = match placement {
        Placement::Unknown | Placement::Hold => {
            builders.keep_pending(cluster);
            return None;
        }
        Placement::NoWorker => {
            builders.record(cluster, Phase::NoWorker, None);
            if !live {
                return None;
            }
            // A later install of the same manifests must not wait for the
            // apply backoff.
            builders.with_track(cluster, |track| track.applied = None);
            return Some(Job::Remove);
        }
        Placement::Run(address) => address,
    };
    let name = nodes
        .into_iter()
        .flatten()
        .find(|node| node.address == address)
        .map(|node| node.name)
        .unwrap_or_default();
    let target = Some((address, name.clone()));
    let rendered = tokio::task::spawn_blocking(move || render(&data, address, &name))
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result);
    let (hash, manifests) = match rendered {
        Ok(rendered) => rendered,
        Err(error) => {
            eprintln!("Could not render the builder: {error:#}");
            builders.record(cluster, Phase::Pending, target);
            return None;
        }
    };
    if observed.hash.as_deref() == Some(hash.as_str()) {
        let phase = if observed.ready {
            Phase::Ready
        } else {
            Phase::Pending
        };
        builders.record(cluster, phase, target);
        return None;
    }
    builders.record(cluster, Phase::Pending, target);
    // The manifests hold the buildkitd key: an apply that did not take is
    // resent at most once a minute.
    let send = builders.with_track(cluster, |track| match &track.applied {
        Some((sent, at)) if *sent == hash && at.elapsed() < APPLY_RETRY => false,
        _ => {
            track.applied = Some((hash.clone(), Instant::now()));
            true
        }
    });
    send.then_some(Job::Apply { hash, manifests })
}

/// Runs on the server Agent: applies or removes the builder when the live
/// Deployment differs from the job, then reports what is live.
pub(crate) fn reconcile(address: Ipv4Addr, job: Option<Job>) -> Option<Observed> {
    let observed = observe(address);
    let changed = match (&observed, job) {
        (Ok(current), Some(Job::Apply { hash, manifests }))
            if current.hash.as_deref() != Some(hash.as_str()) =>
        {
            if let Err(error) = apply(address, &manifests) {
                eprintln!("K3s Agent could not install the builder: {error:#}");
            }
            true
        }
        (Ok(current), Some(Job::Remove)) if current.hash.is_some() => {
            if let Err(error) = remove(address) {
                eprintln!("K3s Agent could not remove the builder: {error:#}");
            }
            true
        }
        _ => false,
    };
    if changed { observe(address) } else { observed }.ok()
}

fn observe(address: Ipv4Addr) -> Result<Observed> {
    let output = kubernetes::kubectl(
        address,
        &[
            "-n",
            NAMESPACE,
            "get",
            "deployment",
            NAME,
            "--ignore-not-found",
            "-o",
            "json",
        ],
    )
    .output()?;
    ensure!(output.status.success(), "Kubernetes API request failed");
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Observed {
            hash: None,
            ready: false,
            node: None,
        });
    }
    Ok(deployment_status(&serde_json::from_slice(&output.stdout)?))
}

fn deployment_status(deployment: &Value) -> Observed {
    let status = &deployment["status"];
    let current = deployment["metadata"]["generation"]
        .as_i64()
        .is_some_and(|generation| {
            status["observedGeneration"]
                .as_i64()
                .is_some_and(|observed| observed >= generation)
        });
    let one = |field: &str| status[field].as_i64() == Some(1);
    Observed {
        hash: deployment["metadata"]["annotations"][HASH_ANNOTATION]
            .as_str()
            .map(str::to_owned),
        ready: current && one("replicas") && one("updatedReplicas") && one("readyReplicas"),
        node: deployment["spec"]["template"]["spec"]["containers"][0]["ports"][0]["hostIP"]
            .as_str()
            .and_then(|address| address.parse().ok()),
    }
}

fn apply(address: Ipv4Addr, manifests: &[Value]) -> Result<()> {
    let list = json!({"apiVersion": "v1", "kind": "List", "items": manifests});
    let mut child = kubernetes::kubectl(
        address,
        &[
            "apply",
            "--server-side",
            "--field-manager=k1ss",
            "--force-conflicts",
            "-f",
            "-",
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .context("Missing Kubernetes request stdin")?;
    stdin.write_all(&serde_json::to_vec(&list)?)?;
    drop(stdin);
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "kubectl apply failed: {}",
        String::from_utf8_lossy(&output.stderr)
            .trim()
            .chars()
            .take(512)
            .collect::<String>()
    );
    Ok(())
}

fn remove(address: Ipv4Addr) -> Result<()> {
    let output = kubernetes::kubectl(
        address,
        &[
            "-n",
            NAMESPACE,
            "delete",
            "deployment",
            NAME,
            "--ignore-not-found",
            "--wait=false",
        ],
    )
    .output()?;
    ensure!(output.status.success(), "kubectl delete failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::MetadataExt};

    use super::*;
    use crate::{
        builds::{pki::Authority, registry_service},
        network::address_for_slot,
    };

    fn view(slot: u16, name: &str, reserved: bool) -> NodeView {
        NodeView {
            address: address_for_slot(slot),
            name: name.to_owned(),
            installed: true,
            ready: true,
            revoked: false,
            reserved,
            cordoned: false,
            dedicated: false,
        }
    }

    fn deployment(manifests: &[Value]) -> &Value {
        manifests
            .iter()
            .find(|item| item["kind"] == "Deployment")
            .expect("deployment")
    }

    #[test]
    fn builder_avoids_reserved_nodes() {
        let nodes = [
            view(1, "controller", true),
            view(2, "gateway", true),
            view(3, "worker", false),
        ];
        assert_eq!(choose_node(&nodes), Some(address_for_slot(3)));
        assert_eq!(choose_node(&nodes[..2]), None);
        assert_eq!(
            choose_node(&[view(5, "late", false), view(4, "early", false)]),
            Some(address_for_slot(4))
        );
        // The controller host never gets the user namespace sysctl.
        assert_eq!(choose_node(&[view(1, "controller", false)]), None);
        let unusable: [fn(&mut NodeView); 5] = [
            |node| node.installed = false,
            |node| node.ready = false,
            |node| node.revoked = true,
            |node| node.cordoned = true,
            |node| node.dedicated = true,
        ];
        for change in unusable {
            let mut node = view(3, "worker", false);
            change(&mut node);
            assert_eq!(choose_node(&[node]), None);
        }
    }

    #[test]
    fn builder_manifest_is_pinned_and_rootless() -> Result<()> {
        let data = tempfile::tempdir()?;
        registry_service::prepare(data.path())?;
        let node = address_for_slot(3);
        let (_, manifests) = render(data.path(), node, "worker")?;
        let deployment = deployment(&manifests);
        let pod = &deployment["spec"]["template"]["spec"];
        let container = &pod["containers"][0];
        assert_eq!(container["image"], IMAGE);
        assert!(IMAGE.contains("@sha256:"));
        assert_eq!(container["securityContext"]["runAsUser"], 1000);
        assert_eq!(container["securityContext"]["runAsGroup"], 1000);
        assert_eq!(
            container["securityContext"]["seccompProfile"]["type"],
            "Unconfined"
        );
        let json = serde_json::to_string(&manifests)?;
        assert!(!json.contains("\"privileged\":true"), "{json}");
        assert_eq!(container["ports"][0]["hostIP"], node.to_string());
        assert_eq!(container["ports"][0]["hostPort"], 1234);
        assert_eq!(pod["nodeSelector"]["kubernetes.io/hostname"], "worker");
        assert_eq!(deployment["spec"]["strategy"]["type"], "Recreate");
        assert_eq!(deployment["spec"]["replicas"], 1);
        let args = container["args"]
            .as_array()
            .expect("args")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            args,
            "--addr unix:///run/user/1000/buildkit/buildkitd.sock --addr tcp://0.0.0.0:1234 \
             --tlscacert /certs/ca.pem --tlscert /certs/cert.pem --tlskey /certs/key.pem \
             --oci-worker-no-process-sandbox --config /etc/buildkit/buildkitd.toml"
        );
        let namespace = manifests
            .iter()
            .find(|item| item["kind"] == "Namespace")
            .expect("namespace");
        assert_eq!(
            namespace["metadata"]["labels"]["pod-security.kubernetes.io/enforce"],
            "privileged"
        );
        let config = manifests
            .iter()
            .find(|item| item["kind"] == "ConfigMap")
            .expect("config");
        assert_eq!(
            config["data"]["buildkitd.toml"],
            "[registry.\"10.77.0.1:5000\"]\n  ca = [\"/etc/buildkit/registry-ca.pem\"]\n"
        );
        let secret = manifests
            .iter()
            .find(|item| item["kind"] == "Secret")
            .expect("secret");
        for key in ["ca.pem", "cert.pem", "key.pem"] {
            assert!(secret["data"][key].is_string(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn builder_hash_is_stable() -> Result<()> {
        let data = tempfile::tempdir()?;
        registry_service::prepare(data.path())?;
        let node = address_for_slot(3);
        let (first, manifests) = render(data.path(), node, "worker")?;
        // A restarted controller reads the same persisted certificates.
        let (second, _) = render(data.path(), node, "worker")?;
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        let deployment = deployment(&manifests);
        assert_eq!(
            deployment["metadata"]["annotations"][HASH_ANNOTATION],
            first
        );
        assert_eq!(
            deployment["spec"]["template"]["metadata"]["annotations"][HASH_ANNOTATION],
            first
        );
        let (moved, _) = render(data.path(), address_for_slot(4), "other")?;
        assert_ne!(first, moved);
        Ok(())
    }

    #[test]
    fn readiness_needs_the_current_generation_and_one_ready_pod() {
        let live = |observed: i64, ready: i64| {
            json!({
                "metadata": {"generation": 2, "annotations": {HASH_ANNOTATION: "abc"}},
                "status": {"observedGeneration": observed, "replicas": 1, "updatedReplicas": 1, "readyReplicas": ready}
            })
        };
        assert_eq!(
            deployment_status(&live(2, 1)),
            Observed {
                hash: Some("abc".to_owned()),
                ready: true,
                node: None,
            }
        );
        assert!(!deployment_status(&live(1, 1)).ready);
        let rendered = super::deployment(address_for_slot(3), "worker");
        assert_eq!(deployment_status(&rendered).node, Some(address_for_slot(3)));
        assert!(!deployment_status(&live(2, 0)).ready);
        assert_eq!(
            deployment_status(&json!({"metadata": {"generation": 1}, "status": {}})),
            Observed {
                hash: None,
                ready: false,
                node: None,
            }
        );
    }

    #[tokio::test]
    async fn ensure_follows_the_recorded_status() {
        let builders = Builders::default();
        let cluster = Uuid::new_v4();
        let short = Duration::from_millis(50);
        assert_eq!(
            builders.ensure_within(cluster, short, short).await,
            Err(BuilderError::Unreachable)
        );
        assert_eq!(builders.view(cluster), View::pending());

        builders.record(cluster, Phase::NoWorker, None);
        let error = builders.ensure(cluster).await.expect_err("no worker");
        assert_eq!(error.to_string(), "No worker node can run the builder");

        let node = (address_for_slot(3), "worker".to_owned());
        builders.record(cluster, Phase::Pending, Some(node.clone()));
        assert_eq!(
            builders.ensure_within(cluster, short, short).await,
            Err(BuilderError::NotReady)
        );
        let waiting = {
            let builders = builders.clone();
            tokio::spawn(async move { builders.ensure(cluster).await })
        };
        tokio::task::yield_now().await;
        builders.record(cluster, Phase::Ready, Some(node));
        assert_eq!(
            waiting.await.expect("waiter"),
            Ok(Endpoint {
                address: address_for_slot(3),
                port: 1234,
                server_name: "buildkitd.k1ss.internal".to_owned(),
            })
        );
        assert_eq!(
            serde_json::to_value(builders.view(cluster)).expect("view"),
            json!({"phase": "ready", "node": "worker"})
        );
    }

    async fn cluster_with_worker(database: &DatabaseConnection) -> Result<(Uuid, Uuid)> {
        use crate::database::entity::{node, site};
        use sea_orm::{ActiveValue::Set, EntityTrait, TransactionTrait, prelude::DateTimeUtc};
        let site = site::Entity::find()
            .one(database)
            .await?
            .expect("default site");
        let mut ids = Vec::new();
        for slot in 1u16..=2 {
            let id = Uuid::new_v4();
            node::Entity::insert(node::ActiveModel {
                id: Set(id),
                site_id: Set(site.id),
                name: Set(format!("Machine {slot}")),
                hostname: Set(format!("host{slot}")),
                status: Set(node::NodeStatus::Online),
                created_at: Set(DateTimeUtc::UNIX_EPOCH),
                updated_at: Set(DateTimeUtc::UNIX_EPOCH),
                revoked_at: Set(None),
                ..Default::default()
            })
            .exec(database)
            .await?;
            database
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO node_network (node_id, public_key, address_slot) VALUES (?, ?, ?)",
                    [id.into(), vec![slot as u8; 32].into(), slot.into()],
                ))
                .await?;
            ids.push(id);
        }
        let transaction = database.begin().await?;
        let cluster = crate::clusters::state::create(
            &transaction,
            serde_json::from_value(
                json!({"name": "Primary", "serverId": ids[0], "workerId": ids[1]}),
            )?,
        )
        .await?;
        transaction.commit().await?;
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE cluster_nodes SET phase = 'installed' WHERE cluster_id = ?",
                [cluster.into()],
            ))
            .await?;
        Ok((cluster, ids[1]))
    }

    async fn observe_nodes(
        database: &DatabaseConnection,
        cluster: Uuid,
        worker_ready: bool,
    ) -> Result<()> {
        let node = |name: &str, slot: u16, ready: bool, reserved: bool| {
            let resources = json!({"cpu": null, "memory": null, "pods": null});
            json!({
                "name": name, "version": "v1.35.11+k3s1", "address": address_for_slot(slot),
                "ready": ready, "unschedulable": false, "reserved": reserved,
                "capacity": resources, "allocatable": resources, "usage": null
            })
        };
        let inventory = json!({
            "apiReady": true, "namespaces": null, "metricsAvailable": false,
            "nodes": [node("controller", 1, true, true), node("agent", 2, worker_ready, false)]
        });
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE clusters SET inventory = ?, observed_at = unixepoch() WHERE id = ?",
                [inventory.to_string().into(), cluster.into()],
            ))
            .await?;
        Ok(())
    }

    async fn store_inventory(
        database: &DatabaseConnection,
        cluster: Uuid,
        inventory: Value,
        age_seconds: i64,
    ) -> Result<()> {
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE clusters SET inventory = ?, observed_at = unixepoch() - ? WHERE id = ?",
                [
                    inventory.to_string().into(),
                    age_seconds.into(),
                    cluster.into(),
                ],
            ))
            .await?;
        Ok(())
    }

    #[tokio::test]
    async fn untrusted_inventory_never_removes_the_builder() -> Result<()> {
        let directory = tempfile::tempdir()?;
        registry_service::prepare(directory.path())?;
        let data = directory.path().to_owned();
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let builders = Builders::default();
        let (cluster, _) = cluster_with_worker(&database).await?;
        let live = || {
            Some(Observed {
                hash: Some("live".to_owned()),
                ready: true,
                node: Some(address_for_slot(2)),
            })
        };
        // The node list request failed while the builder could still be read.
        let empty =
            json!({"apiReady": false, "nodes": [], "namespaces": null, "metricsAvailable": false});
        store_inventory(&database, cluster, empty, 0).await?;
        let job = plan_in(data.clone(), &database, &builders, cluster, live()).await;
        assert!(job.is_none());
        assert_eq!(builders.view(cluster).phase, Phase::Pending);
        let no_nodes =
            json!({"apiReady": true, "nodes": [], "namespaces": null, "metricsAvailable": false});
        store_inventory(&database, cluster, no_nodes, 0).await?;
        assert!(
            plan_in(data.clone(), &database, &builders, cluster, live())
                .await
                .is_none()
        );
        // The API was not ready: even a node list showing the builder node
        // NotReady never counts towards leaving it.
        observe_nodes(&database, cluster, false).await?;
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE clusters SET inventory = json_set(inventory, '$.apiReady', json('false')) WHERE id = ?",
                [cluster.into()],
            ))
            .await?;
        for _ in 0..=STRIKES {
            assert!(
                plan_in(data.clone(), &database, &builders, cluster, live())
                    .await
                    .is_none()
            );
        }
        // A stale inventory, even one listing a usable worker.
        observe_nodes(&database, cluster, true).await?;
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE clusters SET observed_at = unixepoch() - 60 WHERE id = ?",
                [cluster.into()],
            ))
            .await?;
        assert!(
            plan_in(data.clone(), &database, &builders, cluster, live())
                .await
                .is_none()
        );
        assert_eq!(builders.view(cluster).phase, Phase::Pending);
        database.close().await?;
        Ok(())
    }

    #[tokio::test]
    async fn plan_applies_only_on_change_and_removes_without_worker() -> Result<()> {
        let directory = tempfile::tempdir()?;
        registry_service::prepare(directory.path())?;
        let data = directory.path().to_owned();
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let builders = Builders::default();
        let (cluster, worker) = cluster_with_worker(&database).await?;
        let plan = |observed: Option<Observed>| {
            plan_in(data.clone(), &database, &builders, cluster, observed)
        };
        let absent = || Observed {
            hash: None,
            ready: false,
            node: None,
        };

        // No inventory yet: nothing is decided.
        assert!(plan(Some(absent())).await.is_none());
        assert_eq!(builders.view(cluster).phase, Phase::Pending);

        observe_nodes(&database, cluster, true).await?;
        let Some(Job::Apply { hash, manifests }) = plan(Some(absent())).await else {
            panic!("expected the builder to be applied");
        };
        assert_eq!(
            deployment(&manifests)["spec"]["template"]["spec"]["nodeSelector"]["kubernetes.io/hostname"],
            "agent"
        );
        assert_eq!(builders.view(cluster).phase, Phase::Pending);
        // The Agent could not read the Deployment: nothing is sent.
        assert!(plan(None).await.is_none());
        let live = |ready| Observed {
            hash: Some(hash.clone()),
            ready,
            node: Some(address_for_slot(2)),
        };
        assert!(plan(Some(live(false))).await.is_none());
        assert_eq!(builders.view(cluster).phase, Phase::Pending);
        assert!(plan(Some(live(true))).await.is_none());
        assert_eq!(
            builders.view(cluster),
            View {
                phase: Phase::Ready,
                node: Some("agent".to_owned())
            }
        );

        // The worker goes away: the builder holds for the grace period, then
        // is removed and builds fail fast.
        observe_nodes(&database, cluster, false).await?;
        for _ in 1..STRIKES {
            assert!(plan(Some(live(true))).await.is_none());
            assert_eq!(
                builders.view(cluster),
                View {
                    phase: Phase::Pending,
                    node: Some("agent".to_owned())
                }
            );
        }
        builders.with_track(cluster, |track| assert!(track.applied.is_some()));
        assert!(matches!(plan(Some(live(true))).await, Some(Job::Remove)));
        // Reinstalling the same manifests later does not wait for the backoff.
        builders.with_track(cluster, |track| assert!(track.applied.is_none()));
        assert_eq!(builders.ensure(cluster).await, Err(BuilderError::NoWorker));
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE nodes SET revoked_at = 1 WHERE id = ?",
                [worker.into()],
            ))
            .await?;
        observe_nodes(&database, cluster, true).await?;
        assert!(plan(Some(absent())).await.is_none());
        assert_eq!(builders.view(cluster).phase, Phase::NoWorker);
        database.close().await?;
        Ok(())
    }

    #[tokio::test]
    async fn failed_apply_is_resent_at_most_once_a_minute() -> Result<()> {
        let directory = tempfile::tempdir()?;
        registry_service::prepare(directory.path())?;
        let data = directory.path().to_owned();
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let builders = Builders::default();
        let (cluster, _) = cluster_with_worker(&database).await?;
        observe_nodes(&database, cluster, true).await?;
        let absent = || {
            Some(Observed {
                hash: None,
                ready: false,
                node: None,
            })
        };
        let plan = || plan_in(data.clone(), &database, &builders, cluster, absent());
        assert!(matches!(plan().await, Some(Job::Apply { .. })));
        // The apply did not take: the next polls send nothing.
        assert!(plan().await.is_none());
        assert!(plan().await.is_none());
        assert_eq!(builders.view(cluster).phase, Phase::Pending);
        builders.with_track(cluster, |track| {
            let (_, at) = track.applied.as_mut().expect("applied");
            *at = Instant::now()
                .checked_sub(APPLY_RETRY + Duration::from_secs(1))
                .expect("instant");
        });
        assert!(matches!(plan().await, Some(Job::Apply { .. })));
        assert!(plan().await.is_none());
        database.close().await?;
        Ok(())
    }

    #[test]
    fn unlisted_builder_node_counts_as_unusable_in_a_trusted_inventory() {
        let current = address_for_slot(4);
        // The Kubernetes node is gone while the member row remains.
        let mut unlisted = view(4, "", false);
        unlisted.ready = false;
        let with_other = [view(3, "other", false), unlisted.clone()];
        let mut strikes = 0;
        for _ in 1..STRIKES {
            assert_eq!(
                place(Some(&with_other), Some(current), &mut strikes),
                Placement::Hold
            );
        }
        assert_eq!(
            place(Some(&with_other), Some(current), &mut strikes),
            Placement::Run(address_for_slot(3))
        );

        // Revoked and absent: removed when no other node can run it.
        let mut revoked = unlisted;
        revoked.revoked = true;
        let alone = [view(1, "controller", true), revoked];
        let mut strikes = 0;
        for _ in 1..STRIKES {
            assert_eq!(
                place(Some(&alone), Some(current), &mut strikes),
                Placement::Hold
            );
        }
        assert_eq!(
            place(Some(&alone), Some(current), &mut strikes),
            Placement::NoWorker
        );
    }

    #[test]
    fn placement_is_sticky_and_waits_before_leaving_a_node() {
        let current = address_for_slot(4);
        let healthy = [view(1, "controller", true), view(4, "worker", false)];
        let mut strikes = 0;
        assert_eq!(place(None, Some(current), &mut strikes), Placement::Unknown);
        assert_eq!(
            place(Some(&healthy), Some(current), &mut strikes),
            Placement::Run(current)
        );

        // A lower address that appears does not move a healthy builder.
        let grown = [
            view(1, "controller", true),
            view(3, "newcomer", false),
            view(4, "worker", false),
        ];
        assert_eq!(
            place(Some(&grown), Some(current), &mut strikes),
            Placement::Run(current)
        );

        // A single NotReady flap holds, then the node is usable again.
        let mut flapping = grown.clone();
        flapping[2].ready = false;
        assert_eq!(
            place(Some(&flapping), Some(current), &mut strikes),
            Placement::Hold
        );
        assert_eq!(strikes, 1);
        assert_eq!(
            place(Some(&grown), Some(current), &mut strikes),
            Placement::Run(current)
        );
        assert_eq!(strikes, 0);

        // Missing from a trusted inventory: one more strike.
        let mut unlisted = grown.clone();
        unlisted[2].name.clear();
        unlisted[2].ready = false;
        assert_eq!(
            place(Some(&unlisted), Some(current), &mut strikes),
            Placement::Hold
        );
        assert_eq!(strikes, 1);

        // Reserved by the operator: the builder leaves after the grace period
        // for the other usable node.
        let mut reserved = grown.clone();
        reserved[2].reserved = true;
        for _ in 2..STRIKES {
            assert_eq!(
                place(Some(&reserved), Some(current), &mut strikes),
                Placement::Hold
            );
        }
        assert_eq!(
            place(Some(&reserved), Some(current), &mut strikes),
            Placement::Run(address_for_slot(3))
        );
        assert_eq!(strikes, 0);

        // No other usable node: removal after the same delay, and again at
        // every later observation while the Deployment stays.
        let alone = [view(1, "controller", true), {
            let mut node = view(4, "worker", false);
            node.cordoned = true;
            node
        }];
        for _ in 1..STRIKES {
            assert_eq!(
                place(Some(&alone), Some(current), &mut strikes),
                Placement::Hold
            );
        }
        assert_eq!(
            place(Some(&alone), Some(current), &mut strikes),
            Placement::NoWorker
        );
        assert_eq!(
            place(Some(&alone), Some(current), &mut strikes),
            Placement::NoWorker
        );

        // A node removed from the cluster counts as unusable.
        let mut strikes = STRIKES - 1;
        assert_eq!(
            place(Some(&healthy[..1]), Some(current), &mut strikes),
            Placement::NoWorker
        );
        // Nothing live: the first usable node, without waiting.
        assert_eq!(
            place(Some(&grown), None, &mut strikes),
            Placement::Run(address_for_slot(3))
        );
        assert_eq!(strikes, 0);
    }

    #[test]
    fn client_certificate_is_persisted_and_reissued_for_a_new_ca() -> Result<()> {
        let data = tempfile::tempdir()?;
        registry_service::prepare(data.path())?;
        let paths = client_paths(data.path())?;
        let cert = fs::read_to_string(&paths.cert)?;
        assert_eq!(fs::metadata(&paths.key)?.mode() & 0o777, 0o600);
        assert_eq!(
            fs::read_to_string(&paths.ca)?,
            Authority::load_or_create(&registry_service::build_dir(data.path()))?.ca_pem()
        );
        assert_eq!(fs::read_to_string(&client_paths(data.path())?.cert)?, cert);

        let build = registry_service::build_dir(data.path());
        fs::remove_file(build.join("ca.pem"))?;
        fs::remove_file(build.join("ca.key"))?;
        Authority::load_or_create(&build)?;
        assert_ne!(fs::read_to_string(&client_paths(data.path())?.cert)?, cert);
        Ok(())
    }

    #[test]
    fn client_paths_hold_the_push_credentials_for_buildctl() -> Result<()> {
        let data = tempfile::tempdir()?;
        registry_service::prepare(data.path())?;
        let paths = client_paths(data.path())?;
        let build = registry_service::build_dir(data.path());
        assert_eq!(paths.docker_config, build.join("docker"));
        assert_eq!(fs::metadata(&paths.docker_config)?.mode() & 0o777, 0o700);
        let file = paths.docker_config.join("config.json");
        assert_eq!(fs::metadata(&file)?.mode() & 0o777, 0o600);
        let config: Value = serde_json::from_slice(&fs::read(&file)?)?;
        let credentials = Credentials::load(&build)?;
        let expected = STANDARD.encode(format!(
            "{}:{}",
            credentials.push_user, credentials.push_password
        ));
        assert_eq!(config["auths"]["10.77.0.1:5000"]["auth"], expected);
        Ok(())
    }
}
