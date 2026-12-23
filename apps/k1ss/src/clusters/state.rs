use std::net::Ipv4Addr;

use anyhow::Result;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    DbBackend, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, Statement, TransactionTrait,
    prelude::DateTimeUtc,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use super::distribution::VERSION;
use crate::{
    auth::{AuthError, normalize_name},
    database::entity::{cluster, cluster_node},
    network::address_for_slot,
};

#[derive(Debug, Error)]
pub(crate) enum CreateError {
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Database(#[from] sea_orm::DbErr),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    Conflict(&'static str),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Create {
    name: String,
    server_id: Uuid,
    worker_id: Option<Uuid>,
    #[serde(default)]
    dedicated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Overview {
    pub(crate) version: &'static str,
    pub(crate) provisioning_available: bool,
    pub(crate) clusters: Vec<Summary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    id: Uuid,
    name: String,
    version: String,
    pod_cidr: String,
    service_cidr: String,
    nodes: Vec<NodeSummary>,
    observed_at: Option<i64>,
    inventory_fresh: bool,
    inventory: Option<super::kubernetes::Snapshot>,
    namespace_operations: Vec<super::namespaces::Entry>,
    deletion_mode: Option<String>,
    worker_removals: Vec<super::retirement::Entry>,
    reservation: super::reservation::Status,
    builder: crate::builds::builder::View,
}

#[derive(Serialize, FromQueryResult)]
#[serde(rename_all = "camelCase")]
struct NodeSummary {
    id: Uuid,
    name: String,
    role: String,
    phase: String,
    ready: bool,
    error: Option<String>,
    deletion_state: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Job {
    pub(super) cluster: Uuid,
    pub(super) version: String,
    pub(super) address: Ipv4Addr,
    pub(super) server: Option<Ipv4Addr>,
    pub(super) pod_cidr: String,
    pub(super) service_cidr: String,
    pub(super) dedicated: bool,
    pub(super) token: Option<String>,
    pub(super) installed: bool,
    #[serde(default)]
    pub(super) operation: Option<super::namespaces::Job>,
    #[serde(default)]
    pub(super) export: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) observation: Option<crate::applications::observability::Job>,
    #[serde(default)]
    pub(super) retirement: Option<super::retirement::Job>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deletion: Option<super::deletion::Mode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deployment: Option<crate::applications::deployment::Job>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) reservations: Vec<(Ipv4Addr, bool)>,
    /// Whether each installed member carries the gateway label.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) gateways: Vec<(Ipv4Addr, bool)>,
    /// Filled in by the transport, so that nodes installed before the
    /// registry existed converge too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) registry: Option<crate::builds::registry_service::RegistryAccess>,
    /// Filled in by the transport for the server Agent of an installed cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) builder: Option<crate::builds::builder::Job>,
    /// Filled in by the transport for the server Agent of an installed cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) exposure: Option<crate::exposure::system::Job>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    pub(super) cluster: Uuid,
    pub(super) installed: bool,
    pub(super) token: Option<String>,
    #[serde(default)]
    pub(super) inventory: Option<super::kubernetes::Snapshot>,
    #[serde(default)]
    pub(super) operation: Option<super::namespaces::Report>,
    #[serde(default)]
    pub(super) exported: Option<super::access::ResultMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) observed: Option<crate::applications::observability::Report>,
    #[serde(default)]
    pub(super) retirement: Option<super::retirement::Report>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deleted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deployment: Option<crate::applications::deployment::Report>,
    pub(super) ready_addresses: Option<Vec<Ipv4Addr>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) builder: Option<crate::builds::builder::Observed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) exposure: Option<crate::exposure::system::Observed>,
    /// The route certificates, absent when they could not be listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) certificates: Option<Vec<crate::exposure::cert_manager::CertificateStatus>>,
}

