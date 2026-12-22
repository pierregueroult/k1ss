//! The public entries of a cluster and the DNS records a domain needs.

use std::net::IpAddr;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement};
use serde::Serialize;
use uuid::Uuid;

use super::dns::Addresses;
use crate::network::public::effective_address;

/// A fleet holds at most this many domains.
pub(crate) const MAX_DOMAINS: u64 = 64;

/// The name whose records prove that a domain points at the cluster: the
/// wildcard record of the domain covers it.
pub(crate) fn check_name(domain: &str) -> String {
    format!("k1ss-check.{domain}")
}

#[derive(FromQueryResult)]
struct GatewayRow {
    observed_ipv4: Option<String>,
    observed_ipv6: Option<String>,
    ipv4_override: Option<String>,
    ipv6_override: Option<String>,
}

/// The public addresses, override first, of the machines of the cluster that
/// hold the gateway role and are not revoked.
pub(crate) async fn expected_addresses(
    database: &impl ConnectionTrait,
    cluster_id: Uuid,
) -> Result<Addresses, DbErr> {
    let rows = database
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT nodes.observed_ipv4, nodes.observed_ipv6, nodes.ipv4_override, nodes.ipv6_override
             FROM cluster_nodes
             JOIN nodes ON nodes.id = cluster_nodes.node_id
             JOIN node_roles ON node_roles.node_id = nodes.id AND node_roles.role = 'gateway'
             WHERE cluster_nodes.cluster_id = ? AND nodes.revoked_at IS NULL",
            [cluster_id.into()],
        ))
        .await?;
    let mut addresses = Addresses::default();
    for row in rows {
        let row = GatewayRow::from_query_result(&row, "")?;
        if let Some((ip, _)) = effective_address(row.observed_ipv4, row.ipv4_override) {
            addresses.ipv4.insert(ip);
        }
        if let Some((ip, _)) = effective_address(row.observed_ipv6, row.ipv6_override) {
            addresses.ipv6.insert(ip);
        }
    }
    Ok(addresses)
}

/// Only A records are asked for: K3s maps `hostPort` for IPv4 only, so an
/// AAAA record toward a gateway would send IPv6 clients to whatever listens on
/// the host itself (the controller on its own machine) instead of Traefik.
/// The DNS check still accepts AAAA records that point at a gateway.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) enum RecordKind {
    A,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct DnsRecord {
    pub(crate) name: String,
    pub(crate) kind: RecordKind,
    pub(crate) value: IpAddr,
    pub(crate) optional: bool,
}

