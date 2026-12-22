use std::{
    collections::BTreeMap,
    io::Write,
    net::Ipv4Addr,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{distribution, node::KUBECONFIG};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    pub(crate) api_ready: bool,
    pub(crate) nodes: Vec<Node>,
    pub(super) namespaces: Option<Vec<Namespace>>,
    pub(super) metrics_available: bool,
    #[serde(default)]
    pub(super) pod_metrics: Option<Vec<PodMetric>>,
    #[serde(default)]
    events: Option<Vec<Event>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Node {
    pub(crate) name: String,
    #[serde(default)]
    pub(super) uid: String,
    version: String,
    pub(crate) address: Option<Ipv4Addr>,
    pub(crate) ready: bool,
    pub(crate) unschedulable: bool,
    #[serde(default)]
    pub(crate) reserved: bool,
    /// Carries the gateway label that Traefik selects.
    #[serde(default)]
    pub(crate) gateway: bool,
    /// Still carries the label k1ss set before the current one; never sent
    /// to the controller.
    #[serde(skip)]
    pub(crate) legacy_gateway: bool,
    capacity: Resources,
    allocatable: Resources,
    usage: Option<Usage>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resources {
    cpu: Option<String>,
    memory: Option<String>,
    pods: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Usage {
    cpu: String,
    memory: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PodMetric {
    namespace: String,
    name: String,
    cpu_millicores: f64,
    memory_bytes: f64,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Namespace {
    pub(super) name: String,
    pub(super) uid: String,
    phase: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    id: String,
    namespace: String,
    kind: String,
    object: String,
    reason: String,
    message: String,
    last_seen: String,
    count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiEvent {
    metadata: EventMetadata,
    #[serde(rename = "type", default)]
    kind: String,
    regarding: EventObject,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    note: String,
    event_time: Option<String>,
    deprecated_last_timestamp: Option<String>,
    deprecated_count: Option<u32>,
    series: Option<EventSeries>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventMetadata {
    uid: String,
    namespace: String,
    creation_timestamp: String,
}

#[derive(Deserialize)]
struct EventObject {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventSeries {
    last_observed_time: String,
    count: u32,
}

impl From<ApiEvent> for Event {
    fn from(event: ApiEvent) -> Self {
        let (last_seen, count) = event.series.map_or_else(
            || {
                (
                    event
                        .deprecated_last_timestamp
                        .or(event.event_time)
                        .unwrap_or(event.metadata.creation_timestamp),
                    event.deprecated_count.unwrap_or(1).max(1),
                )
            },
            |series| (series.last_observed_time, series.count),
        );
        Self {
            id: event.metadata.uid,
            namespace: event.metadata.namespace,
            kind: event.kind.chars().take(24).collect(),
            object: format!("{}/{}", event.regarding.kind, event.regarding.name)
                .chars()
                .take(128)
                .collect(),
            reason: event.reason.chars().take(128).collect(),
            message: event.note.chars().take(256).collect(),
            last_seen,
            count,
        }
    }
}

fn events(address: Ipv4Addr) -> Option<Vec<Event>> {
    let list =
        get::<List<ApiEvent>>(address, &["get", "--raw=/apis/events.k8s.io/v1/events"]).ok()?;
    let mut events = list.items.into_iter().map(Event::from).collect::<Vec<_>>();
    events.sort_unstable_by_key(|event| {
        std::cmp::Reverse(
            sea_orm::prelude::DateTimeWithTimeZone::parse_from_rfc3339(&event.last_seen).ok(),
        )
    });
    events.truncate(20);
    Some(events)
}

pub(super) fn observe(address: Ipv4Addr) -> Snapshot {
    let api_ready = kubectl(address, &["get", "--raw=/readyz"])
        .output()
        .is_ok_and(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "ok"
        });
    let raw_nodes = get::<List<ApiNode>>(address, &["get", "--raw=/api/v1/nodes"]).ok();
    let metrics = get::<List<ApiMetric>>(
        address,
        &["get", "--raw=/apis/metrics.k8s.io/v1beta1/nodes"],
    )
    .ok();
    let metrics_available = metrics.is_some();
    let mut usage = metrics
        .into_iter()
        .flat_map(|list| list.items)
        .map(|metric| (metric.metadata.name, metric.usage))
        .collect::<BTreeMap<_, _>>();
    let nodes = raw_nodes
        .into_iter()
        .flat_map(|list| list.items)
        .take(100)
        .map(|node| Node {
            usage: usage.remove(&node.metadata.name),
            name: node.metadata.name,
            uid: node.metadata.uid,
            version: node.status.node_info.kubelet_version,
            address: node
                .status
                .addresses
                .into_iter()
                .find(|item| item.kind == "InternalIP")
                .and_then(|item| item.address.parse().ok()),
            ready: node
                .status
                .conditions
                .iter()
                .any(|item| item.kind == "Ready" && item.status == "True"),
            unschedulable: node.spec.unschedulable,
            reserved: node.spec.taints.iter().any(|taint| {
                taint.key == super::reservation::TAINT_KEY
                    && taint.effect == super::reservation::TAINT_EFFECT
            }),
            gateway: node
                .metadata
                .labels
                .get(super::reservation::GATEWAY_LABEL_KEY)
                == Some(&super::reservation::GATEWAY_LABEL_VALUE.to_owned()),
            legacy_gateway: node
                .metadata
                .labels
                .contains_key(super::reservation::LEGACY_GATEWAY_LABEL_KEY),
            capacity: node.status.capacity,
            allocatable: node.status.allocatable,
        })
        .collect();
    let namespaces = get::<List<ApiNamespace>>(address, &["get", "--raw=/api/v1/namespaces"])
        .ok()
        .map(|list| {
            list.items
                .into_iter()
                .take(200)
                .map(|item| Namespace {
                    name: item.metadata.name,
                    uid: item.metadata.uid,
                    phase: item.status.phase,
                })
                .collect()
        });
    let pod_metrics =
        get::<List<ApiPodMetric>>(address, &["get", "--raw=/apis/metrics.k8s.io/v1beta1/pods"])
            .ok()
            .map(|list| {
                let mut pods = list
                    .items
                    .into_iter()
                    .filter_map(|pod| {
                        let (mut cpu, mut memory) = (0.0, 0.0);
                        for container in pod.containers {
                            cpu += quantity(&container.usage.cpu)?;
                            memory += quantity(&container.usage.memory)?;
                        }
                        Some(PodMetric {
                            namespace: pod.metadata.namespace,
                            name: pod.metadata.name,
                            cpu_millicores: cpu * 1000.0,
                            memory_bytes: memory,
                        })
                    })
                    .take(200)
                    .collect::<Vec<_>>();
                pods.sort_by(|first, second| {
                    (&first.namespace, &first.name).cmp(&(&second.namespace, &second.name))
                });
                pods
            });
    Snapshot {
        api_ready,
        nodes,
        namespaces,
        metrics_available,
        pod_metrics,
        events: if api_ready { events(address) } else { None },
    }
}

pub(crate) fn kubectl(address: Ipv4Addr, args: &[&str]) -> Command {
    let binary = distribution::cached_path(Path::new(crate::path::CACHE_DIR));
    let mut command = Command::new(binary);
    command
        .args([
            "kubectl",
            "--kubeconfig",
            KUBECONFIG,
            "--server",
            &format!("https://{address}:6443"),
            "--request-timeout=3s",
        ])
        .args(args);
    command
}

/// The namespace of the k1ss system objects of a cluster: the builder and the
/// controller passthrough route.
pub(crate) const SYSTEM_NAMESPACE: &str = "k1ss-system";

/// The `k1ss-system` Namespace. Every apply that lists it sends this same
/// object, so that the shared `k1ss` field manager never drops a label set by
/// another apply. The rootless builder needs the privileged profile.
pub(crate) fn system_namespace() -> Value {
    json!({
        "apiVersion": "v1", "kind": "Namespace",
        "metadata": {
            "name": SYSTEM_NAMESPACE,
            "labels": {"pod-security.kubernetes.io/enforce": "privileged"}
        }
    })
}

/// Applies `items` as one `v1/List` with server-side apply, owned by the
/// `k1ss` field manager.
pub(crate) fn apply(address: Ipv4Addr, items: &[Value]) -> Result<()> {
    let list = json!({"apiVersion": "v1", "kind": "List", "items": items});
    let mut child = kubectl(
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

/// The SHA-256 of `items`, in hexadecimal. serde_json maps are ordered by
/// key, so equal objects hash equally.
pub(crate) fn digest(items: &[Value]) -> String {
    let bytes = serde_json::to_vec(items).expect("serializing JSON values is infallible");
    Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn get<T: DeserializeOwned>(address: Ipv4Addr, args: &[&str]) -> Result<T> {
    let output = kubectl(address, args).output()?;
    ensure!(output.status.success(), "Kubernetes API request failed");
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[derive(Deserialize)]
struct List<T> {
    items: Vec<T>,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    #[serde(default)]
    uid: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct ApiNode {
    metadata: Metadata,
    spec: NodeSpec,
    status: NodeStatus,
}

#[derive(Deserialize)]
struct NodeSpec {
    #[serde(default)]
    unschedulable: bool,
    #[serde(default)]
    taints: Vec<Taint>,
}

#[derive(Deserialize)]
struct Taint {
    key: String,
    effect: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeStatus {
    addresses: Vec<Address>,
    conditions: Vec<Condition>,
    node_info: NodeInfo,
    capacity: Resources,
    allocatable: Resources,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeInfo {
    kubelet_version: String,
}

#[derive(Deserialize)]
struct Address {
    #[serde(rename = "type")]
    kind: String,
    address: String,
}

#[derive(Deserialize)]
struct Condition {
    #[serde(rename = "type")]
    kind: String,
    status: String,
}

#[derive(Deserialize)]
struct ApiMetric {
    metadata: Metadata,
    usage: Usage,
}

#[derive(Deserialize)]
struct ApiNamespace {
    metadata: Metadata,
    status: NamespaceStatus,
}

#[derive(Deserialize)]
struct NamespaceStatus {
    phase: String,
}

#[derive(Deserialize)]
struct ApiPodMetric {
    metadata: PodMetadata,
    containers: Vec<ApiContainerMetric>,
}

#[derive(Deserialize)]
struct PodMetadata {
    name: String,
    namespace: String,
}

#[derive(Deserialize)]
struct ApiContainerMetric {
    usage: Usage,
}

fn quantity(value: &str) -> Option<f64> {
    let suffixes = [
        ("Ki", 1024_f64),
        ("Mi", 1024_f64.powi(2)),
        ("Gi", 1024_f64.powi(3)),
        ("Ti", 1024_f64.powi(4)),
        ("Pi", 1024_f64.powi(5)),
        ("Ei", 1024_f64.powi(6)),
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    let (number, factor) = suffixes
        .iter()
        .find_map(|(suffix, factor)| value.strip_suffix(suffix).map(|number| (number, *factor)))
        .unwrap_or((value, 1.0));
    let result = number.parse::<f64>().ok()? * factor;
    (result.is_finite() && result >= 0.0).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cpu_and_memory_quantities() {
        assert_eq!(quantity("200000000n"), Some(0.2));
        assert_eq!(quantity("125m"), Some(0.125));
        assert_eq!(quantity("2"), Some(2.0));
        assert_eq!(quantity("128Mi"), Some(134217728.0));
        assert_eq!(quantity("12e3"), Some(12000.0));
        assert_eq!(quantity("NaN"), None);
    }
}