/// The first message of every Agent connection. Unlike the other messages it
/// must keep parsing across releases: it accepts unknown fields, and any
/// field added later must be optional.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Hello {
    pub(super) version: String,
    pub(super) architecture: String,
    /// Opens a connection that only fetches the binary of this version: the
    /// controller answers [`Answer::Binary`] and its bytes, or `Proceed` when
    /// it has no such binary, then closes the connection. No Job follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) fetch: Option<String>,
    /// The last update the Agent could not complete, sent until it tries that
    /// version again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) failure: Option<Failure>,
}

impl Hello {
    pub(super) fn current() -> Self {
        Self {
            version: crate::version::VERSION.to_owned(),
            architecture: crate::version::architecture().to_owned(),
            fetch: None,
            failure: None,
        }
    }
}

/// An update an Agent could not complete, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Failure {
    pub(super) version: String,
    pub(super) reason: String,
}

/// The controller's reply to a `Hello`: go on with the Job exchange, or
/// replace the binary with the given release first. It follows the same
/// stability rule as `Hello`: no `deny_unknown_fields`, the existing tags and
/// fields never change, and any field added later must be optional. A variant
/// added later is only ever sent to an Agent whose `Hello` asked for it, so
/// that an older Agent never reads a tag it does not know.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub(super) enum Answer {
    Proceed,
    Update {
        version: String,
        sha256: String,
        size: u64,
    },
    /// Only in reply to a `Hello` with `fetch`: exactly `size` raw bytes of
    /// the binary follow this message, outside the message framing, then the
    /// controller closes the connection. `size` is at most
    /// [`crate::release::MAX_RELEASE_BYTES`].
    Binary {
        version: String,
        sha256: String,
        size: u64,
    },
}

#[derive(FromQueryResult)]
struct Assignment {
    node_id: Uuid,
    cluster_id: Uuid,
    version: String,
    network_slot: i32,
    phase: String,
    server_slot: u16,
    server_token: Option<String>,
    deletion_mode: Option<String>,
    deletion_state: Option<String>,
    dedicated: bool,
}

fn ranges(slot: i32) -> (String, String) {
    (
        format!("172.{}.0.0/16", 16 + 2 * slot),
        format!("172.{}.0.0/16", 17 + 2 * slot),
    )
}

pub(crate) async fn create(
    transaction: &DatabaseTransaction,
    request: Create,
) -> Result<Uuid, CreateError> {
    let name = normalize_name(&request.name)?;
    if request.worker_id == Some(request.server_id)
        || request.dedicated && request.worker_id.is_none()
    {
        return Err(CreateError::Invalid(
            "Select a different worker for a dedicated server",
        ));
    }
    let mut slots = Vec::new();
    for node in [Some(request.server_id), request.worker_id]
        .into_iter()
        .flatten()
    {
        slots.push(available_slot(transaction, node).await?);
    }
    if slots.len() == 2 && !slots.contains(&1) {
        return Err(CreateError::Invalid(
            "The current WireGuard topology requires the Controller in a two-node cluster",
        ));
    }

    let existing = cluster::Entity::find().all(transaction).await?;
    if existing.iter().any(|cluster| cluster.name == name) {
        return Err(CreateError::Conflict("A cluster already uses this name"));
    }
    let slot = (0..8)
        .find(|slot| existing.iter().all(|cluster| cluster.network_slot != *slot))
        .ok_or(CreateError::Conflict(
            "No cluster network ranges are available",
        ))?;
    let id = Uuid::new_v4();
    cluster::Entity::insert(cluster::ActiveModel {
        id: Set(id),
        name: Set(name),
        network_slot: Set(slot),
        version: Set(VERSION.to_owned()),
        observed_at: Set(None),
        inventory: Set(None),
        deletion_mode: Set(None),
        created_at: Set(DateTimeUtc::from(std::time::SystemTime::now())),
    })
    .exec(transaction)
    .await?;
    for (node_id, role) in [
        (Some(request.server_id), "server"),
        (request.worker_id, "worker"),
    ] {
        if let Some(node_id) = node_id {
            cluster_node::Entity::insert(cluster_node::ActiveModel {
                node_id: Set(node_id),
                cluster_id: Set(id),
                role: Set(role.to_owned()),
                phase: Set("queued".to_owned()),
                ready: Set(false),
                dedicated: Set(role == "server" && request.dedicated),
                ..Default::default()
            })
            .exec(transaction)
            .await?;
        }
    }
    Ok(id)
}

