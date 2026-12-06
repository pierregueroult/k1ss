use std::{collections::HashMap, net::Ipv4Addr, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use sea_orm::{ConnectionTrait, DbBackend, EntityTrait, Statement};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, oneshot},
    time::timeout,
};
use uuid::Uuid;

use crate::{clusters::kubernetes::kubectl, database::entity::cluster};

use super::{Error, deployment};

#[derive(Clone, Default)]
pub(crate) struct Broker(Arc<Mutex<HashMap<Uuid, Request>>>);

struct Request {
    job: Job,
    result: oneshot::Sender<Option<Value>>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Job {
    id: Uuid,
    namespace: String,
    environment: Uuid,
    query: Query,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Report {
    id: Uuid,
    data: Option<Value>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) enum Query {
    Pods,
    Logs {
        pod: String,
        container: String,
        previous: bool,
        since_seconds: u32,
    },
}

impl Query {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if let Self::Logs {
            pod,
            container,
            since_seconds,
            ..
        } = self
            && (!valid_name(pod) || !valid_name(container) || !(1..=86400).contains(since_seconds))
        {
            return Err(Error::Invalid("Invalid log target or time range"));
        }
        Ok(())
    }
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
        })
}

#[derive(Clone)]
pub(crate) struct Scope {
    cluster: Uuid,
    namespace: String,
    environment: Uuid,
    pub(crate) local: bool,
}

pub(crate) async fn scope(
    db: &impl ConnectionTrait,
    app: Uuid,
    environment: Uuid,
) -> Result<Scope, Error> {
    let target = deployment::observation_target(db, app, environment).await?;
    let local = db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT 1 FROM cluster_nodes JOIN node_network USING (node_id)
         WHERE cluster_nodes.cluster_id = ? AND cluster_nodes.role = 'server' AND node_network.address_slot = 1",
        [target.cluster_id.into()],
    )).await?.is_some();
    Ok(Scope {
        cluster: target.cluster_id,
        namespace: target.namespace,
        environment,
        local,
    })
}

pub(crate) async fn inventory(db: &impl ConnectionTrait, scope: &Scope) -> Result<Value, Error> {
    let cluster = cluster::Entity::find_by_id(scope.cluster)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let raw = cluster
        .inventory
        .as_deref()
        .map(serde_json::from_str::<Value>)
        .transpose()?
        .unwrap_or(Value::Null);
    let select = |key: &str| {
        raw[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["namespace"] == scope.namespace)
            .cloned()
            .collect::<Vec<_>>()
    };
    Ok(json!({
        "observedAt":cluster.observed_at,
        "apiReady":raw["apiReady"].as_bool().unwrap_or(false),
        "metricsAvailable":raw["metricsAvailable"].as_bool().unwrap_or(false),
        "metrics":select("podMetrics"),
        "events":select("events"),
        "livePodsAvailable":scope.local
    }))
}

impl Broker {
    pub(crate) async fn request(&self, scope: &Scope, query: Query) -> Result<Value> {
        ensure!(scope.local, "Local cluster observation is unavailable");
        let (result, receiver) = oneshot::channel();
        {
            let mut requests = self.0.lock().await;
            requests.retain(|_, entry| !entry.result.is_closed());
            ensure!(
                !requests.contains_key(&scope.cluster),
                "Another observation is in progress"
            );
            requests.insert(
                scope.cluster,
                Request {
                    job: Job {
                        id: Uuid::new_v4(),
                        namespace: scope.namespace.clone(),
                        environment: scope.environment,
                        query,
                    },
                    result,
                },
            );
        }
        timeout(Duration::from_secs(22), receiver)
            .await
            .context("Cluster observation timed out")??
            .context("Kubernetes observation is unavailable")
    }

    pub(crate) async fn pending(&self, cluster: Uuid, report: Option<Report>) -> Option<Job> {
        let mut requests = self.0.lock().await;
        requests.retain(|_, entry| !entry.result.is_closed());
        if let Some(report) = report
            && requests
                .get(&cluster)
                .is_some_and(|request| request.job.id == report.id)
            && let Some(request) = requests.remove(&cluster)
        {
            let _ = request.result.send(report.data);
        }
        requests.get(&cluster).map(|request| request.job.clone())
    }
}

pub(crate) fn execute(address: Ipv4Addr, job: Job) -> Report {
    let data = (address == crate::network::CONTROLLER_ADDRESS)
        .then(|| observe(address, &job).ok())
        .flatten();
    Report { id: job.id, data }
}

fn observe(address: Ipv4Addr, job: &Job) -> Result<Value> {
    let selector = format!(
        "k1ss.dev/environment={},app.kubernetes.io/managed-by=k1ss-applications",
        job.environment
    );
    match &job.query {
        Query::Pods => {
            let output = kubectl(
                address,
                &[
                    "get",
                    "pods",
                    "-n",
                    &job.namespace,
                    "-l",
                    &selector,
                    "-o",
                    "json",
                ],
            )
            .output()?;
            ensure!(output.status.success(), "Cannot list application pods");
            let list: Value = serde_json::from_slice(&output.stdout)?;
            let pods = list["items"].as_array().context("Missing application pods")?.iter().take(250).map(|pod| {
                let statuses = pod["status"]["containerStatuses"].as_array();
                let containers = pod["spec"]["containers"].as_array().into_iter().flatten()
                    .filter_map(|container| container["name"].as_str()).collect::<Vec<_>>();
                json!({
                    "name":pod["metadata"]["name"],
                    "componentId":pod["metadata"]["labels"]["k1ss.dev/component"],
                    "phase":pod["status"]["phase"].as_str().unwrap_or("Pending"),
                    "ready":pod["status"]["conditions"].as_array().into_iter().flatten()
                        .any(|condition| condition["type"] == "Ready" && condition["status"] == "True"),
                    "restarts":statuses.into_iter().flatten().filter_map(|status| status["restartCount"].as_u64()).sum::<u64>(),
                    "containers":containers
                })
            }).collect::<Vec<_>>();
            Ok(json!(pods))
        }
        Query::Logs {
            pod,
            container,
            previous,
            since_seconds,
        } => {
            job.query.validate()?;
            let result = kubectl(
                address,
                &["get", "pod", pod, "-n", &job.namespace, "-o", "json"],
            )
            .output()?;
            ensure!(result.status.success(), "Pod lookup failed");
            let actual: Value = serde_json::from_slice(&result.stdout)?;
            ensure!(
                actual["metadata"]["labels"]["k1ss.dev/environment"] == json!(job.environment)
                    && actual["metadata"]["labels"]["app.kubernetes.io/managed-by"]
                        == "k1ss-applications"
                    && actual["spec"]["containers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|entry| entry["name"] == *container),
                "Pod does not belong to this application environment"
            );
            let mut command = kubectl(
                address,
                &[
                    "logs",
                    pod,
                    "-c",
                    container,
                    "-n",
                    &job.namespace,
                    "--timestamps",
                    "--tail=200",
                    "--limit-bytes=24576",
                    &format!("--since={since_seconds}s"),
                ],
            );
            if *previous {
                command.arg("--previous");
            }
            let output = command.output()?;
            ensure!(output.status.success(), "Kubernetes logs are unavailable");
            Ok(json!({"text":String::from_utf8_lossy(&output.stdout)}))
        }
    }
}