/// The records to publish: `*.<domain>` toward every IPv4 public entry, then
/// the same records for the bare domain, optional. No IPv4 public entry means
/// no record.
pub(crate) fn instructions(name: &str, addresses: &Addresses) -> Vec<DnsRecord> {
    let wildcard = format!("*.{name}");
    let records = |owner: &str, optional: bool| {
        addresses
            .ipv4
            .iter()
            .map(|ip| DnsRecord {
                name: owner.to_owned(),
                kind: RecordKind::A,
                value: IpAddr::V4(*ip),
                optional,
            })
            .collect::<Vec<_>>()
    };
    let mut all = records(&wildcard, false);
    all.extend(records(name, true));
    all
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::database;

    pub(crate) async fn insert_cluster(database: &impl ConnectionTrait) -> Result<Uuid, DbErr> {
        let id = Uuid::new_v4();
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO clusters (id, name, network_slot, version, created_at)
                 VALUES (?, ?, (SELECT count(*) FROM clusters), 'v1.35.11+k3s1', CURRENT_TIMESTAMP)",
                [id.into(), format!("cluster-{}", id.simple()).into()],
            ))
            .await?;
        Ok(id)
    }

    /// Adds a machine to `cluster`, with the gateway role when `gateway`.
    pub(crate) async fn insert_node(
        database: &impl ConnectionTrait,
        cluster: Uuid,
        gateway: bool,
        observed: Option<&str>,
        overridden: Option<&str>,
    ) -> Result<Uuid, DbErr> {
        let id = Uuid::new_v4();
        let (observed_ipv4, observed_ipv6) = split(observed);
        let (ipv4_override, ipv6_override) = split(overridden);
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO nodes (id, site_id, name, hostname, status, created_at, updated_at,
                    observed_ipv4, observed_ipv6, ipv4_override, ipv6_override)
                 SELECT ?, id, ?, 'edge', 'online', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?, ?, ?, ?
                 FROM sites",
                [
                    id.into(),
                    format!("node-{}", id.simple()).into(),
                    observed_ipv4.into(),
                    observed_ipv6.into(),
                    ipv4_override.into(),
                    ipv6_override.into(),
                ],
            ))
            .await?;
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO cluster_nodes (node_id, cluster_id, role, phase, ready)
                 VALUES (?, ?, 'worker', 'installed', 1)",
                [id.into(), cluster.into()],
            ))
            .await?;
        if gateway {
            database
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO node_roles (node_id, role) VALUES (?, 'gateway')",
                    [id.into()],
                ))
                .await?;
        }
        Ok(id)
    }

    fn split(address: Option<&str>) -> (Option<String>, Option<String>) {
        match address {
            Some(address) if address.contains(':') => (None, Some(address.to_owned())),
            Some(address) => (Some(address.to_owned()), None),
            None => (None, None),
        }
    }

    #[tokio::test]
    async fn expected_addresses_keep_the_live_gateways_and_prefer_the_override()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let database = database::open(&directory.path().join("k1ss.db")).await?;
        let cluster = insert_cluster(&database).await?;
        let other = insert_cluster(&database).await?;
        assert_eq!(
            expected_addresses(&database, cluster).await?,
            Addresses::default()
        );

        insert_node(&database, cluster, true, Some("203.0.113.10"), None).await?;
        insert_node(
            &database,
            cluster,
            true,
            Some("203.0.113.11"),
            Some("203.0.113.12"),
        )
        .await?;
        insert_node(&database, cluster, true, Some("2001:db8::1"), None).await?;
        insert_node(&database, cluster, false, Some("203.0.113.20"), None).await?;
        insert_node(&database, other, true, Some("203.0.113.30"), None).await?;
        let revoked = insert_node(&database, cluster, true, Some("203.0.113.40"), None).await?;
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE nodes SET revoked_at = CURRENT_TIMESTAMP WHERE id = ?",
                [revoked.into()],
            ))
            .await?;

        let addresses = expected_addresses(&database, cluster).await?;
        assert_eq!(
            addresses
                .ipv4
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["203.0.113.10", "203.0.113.12"]
        );
        assert_eq!(
            addresses
                .ipv6
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["2001:db8::1"]
        );
        Ok(())
    }

    #[test]
    fn instructions_ask_for_the_wildcard_and_offer_the_bare_domain() {
        let addresses = Addresses {
            ipv4: ["203.0.113.10".parse().unwrap()].into(),
            ipv6: ["2001:db8::1".parse().unwrap()].into(),
        };
        let record = |name: &str, value: &str, optional| DnsRecord {
            name: name.to_owned(),
            kind: RecordKind::A,
            value: value.parse().unwrap(),
            optional,
        };
        // No AAAA record: IPv6 traffic would not reach Traefik.
        assert_eq!(
            instructions("example.com", &addresses),
            [
                record("*.example.com", "203.0.113.10", false),
                record("example.com", "203.0.113.10", true),
            ]
        );
        assert_eq!(
            serde_json::to_value(&instructions("example.com", &addresses)[1]).unwrap(),
            serde_json::json!({
                "name": "example.com", "kind": "A", "value": "203.0.113.10", "optional": true
            })
        );
        assert!(instructions("example.com", &Addresses::default()).is_empty());
        let only_ipv6 = Addresses {
            ipv6: addresses.ipv6.clone(),
            ..Addresses::default()
        };
        assert!(instructions("example.com", &only_ipv6).is_empty());
    }
}