async fn available_slot(transaction: &DatabaseTransaction, node: Uuid) -> Result<u16, CreateError> {
    let row = transaction.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT address_slot FROM node_network JOIN nodes ON nodes.id = node_id WHERE node_id = ? AND revoked_at IS NULL",
        [node.into()],
    )).await?.ok_or(CreateError::Invalid("Select enrolled machines with WireGuard access"))?;
    if cluster_node::Entity::find_by_id(node)
        .one(transaction)
        .await?
        .is_some()
    {
        return Err(CreateError::Conflict(
            "A selected machine already belongs to a cluster",
        ));
    }
    Ok(row.try_get_by_index(0)?)
}

pub(crate) async fn add_worker(
    transaction: &DatabaseTransaction,
    id: Uuid,
    node: Uuid,
) -> Result<(), CreateError> {
    super::deletion::active(transaction, id).await?;
    let node_slot = available_slot(transaction, node).await?;
    let server = transaction
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT node_network.address_slot FROM cluster_nodes
         JOIN node_network ON node_network.node_id = cluster_nodes.node_id
         JOIN nodes ON nodes.id = cluster_nodes.node_id
         WHERE cluster_id = ? AND role = 'server' AND phase = 'installed' AND revoked_at IS NULL",
            [id.into()],
        ))
        .await?
        .ok_or(CreateError::Conflict(
            "The cluster must have an installed server",
        ))?;
    let server_slot: u16 = server.try_get_by_index(0)?;
    if server_slot != 1 && node_slot != 1 {
        return Err(CreateError::Invalid(
            "The current WireGuard topology requires the Controller in a two-node cluster",
        ));
    }
    if cluster_node::Entity::find()
        .filter(cluster_node::Column::ClusterId.eq(id))
        .filter(cluster_node::Column::Role.eq("worker"))
        .one(transaction)
        .await?
        .is_some()
    {
        return Err(CreateError::Conflict(
            "The current WireGuard topology supports one worker per cluster",
        ));
    }
    cluster_node::Entity::insert(cluster_node::ActiveModel {
        node_id: Set(node),
        cluster_id: Set(id),
        role: Set("worker".to_owned()),
        phase: Set("queued".to_owned()),
        ready: Set(false),
        dedicated: Set(false),
        ..Default::default()
    })
    .exec(transaction)
    .await?;
    Ok(())
}

pub(crate) async fn overview(
    database: &DatabaseConnection,
    provisioning_available: bool,
    builders: Option<&crate::builds::builder::Builders>,
) -> Result<Overview> {
    let transaction = database.begin().await?;
    let mut clusters = Vec::new();
    for cluster in cluster::Entity::find()
        .order_by_asc(cluster::Column::Name)
        .all(&transaction)
        .await?
    {
        let nodes = NodeSummary::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT nodes.id, nodes.name, cluster_nodes.role, phase, ready AND revoked_at IS NULL AND COALESCE(clusters.observed_at >= unixepoch() - 30, 0) AS ready, error, cluster_nodes.deletion_state
             FROM cluster_nodes JOIN nodes ON nodes.id = cluster_nodes.node_id
             JOIN clusters ON clusters.id = cluster_nodes.cluster_id WHERE cluster_id = ? ORDER BY role",
            [cluster.id.into()],
        )).all(&transaction).await?;
        let (pod_cidr, service_cidr) = ranges(cluster.network_slot);
        clusters.push(Summary {
            id: cluster.id,
            name: cluster.name,
            version: cluster.version,
            pod_cidr,
            service_cidr,
            nodes,
            observed_at: cluster.observed_at,
            deletion_mode: cluster.deletion_mode,
            inventory_fresh: cluster.observed_at.is_some_and(|time| {
                time >= DateTimeUtc::from(std::time::SystemTime::now()).timestamp() - 30
            }),

            namespace_operations: super::namespaces::list(&transaction, cluster.id).await?,
            worker_removals: super::retirement::list(&transaction, cluster.id).await?,
            reservation: super::reservation::status(
                &super::reservation::load(&transaction, cluster.id).await?,
            ),
            builder: builders.map_or_else(crate::builds::builder::View::pending, |builders| {
                builders.view(cluster.id)
            }),
            inventory: cluster
                .inventory
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
        });
    }
    transaction.commit().await?;
    Ok(Overview {
        version: VERSION,
        provisioning_available,
        clusters,
    })
}

