use std::{
    io::Write,
    net::Ipv4Addr,
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    kubernetes::{self, Snapshot},
    state::CreateError,
};
use crate::database::entity::{cluster, namespace_operation as operation};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    name: String,
    uid: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Job {
    id: Uuid,
    name: String,
    target_uid: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Report {
    id: Uuid,
    success: bool,
}

#[derive(Serialize)]
pub(crate) struct Entry {
    id: Uuid,
    name: String,
    action: &'static str,
    phase: String,
}

pub(crate) async fn enqueue(
    db: &impl ConnectionTrait,
    id: Uuid,
    request: Request,
) -> Result<(), CreateError> {
    super::deletion::active(db, id).await?;
    if !valid_name(&request.name) {
        return Err(CreateError::Invalid(
            "Use a namespace name with up to 63 lowercase letters, digits or hyphens, not default and not starting with kube- or k1ss-",
        ));
    }
    use crate::database::entity::application_environment;
    if application_environment::Entity::find()
        .filter(application_environment::Column::ClusterId.eq(id))
        .filter(application_environment::Column::Namespace.eq(&request.name))
        .one(db)
        .await?
        .is_some()
    {
        return Err(CreateError::Conflict(
            "This namespace is reserved for an application environment",
        ));
    }
    let cluster = cluster::Entity::find_by_id(id)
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
    let namespaces = snapshot
        .namespaces
        .ok_or(CreateError::Conflict("Namespace inventory is unavailable"))?;
    let existing = namespaces
        .iter()
        .find(|namespace| namespace.name == request.name);
    match (&request.uid, existing) {
        (None, Some(_)) => return Err(CreateError::Conflict("Namespace already exists")),
        (Some(uid), Some(namespace)) if *uid == namespace.uid => {}
        (Some(_), _) => {
            return Err(CreateError::Conflict(
                "Namespace has changed. Refresh and try again",
            ));
        }
        (None, None) => {}
    }
    operation::Entity::insert(operation::ActiveModel {
        id: Set(Uuid::new_v4()),
        cluster_id: Set(id),
        name: Set(request.name),
        target_uid: Set(request.uid),
        phase: Set("pending".to_owned()),
        created_at: Set(now),
    })
    .exec(db)
    .await
    .map_err(|error| {
        if matches!(
            error.sql_err(),
            Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
        ) {
            CreateError::Conflict("There is already an operation for this namespace")
        } else {
            error.into()
        }
    })?;
    Ok(())
}

pub(super) async fn list(
    db: &impl ConnectionTrait,
    id: Uuid,
) -> Result<Vec<Entry>, sea_orm::DbErr> {
    Ok(operation::Entity::find()
        .filter(operation::Column::ClusterId.eq(id))
        .order_by_desc(operation::Column::CreatedAt)
        .limit(10)
        .all(db)
        .await?
        .into_iter()
        .map(|item| Entry {
            id: item.id,
            name: item.name,
            action: if item.target_uid.is_some() {
                "delete"
            } else {
                "create"
            },
            phase: item.phase,
        })
        .collect())
}

pub(super) async fn pending(
    db: &impl ConnectionTrait,
    id: Uuid,
    report: Option<Report>,
) -> Result<Option<Job>, sea_orm::DbErr> {
    if let Some(report) = report {
        operation::Entity::update_many()
            .col_expr(
                operation::Column::Phase,
                sea_orm::sea_query::Expr::value(if report.success {
                    "succeeded"
                } else {
                    "failed"
                }),
            )
            .filter(operation::Column::ClusterId.eq(id))
            .filter(operation::Column::Id.eq(report.id))
            .filter(operation::Column::Phase.eq("pending"))
            .exec(db)
            .await?;
    }
    Ok(operation::Entity::find()
        .filter(operation::Column::ClusterId.eq(id))
        .filter(operation::Column::Phase.eq("pending"))
        .order_by_asc(operation::Column::CreatedAt)
        .order_by_asc(operation::Column::Id)
        .one(db)
        .await?
        .map(|item| Job {
            id: item.id,
            name: item.name,
            target_uid: item.target_uid,
        }))
}

pub(super) fn execute(address: Ipv4Addr, job: Job) -> Report {
    let result = if valid_name(&job.name) {
        apply(address, &job)
    } else {
        Err(anyhow::anyhow!("Invalid namespace name"))
    };
    if let Err(error) = &result {
        eprintln!("Kubernetes namespace operation failed: {error:#}");
    }
    Report {
        id: job.id,
        success: result.is_ok(),
    }
}

fn apply(address: Ipv4Addr, job: &Job) -> Result<()> {
    let Some(uid) = &job.target_uid else {
        let result = kubernetes::kubectl(address, &["create", "namespace", &job.name]).output()?;
        ensure!(
            result.status.success()
                || String::from_utf8_lossy(&result.stderr).contains("(AlreadyExists)"),
            "Kubernetes rejected namespace creation"
        );
        return Ok(());
    };

    let path = format!("--raw=/api/v1/namespaces/{}", job.name);
    let mut child = kubernetes::kubectl(address, &["delete", &path, "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .context("Missing Kubernetes request stdin")?;
    let body =
        serde_json::json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":uid}});
    input.write_all(&serde_json::to_vec(&body)?)?;
    drop(input);
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success() || String::from_utf8_lossy(&output.stderr).contains("(NotFound)"),
        "Kubernetes rejected namespace deletion"
    );
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name != "default"
        && !name.starts_with("kube-")
        && !name.starts_with("k1ss-")
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_and_system_namespaces_are_refused() {
        for name in [
            "k1ss-system",
            "k1ss-apps",
            "kube-system",
            "default",
            "",
            "-web",
            "Web",
        ] {
            assert!(!valid_name(name), "{name}");
        }
        for name in ["marnegrise", "k1ss", "brumelonde-k1ss-staging"] {
            assert!(valid_name(name), "{name}");
        }
    }
}
