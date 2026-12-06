use std::{
    io::Write,
    net::Ipv4Addr,
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    kubernetes::{self, Snapshot},
    node,
    state::CreateError,
};
use crate::{
    database::entity::{cluster, cluster_node, worker_removal},
    network::address_for_slot,
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Drain,
    Cordon,
    MaintenanceDrain,
    Uncordon,
    Stop,
    Forget,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Drain | Self::Cordon | Self::MaintenanceDrain | Self::Uncordon => "drain",
            Self::Stop => "stop",
            Self::Forget => "forget",
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    #[default]
    Remove,
    Cordon,
    Drain,
    Uncordon,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Remove => "remove",
            Self::Cordon => "cordon",
            Self::Drain => "drain",
            Self::Uncordon => "uncordon",
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Job {
    id: Uuid,
    stage: Stage,
    name: String,
    uid: String,
    allow_empty_dir: bool,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Report {
    id: Uuid,
    stage: Stage,
    success: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    node_id: Uuid,
    stage: String,
    action: String,
    error: Option<String>,
}

pub(crate) async fn enqueue(
    db: &impl ConnectionTrait,
    cluster_id: Uuid,
    node_id: Uuid,
    action: Action,
    allow_empty_dir: bool,
) -> Result<(), CreateError> {
    super::deletion::active(db, cluster_id).await?;
    let membership = cluster_node::Entity::find_by_id(node_id)
        .one(db)
        .await?
        .filter(|member| {
            member.cluster_id == cluster_id
                && (action != Action::Remove || member.role == "worker")
                && member.phase == "installed"
        })
        .ok_or(CreateError::Conflict(
            "Select an eligible installed node in this cluster",
        ))?;
    if let Some(active) = worker_removal::Entity::find()
        .filter(worker_removal::Column::NodeId.eq(node_id))
        .filter(worker_removal::Column::Stage.ne("succeeded"))
        .one(db)
        .await?
    {
        if active.action != action.name() && active.error.is_some() && active.action != "remove" {
            worker_removal::Entity::delete_by_id(active.id)
                .exec(db)
                .await?;
        } else {
            if active.action != action.name() || active.error.is_none() {
                return Err(CreateError::Conflict(
                    "An operation is already pending for this machine",
                ));
            }
            worker_removal::Entity::update_many()
                .col_expr(
                    worker_removal::Column::Error,
                    sea_orm::sea_query::Expr::value(Option::<String>::None),
                )
                .col_expr(
                    worker_removal::Column::AllowEmptyDir,
                    sea_orm::sea_query::Expr::value(allow_empty_dir),
                )
                .filter(worker_removal::Column::Id.eq(active.id))
                .exec(db)
                .await?;
            return Ok(());
        }
    }

    let cluster = cluster::Entity::find_by_id(membership.cluster_id)
        .one(db)
        .await?
        .ok_or(CreateError::Conflict("Cluster not found"))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let snapshot = cluster
        .inventory
        .and_then(|snapshot| serde_json::from_str::<Snapshot>(&snapshot).ok());
    let Some(snapshot) = snapshot.filter(|snapshot| {
        snapshot.api_ready && cluster.observed_at.is_some_and(|time| time >= now - 30)
    }) else {
        return Err(CreateError::Conflict("Kubernetes API is unavailable"));
    };
    let row = db.query_one_raw(sea_orm::Statement::from_sql_and_values(
        sea_orm::DbBackend::Sqlite,
        "SELECT address_slot FROM node_network JOIN nodes ON nodes.id = node_id WHERE node_id = ? AND revoked_at IS NULL",
        [node_id.into()],
    )).await?.ok_or(CreateError::Conflict("The machine has no WireGuard access"))?;
    let slot: u16 = row.try_get_by_index(0)?;
    let target = snapshot
        .nodes
        .into_iter()
        .find(|node| node.address == Some(address_for_slot(slot)))
        .filter(|node| Uuid::parse_str(&node.uid).is_ok())
        .ok_or(CreateError::Conflict(
            "The machine was not found in the Kubernetes inventory",
        ))?;
    worker_removal::Entity::insert(worker_removal::ActiveModel {
        id: Set(Uuid::new_v4()),
        cluster_id: Set(cluster_id),
        node_id: Set(node_id),
        kubernetes_name: Set(target.name),
        kubernetes_uid: Set(target.uid),
        stage: Set("drain".to_owned()),
        action: Set(action.name().to_owned()),
        error: Set(None),
        allow_empty_dir: Set(allow_empty_dir),
    })
    .exec(db)
    .await?;
    Ok(())
}

pub(super) async fn list(
    db: &impl ConnectionTrait,
    id: Uuid,
) -> Result<Vec<Entry>, sea_orm::DbErr> {
    Ok(worker_removal::Entity::find()
        .filter(worker_removal::Column::ClusterId.eq(id))
        .filter(worker_removal::Column::Stage.ne("succeeded"))
        .limit(8)
        .all(db)
        .await?
        .into_iter()
        .map(|item| Entry {
            node_id: item.node_id,
            stage: item.stage,
            action: item.action,
            error: item.error,
        })
        .collect())
}

pub(super) async fn reconcile(
    db: &impl ConnectionTrait,
    cluster: Uuid,
    node_id: Uuid,
    server: bool,
    report: Option<Report>,
) -> Result<Option<Job>, sea_orm::DbErr> {
    let mut query = worker_removal::Entity::find()
        .filter(worker_removal::Column::ClusterId.eq(cluster))
        .filter(worker_removal::Column::Error.is_null());
    query = if server {
        query.filter(worker_removal::Column::Stage.is_in(["drain", "forget"]))
    } else {
        query
            .filter(worker_removal::Column::NodeId.eq(node_id))
            .filter(worker_removal::Column::Stage.eq("stop"))
    };
    if let Some(report) = &report {
        query = query.filter(worker_removal::Column::Id.eq(report.id));
    }
    let Some(removal) = query.one(db).await? else {
        return Ok(None);
    };
    let stage = match (removal.stage.as_str(), removal.action.as_str()) {
        ("drain", "remove") => Stage::Drain,
        ("drain", "cordon") => Stage::Cordon,
        ("drain", "drain") => Stage::MaintenanceDrain,
        ("drain", "uncordon") => Stage::Uncordon,
        ("stop", "remove") => Stage::Stop,
        ("forget", "remove") => Stage::Forget,
        _ => return Ok(None),
    };
    if let Some(report) = report.filter(|report| report.id == removal.id && report.stage == stage) {
        if report.success
            && matches!(
                stage,
                Stage::Cordon | Stage::MaintenanceDrain | Stage::Uncordon
            )
        {
            worker_removal::Entity::delete_by_id(removal.id)
                .exec(db)
                .await?;
            return Ok(None);
        }
        let next = match stage {
            Stage::Drain => "stop",
            Stage::Cordon | Stage::MaintenanceDrain | Stage::Uncordon => "drain",
            Stage::Stop => "forget",
            Stage::Forget => "succeeded",
        };
        worker_removal::Entity::update_many()
            .col_expr(
                worker_removal::Column::Stage,
                sea_orm::sea_query::Expr::value(if report.success { next } else { stage.name() }),
            )
            .col_expr(
                worker_removal::Column::Error,
                sea_orm::sea_query::Expr::value(
                    (!report.success)
                        .then_some("The Agent could not complete this step. Check its journal."),
                ),
            )
            .filter(worker_removal::Column::Id.eq(removal.id))
            .exec(db)
            .await?;
        if report.success && stage == Stage::Forget {
            cluster_node::Entity::delete_by_id(removal.node_id)
                .exec(db)
                .await?;
        }
        return Ok(None);
    }
    Ok(Some(Job {
        id: removal.id,
        stage,
        name: removal.kubernetes_name,
        uid: removal.kubernetes_uid,
        allow_empty_dir: removal.allow_empty_dir,
    }))
}

pub(super) fn execute(address: Ipv4Addr, cluster: Uuid, server: bool, job: Job) -> Report {
    let result = match (server, job.stage) {
        (true, Stage::Drain | Stage::MaintenanceDrain) => drain(address, &job),
        (true, Stage::Cordon) => scheduling(address, &job, true),
        (true, Stage::Uncordon) => scheduling(address, &job, false),
        (true, Stage::Forget) => forget(address, &job),
        (false, Stage::Stop) => node::archive_worker(cluster, job.id),
        _ => Err(anyhow::anyhow!(
            "Worker removal is assigned to the wrong host"
        )),
    };
    if let Err(error) = &result {
        eprintln!(
            "Kubernetes worker removal failed at {}: {error:#}",
            job.stage.name()
        );
    }
    Report {
        id: job.id,
        stage: job.stage,
        success: result.is_ok(),
    }
}

fn kubernetes_node(address: Ipv4Addr, job: &Job) -> Result<Option<Value>> {
    ensure!(
        Uuid::parse_str(&job.uid).is_ok(),
        "Invalid Kubernetes node UID"
    );
    let output = kubernetes::kubectl(
        address,
        &["get", "node", &job.name, "-o", "json", "--ignore-not-found"],
    )
    .output()?;
    ensure!(output.status.success(), "Failed to get the Kubernetes node");
    if output.stdout.is_empty() {
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(&output.stdout)?;
    ensure!(
        value["metadata"]["uid"].as_str() == Some(job.uid.as_str()),
        "The Kubernetes node has been replaced"
    );
    Ok(Some(value))
}

fn scheduling(address: Ipv4Addr, job: &Job, unschedulable: bool) -> Result<()> {
    kubernetes_node(address, job)?.context("The Kubernetes node disappeared")?;
    let patch = json!([
        {"op": "test", "path": "/metadata/uid", "value": job.uid},
        {"op": "add", "path": "/spec/unschedulable", "value": unschedulable}
    ])
    .to_string();
    let output = kubernetes::kubectl(
        address,
        &["patch", "node", &job.name, "--type=json", "--patch", &patch],
    )
    .output()?;
    ensure!(
        output.status.success(),
        "Could not change Kubernetes node scheduling: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn drain(address: Ipv4Addr, job: &Job) -> Result<()> {
    let node =
        kubernetes_node(address, job)?.context("The Kubernetes node disappeared before drain")?;
    let hostname = node["metadata"]["labels"]["kubernetes.io/hostname"].as_str();
    let volumes = kubernetes::kubectl(address, &["get", "pv", "-o", "json"]).output()?;
    ensure!(
        volumes.status.success(),
        "Could not verify local persistent volumes"
    );
    let volumes: Value = serde_json::from_slice(&volumes.stdout)?;
    for volume in volumes["items"]
        .as_array()
        .context("Invalid persistent volume inventory")?
    {
        ensure!(
            !local_volume_depends_on(volume, hostname),
            "A local persistent volume may depend on this worker. Migrate its data before removal"
        );
    }
    let mut args = vec![
        "drain",
        &job.name,
        "--ignore-daemonsets",
        "--timeout=60s",
        "--request-timeout=65s",
    ];
    if job.allow_empty_dir {
        args.push("--delete-emptydir-data");
    }
    let output = kubernetes::kubectl(address, &args).output()?;
    ensure!(
        output.status.success(),
        "Drain did not complete: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn local_volume_depends_on(volume: &Value, hostname: Option<&str>) -> bool {
    if volume["spec"]["local"].is_null() && volume["spec"]["hostPath"].is_null() {
        return false;
    }
    let terms = volume["spec"]["nodeAffinity"]["required"]["nodeSelectorTerms"].as_array();
    terms.is_none_or(|terms| {
        terms.iter().any(|term| {
            let expressions = term["matchExpressions"].as_array();
            expressions.is_none_or(|expressions| {
                !expressions.iter().any(|expression| {
                    expression["key"] == "kubernetes.io/hostname"
                        && expression["operator"] == "In"
                        && expression["values"].as_array().is_some_and(|names| {
                            hostname.is_some_and(|hostname| {
                                names.iter().all(|name| name.as_str() != Some(hostname))
                            })
                        })
                })
            })
        })
    })
}

fn forget(address: Ipv4Addr, job: &Job) -> Result<()> {
    if kubernetes_node(address, job)?.is_none() {
        return Ok(());
    }
    let path = format!("--raw=/api/v1/nodes/{}", job.name);
    let mut child = kubernetes::kubectl(address, &["delete", &path, "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .context("Missing Kubernetes request stdin")?;
    stdin.write_all(&serde_json::to_vec(
        &json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":job.uid}}),
    )?)?;
    drop(stdin);
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success() || String::from_utf8_lossy(&output.stderr).contains("(NotFound)"),
        "Kubernetes rejected worker deletion"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_local_volumes_before_cordon_or_eviction() {
        let local = json!({"spec":{"local":{"path":"/data"},"nodeAffinity":{"required":{"nodeSelectorTerms":[
            {"matchExpressions":[{"key":"kubernetes.io/hostname","operator":"In","values":["worker"]}]}
        ]}}}});
        assert!(local_volume_depends_on(&local, Some("worker")));
        assert!(!local_volume_depends_on(&local, Some("controller")));
        assert!(local_volume_depends_on(
            &json!({"spec":{"hostPath":{"path":"/data"}}}),
            Some("worker")
        ));
        assert!(!local_volume_depends_on(
            &json!({"spec":{"nfs":{"server":"nfs.example"}}}),
            Some("worker")
        ));
    }
}