pub(crate) async fn retry(
    transaction: &DatabaseTransaction,
    id: Uuid,
) -> Result<bool, sea_orm::DbErr> {
    let result = cluster_node::Entity::update_many()
        .col_expr(
            cluster_node::Column::Phase,
            sea_orm::sea_query::Expr::value("queued"),
        )
        .col_expr(
            cluster_node::Column::Error,
            sea_orm::sea_query::Expr::value(Option::<String>::None),
        )
        .filter(cluster_node::Column::ClusterId.eq(id))
        .filter(cluster_node::Column::Phase.eq("failed"))
        .exec(transaction)
        .await?;
    Ok(result.rows_affected > 0)
}

pub(super) async fn poll(
    database: &DatabaseConnection,
    slot: u16,
    report: Option<Report>,
) -> Result<Option<Job>> {
    let transaction = crate::database::begin_write(database).await?;
    let row = Assignment::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT current.node_id, current.cluster_id, clusters.version, clusters.network_slot, current.phase,
                clusters.deletion_mode, current.deletion_state,
                server_network.address_slot AS server_slot, server.agent_token AS server_token, current.dedicated
         FROM node_network
         JOIN nodes ON nodes.id = node_network.node_id
         JOIN cluster_nodes current ON current.node_id = nodes.id
         JOIN clusters ON clusters.id = current.cluster_id
         JOIN cluster_nodes server ON server.cluster_id = clusters.id AND server.role = 'server'
         JOIN node_network server_network ON server_network.node_id = server.node_id
         WHERE node_network.address_slot = ? AND nodes.revoked_at IS NULL",
        [slot.into()],
    )).one(&transaction).await?;
    let Some(row) = row else { return Ok(None) };
    let is_server = slot == row.server_slot;
    if let Some(mode) = row
        .deletion_mode
        .as_deref()
        .and_then(super::deletion::Mode::from_db)
    {
        let eligible = super::deletion::reconcile(
            &transaction,
            row.cluster_id,
            row.node_id,
            is_server,
            row.deletion_state.as_deref(),
            report
                .filter(|item| item.cluster == row.cluster_id)
                .and_then(|item| item.deleted),
        )
        .await?;
        transaction.commit().await?;
        return Ok(eligible.then(|| Job {
            cluster: row.cluster_id,
            version: row.version,
            address: address_for_slot(slot),
            server: (!is_server).then(|| address_for_slot(row.server_slot)),
            pod_cidr: String::new(),
            service_cidr: String::new(),
            dedicated: false,
            token: None,
            installed: true,
            operation: None,
            export: None,
            observation: None,
            retirement: None,
            deletion: Some(mode),
            deployment: None,
            reservations: Vec::new(),
            gateways: Vec::new(),
            registry: None,
            builder: None,
            exposure: None,
        }));
    }
    let mut phase = row.phase.as_str();
    let mut operation_report = None;
    let mut deployment_report = None;
    let mut retirement_report = None;
    if let Some(report) = report.filter(|report| {
        report.cluster == row.cluster_id && matches!(phase, "provisioning" | "installed")
    }) {
        if report.installed {
            phase = "installed";
            operation_report = report.operation;
            deployment_report = report.deployment;
            retirement_report = report.retirement;
            transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE cluster_nodes SET phase = 'installed', error = NULL,
                 agent_token = COALESCE(?, agent_token) WHERE node_id = ?",
                    [
                        report
                            .token
                            .filter(|token| is_server && valid_token(token))
                            .into(),
                        row.node_id.into(),
                    ],
                ))
                .await?;
            if is_server && let Some(inventory) = report.inventory {
                transaction
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "UPDATE clusters SET inventory = ? WHERE id = ?",
                        [
                            serde_json::to_string(&inventory)?.into(),
                            row.cluster_id.into(),
                        ],
                    ))
                    .await?;
            }
            if is_server && let Some(certificates) = report.certificates {
                transaction
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "UPDATE clusters SET certificates = ? WHERE id = ?",
                        [
                            serde_json::to_string(&certificates)?.into(),
                            row.cluster_id.into(),
                        ],
                    ))
                    .await?;
            }
            if is_server && let Some(addresses) = report.ready_addresses {
                transaction
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "UPDATE clusters SET observed_at = unixepoch() WHERE id = ?",
                        [row.cluster_id.into()],
                    ))
                    .await?;
                let ready_slots = addresses
                    .into_iter()
                    .filter_map(address_slot)
                    .collect::<Vec<_>>();
                let nodes = transaction.query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT cluster_nodes.node_id, node_network.address_slot, nodes.revoked_at IS NULL
                     FROM cluster_nodes JOIN node_network ON node_network.node_id = cluster_nodes.node_id
                     JOIN nodes ON nodes.id = cluster_nodes.node_id WHERE cluster_id = ?",
                    [row.cluster_id.into()],
                )).await?;
                for node in nodes {
                    let id = node.try_get_by_index::<Uuid>(0)?;
                    let slot = node.try_get_by_index::<u16>(1)?;
                    let active = node.try_get_by_index::<bool>(2)?;
                    transaction
                        .execute_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "UPDATE cluster_nodes SET ready = ? WHERE node_id = ?",
                            [(active && ready_slots.contains(&slot)).into(), id.into()],
                        ))
                        .await?;
                }
            }
        } else {
            phase = "failed";
            transaction.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE cluster_nodes SET phase = 'failed', ready = 0, error = 'Provisioning failed. Check the Agent journal and retry.' WHERE node_id = ?",
                [row.node_id.into()],
            )).await?;
        }
    }
    if phase == "failed" || (!is_server && row.server_token.is_none()) {
        transaction.commit().await?;
        return Ok(None);
    }
    if phase == "queued" {
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE cluster_nodes SET phase = 'provisioning' WHERE node_id = ?",
                [row.node_id.into()],
            ))
            .await?;
    }
    let operation = if is_server && phase == "installed" {
        super::namespaces::pending(&transaction, row.cluster_id, operation_report).await?
    } else {
        None
    };
    let deployment = if is_server && phase == "installed" {
        crate::applications::deployment::poll(&transaction, row.cluster_id, deployment_report)
            .await?
    } else {
        None
    };
    let (reservations, gateways) = if is_server && phase == "installed" {
        let members = super::reservation::load(&transaction, row.cluster_id).await?;
        (
            super::reservation::plan(&members),
            super::reservation::gateways(&members),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let retirement = super::retirement::reconcile(
        &transaction,
        row.cluster_id,
        row.node_id,
        is_server,
        retirement_report,
    )
    .await?;
    transaction.commit().await?;
    let (pod_cidr, service_cidr) = ranges(row.network_slot);
    Ok(Some(Job {
        cluster: row.cluster_id,
        version: row.version,
        address: address_for_slot(slot),
        server: (!is_server).then(|| address_for_slot(row.server_slot)),
        pod_cidr,
        service_cidr,
        dedicated: row.dedicated,
        token: if is_server { None } else { row.server_token },
        installed: phase == "installed",
        operation,
        export: None,
        observation: None,
        retirement,
        deletion: None,
        deployment,
        reservations,
        gateways,
        registry: None,
        builder: None,
        exposure: None,
    }))
}

pub(super) fn address_slot(address: Ipv4Addr) -> Option<u16> {
    let [a, b, high, low] = address.octets();
    let slot = u16::from_be_bytes([high, low]);
    ((a, b) == (10, 77) && (1..=65534).contains(&slot)).then_some(slot)
}

fn valid_token(token: &str) -> bool {
    token.starts_with("K10")
        && token.split_once("::").is_some()
        && token.len() <= 512
        && !token.chars().any(char::is_whitespace)
}

pub(crate) async fn can_export(
    database: &DatabaseConnection,
    id: Uuid,
) -> Result<bool, sea_orm::DbErr> {
    let result = database
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT EXISTS(SELECT 1 FROM clusters WHERE id = ? AND deletion_mode IS NULL AND observed_at >= unixepoch() - 30
            AND json_extract(inventory, '$.apiReady') = 1)",
            [id.into()],
        ))
        .await?;
    result
        .map(|row| row.try_get_by_index(0))
        .transpose()
        .map(|value| value.unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clusters::deletion;
    use crate::database::entity::{node, site};

    #[test]
    fn job_without_registry_still_parses() -> Result<()> {
        let job: Job = serde_json::from_str(
            r#"{"cluster":"7f1d3c2a-4b5e-4c6d-8e9f-0a1b2c3d4e5f","version":"v1.35.11+k3s1",
                "address":"10.77.0.2","server":"10.77.0.1","pod_cidr":"10.42.0.0/16",
                "service_cidr":"10.43.0.0/16","dedicated":false,"token":null,"installed":false}"#,
        )?;
        assert!(job.registry.is_none());
        assert!(!serde_json::to_string(&job)?.contains("registry"));
        Ok(())
    }

    #[tokio::test]
    async fn reservations_and_agent_progress_survive_reopening_the_database() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("k1ss.db");
        let database = crate::database::open(&path).await?;
        let site = site::Entity::find()
            .one(&database)
            .await?
            .expect("default site");
        let now = DateTimeUtc::UNIX_EPOCH;
        let mut ids = Vec::new();
        for slot in 1u16..=3 {
            let id = Uuid::new_v4();
            ids.push(id);
            node::Entity::insert(node::ActiveModel {
                id: Set(id),
                site_id: Set(site.id),
                name: Set(format!("Machine {slot}")),
                hostname: Set(format!("host{slot}")),
                status: Set(node::NodeStatus::Pending),
                created_at: Set(now),
                updated_at: Set(now),
                revoked_at: Set(None),
                ..Default::default()
            })
            .exec(&database)
            .await?;
            database
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO node_network (node_id, public_key, address_slot) VALUES (?, ?, ?)",
                    [id.into(), vec![slot as u8; 32].into(), slot.into()],
                ))
                .await?;
        }
        let (server, worker, spare) = (ids[0], ids[1], ids[2]);
        let transaction = database.begin().await?;
        let primary = create(
            &transaction,
            Create {
                name: "Primary".to_owned(),
                server_id: server,
                worker_id: None,
                dedicated: false,
            },
        )
        .await?;
        transaction.commit().await?;
        let transaction = database.begin().await?;
        assert!(matches!(
            create(
                &transaction,
                Create {
                    name: "Duplicate".to_owned(),
                    server_id: server,
                    worker_id: None,
                    dedicated: false,
                }
            )
            .await,
            Err(CreateError::Conflict(_))
        ));
        transaction.rollback().await?;

        assert!(poll(&database, 2, None).await?.is_none());
        assert_eq!(
            poll(&database, 1, None).await?.expect("server job").cluster,
            primary
        );
        poll(
            &database,
            1,
            Some(Report {
                cluster: primary,
                installed: true,
                token: Some("K10ca::agent:test".to_owned()),
                inventory: None,
                operation: None,
                exported: None,
                observed: None,
                retirement: None,
                deleted: None,
                deployment: None,
                builder: None,
                exposure: None,
                certificates: None,
                ready_addresses: Some(vec![address_for_slot(1)]),
            }),
        )
        .await?;
        let transaction = database.begin().await?;
        add_worker(&transaction, primary, worker).await?;
        assert!(matches!(
            add_worker(&transaction, primary, spare).await,
            Err(CreateError::Conflict(_))
        ));
        transaction.commit().await?;
        let job = poll(&database, 2, None).await?.expect("worker job");
        assert_eq!(job.token.as_deref(), Some("K10ca::agent:test"));
        poll(
            &database,
            2,
            Some(Report {
                cluster: primary,
                installed: false,
                token: None,
                inventory: None,
                operation: None,
                exported: None,
                observed: None,
                retirement: None,
                deleted: None,
                deployment: None,
                builder: None,
                exposure: None,
                certificates: None,
                ready_addresses: None,
            }),
        )
        .await?;
        assert!(poll(&database, 2, None).await?.is_none());
        let transaction = database.begin().await?;
        assert!(retry(&transaction, primary).await?);
        transaction.commit().await?;
        let transaction = database.begin().await?;
        let secondary = create(
            &transaction,
            Create {
                name: "Secondary".to_owned(),
                server_id: spare,
                worker_id: None,
                dedicated: false,
            },
        )
        .await?;
        transaction.commit().await?;
        database.close().await?;

        let database = crate::database::open(&path).await?;
        assert_eq!(
            poll(&database, 2, None)
                .await?
                .expect("retried worker")
                .cluster,
            primary
        );
        assert_eq!(
            poll(&database, 3, None)
                .await?
                .expect("unrelated server")
                .cluster,
            secondary
        );
        let inventory = overview(&database, true, None).await?;
        assert_eq!(inventory.clusters.len(), 2);
        assert_ne!(
            inventory.clusters[0].pod_cidr,
            inventory.clusters[1].pod_cidr
        );
        assert_eq!(inventory.clusters[0].nodes[0].role, "server");
        assert!(inventory.clusters[0].nodes[0].ready);

        let report = |installed, deleted| Report {
            cluster: primary,
            installed,
            token: None,
            ready_addresses: None,
            inventory: None,
            operation: None,
            exported: None,
            observed: None,
            retirement: None,
            deleted,
            deployment: None,
            builder: None,
            exposure: None,
            certificates: None,
        };
        poll(&database, 2, Some(report(true, None))).await?;
        let transaction = database.begin().await?;
        assert!(
            deletion::enqueue(&transaction, primary, "Wrong", deletion::Mode::Destroy)
                .await
                .is_err()
        );
        deletion::enqueue(&transaction, primary, "Primary", deletion::Mode::Preserve).await?;
        assert!(
            deletion::enqueue(&transaction, primary, "Primary", deletion::Mode::Destroy)
                .await
                .is_err()
        );
        transaction.commit().await?;
        assert!(poll(&database, 1, None).await?.is_none());
        assert!(
            poll(&database, 2, None)
                .await?
                .is_some_and(|job| job.deletion == Some(deletion::Mode::Preserve))
        );
        poll(&database, 2, Some(report(true, Some(false)))).await?;
        assert!(poll(&database, 2, None).await?.is_none());
        assert!(poll(&database, 1, None).await?.is_none());
        database.close().await?;

        let database = crate::database::open(&path).await?;
        let transaction = database.begin().await?;
        deletion::enqueue(&transaction, primary, "Primary", deletion::Mode::Preserve).await?;
        transaction.commit().await?;
        assert!(
            poll(&database, 2, None)
                .await?
                .is_some_and(|job| job.deletion.is_some())
        );
        poll(&database, 2, Some(report(true, Some(true)))).await?;
        assert!(
            poll(&database, 1, None)
                .await?
                .is_some_and(|job| job.deletion.is_some())
        );
        poll(&database, 1, Some(report(true, Some(true)))).await?;
        assert!(
            cluster::Entity::find_by_id(primary)
                .one(&database)
                .await?
                .is_none()
        );
        assert!(
            cluster::Entity::find_by_id(secondary)
                .one(&database)
                .await?
                .is_some()
        );
        for id in [server, worker] {
            assert!(node::Entity::find_by_id(id).one(&database).await?.is_some());
            assert!(
                cluster_node::Entity::find_by_id(id)
                    .one(&database)
                    .await?
                    .is_none()
            );
        }
        database.close().await?;
        Ok(())
    }

    #[tokio::test]
    async fn server_job_carries_reservations_and_workers_do_not() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let controller =
            crate::clusters::reservation::tests::machine(&database, 1, &["controller"]).await?;
        let worker = crate::clusters::reservation::tests::machine(&database, 2, &[]).await?;
        let transaction = database.begin().await?;
        let cluster = create(
            &transaction,
            Create {
                name: "Primary".to_owned(),
                server_id: controller,
                worker_id: Some(worker),
                dedicated: false,
            },
        )
        .await?;
        transaction.commit().await?;
        let report = || Report {
            cluster,
            installed: true,
            token: Some("K10ca::agent:test".to_owned()),
            inventory: None,
            operation: None,
            exported: None,
            observed: None,
            retirement: None,
            deleted: None,
            deployment: None,
            builder: None,
            exposure: None,
            certificates: None,
            ready_addresses: None,
        };

        let job = poll(&database, 1, None).await?.expect("server job");
        assert!(job.reservations.is_empty());
        // Not installed yet: the gateway list is not computed, and the Agent
        // reads `installed` to leave the live labels alone.
        assert!(!job.installed && job.gateways.is_empty());
        let job = poll(&database, 1, Some(report()))
            .await?
            .expect("server job");
        assert_eq!(job.reservations, vec![(address_for_slot(1), false)]);
        let job = poll(&database, 2, None).await?.expect("worker job");
        assert!(job.reservations.is_empty());
        let job = poll(&database, 2, Some(report()))
            .await?
            .expect("worker job");
        assert!(job.reservations.is_empty());
        let job = poll(&database, 1, Some(report()))
            .await?
            .expect("server job");
        assert_eq!(
            job.reservations,
            vec![(address_for_slot(1), true), (address_for_slot(2), false)]
        );
        let json = serde_json::to_value(&overview(&database, true, None).await?)?;
        assert_eq!(
            json["clusters"][0]["reservation"],
            serde_json::json!({ "active": true, "reason": null })
        );
        assert_eq!(
            json["clusters"][0]["builder"],
            serde_json::json!({ "phase": "pending", "node": null })
        );

        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO node_roles (node_id, role) VALUES (?, 'gateway')",
                [worker.into()],
            ))
            .await?;
        let job = poll(&database, 1, Some(report()))
            .await?
            .expect("server job");
        assert_eq!(
            job.reservations,
            vec![(address_for_slot(1), false), (address_for_slot(2), false)]
        );
        // The gateway is labelled even though nothing is reserved.
        assert_eq!(
            job.gateways,
            vec![(address_for_slot(1), false), (address_for_slot(2), true)]
        );
        let json = serde_json::to_value(&overview(&database, true, None).await?)?;
        assert_eq!(
            json["clusters"][0]["reservation"],
            serde_json::json!({ "active": false, "reason": "noWorker" })
        );
        let job = poll(&database, 2, Some(report()))
            .await?
            .expect("worker job");
        assert!(job.reservations.is_empty() && job.gateways.is_empty());
        assert!(!serde_json::to_string(&job)?.contains("reservations"));
        assert!(!serde_json::to_string(&job)?.contains("gateways"));
        database.close().await?;
        Ok(())
    }
}
