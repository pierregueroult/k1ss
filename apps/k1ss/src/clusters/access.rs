use std::{
    collections::HashMap, io::Write, net::Ipv4Addr, path::Path, process::Stdio, sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    sync::{Mutex, oneshot},
    time::{Instant, timeout},
};
use uuid::Uuid;

use super::{kubernetes, node};

const LIFETIME: Duration = Duration::from_secs(30);

#[derive(Clone, Default)]
pub(crate) struct Broker(Arc<Mutex<HashMap<Uuid, Request>>>);

struct Request {
    id: Uuid,
    expires_at: Instant,
    reply: oneshot::Sender<Option<String>>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct ResultMessage {
    id: Uuid,
    kubeconfig: Option<String>,
}

impl Broker {
    pub(crate) async fn request(&self, cluster: Uuid) -> Result<String> {
        let (reply, receiver) = oneshot::channel();
        let id = Uuid::new_v4();
        {
            let mut requests = self.0.lock().await;
            requests
                .retain(|_, entry| !entry.reply.is_closed() && entry.expires_at > Instant::now());
            ensure!(
                !requests.contains_key(&cluster),
                "Another kubeconfig export is already in progress"
            );
            requests.insert(
                cluster,
                Request {
                    id,
                    expires_at: Instant::now() + LIFETIME,
                    reply,
                },
            );
        }
        let result = timeout(LIFETIME, receiver).await;
        {
            let mut requests = self.0.lock().await;
            if requests
                .get(&cluster)
                .is_some_and(|request| request.id == id)
            {
                requests.remove(&cluster);
            }
        }
        result
            .context("Timed out waiting for the cluster Agent")??
            .context("The cluster Agent could not issue a kubeconfig")
    }

    pub(super) async fn pending(
        &self,
        cluster: Uuid,
        result: Option<ResultMessage>,
    ) -> Option<Uuid> {
        let mut requests = self.0.lock().await;
        requests.retain(|_, entry| !entry.reply.is_closed() && entry.expires_at > Instant::now());
        if let Some(result) = result
            && requests
                .get(&cluster)
                .is_some_and(|request| request.id == result.id)
            && let Some(request) = requests.remove(&cluster)
        {
            let _ = request.reply.send(result.kubeconfig);
        }
        requests.get(&cluster).map(|request| request.id)
    }
}

pub(super) fn issue(address: Ipv4Addr, id: Uuid) -> ResultMessage {
    ResultMessage {
        id,
        kubeconfig: create(address)
            .map_err(|error| {
                eprintln!("Kubeconfig export failed: {error:#}");
            })
            .ok(),
    }
}

fn create(address: Ipv4Addr) -> Result<String> {
    let identity = "k1ss-observer";
    let binding = json!({
        "apiVersion":"v1", "kind":"List", "items":[
            {"apiVersion":"v1", "kind":"ServiceAccount","metadata":{"name":identity,"namespace":"kube-system"},"automountServiceAccountToken":false},
            {"apiVersion":"rbac.authorization.k8s.io/v1","kind":"ClusterRole","metadata":{"name":identity},
             "rules":[
                {"apiGroups":[""],"resources":["namespaces","nodes","pods","services","events","persistentvolumeclaims"],"verbs":["get","list","watch"]},
                {"apiGroups":["apps"],"resources":["deployments","statefulsets","daemonsets","replicasets"],"verbs":["get","list","watch"]},
                {"apiGroups":["metrics.k8s.io"],"resources":["nodes","pods"],"verbs":["get","list"]}
             ]},
            {"apiVersion":"rbac.authorization.k8s.io/v1","kind":"ClusterRoleBinding","metadata":{"name":identity},
             "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"ClusterRole","name":identity},
             "subjects":[{"kind":"ServiceAccount","name":identity,"namespace":"kube-system"}]}
        ]
    });
    let mut child = kubernetes::kubectl(
        address,
        &["apply", "--server-side", "--field-manager=k1ss", "-f", "-"],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .context("Missing Kubernetes request stdin")?;
    stdin.write_all(&serde_json::to_vec(&binding)?)?;
    drop(stdin);
    ensure!(
        child.wait()?.success(),
        "Failed to configure Kubernetes read-only access"
    );
    let output = kubernetes::kubectl(
        address,
        &[
            "-n",
            "kube-system",
            "create",
            "token",
            identity,
            "--duration=10m",
        ],
    )
    .output()?;
    ensure!(
        output.status.success(),
        "Kubernetes rejected the token request"
    );
    let token = std::str::from_utf8(&output.stdout)?.trim();
    ensure!(!token.is_empty(), "Kubernetes returned an empty token");
    let ca = std::fs::read(Path::new(node::DATA_DIR).join("server/tls/server-ca.crt"))?;
    Ok(serde_json::to_string_pretty(&json!({
        "apiVersion":"v1", "kind":"Config",
        "clusters":[{"name":"k1ss","cluster":{"server":format!("https://{address}:6443"),"certificate-authority-data":STANDARD.encode(ca)}}],
        "contexts":[{"name":"k1ss","context":{"cluster":"k1ss","user":identity}}], "current-context":"k1ss",
        "users":[{"name":identity,"user":{"token":token}}]
    }))?)
}
