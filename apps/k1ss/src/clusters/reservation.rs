use std::net::Ipv4Addr;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement};
use serde::Serialize;
use uuid::Uuid;

use crate::network::address_for_slot;

pub(crate) const TAINT: &str = "k1ss.dev/reserved=true:NoSchedule";
pub(crate) const TAINT_KEY: &str = "k1ss.dev/reserved";
pub(crate) const TAINT_EFFECT: &str = "NoSchedule";
/// The label Traefik selects its nodes with, on every node that has the
/// `gateway` role. The NodeRestriction admission plugin, enabled by K3s,
/// keeps a kubelet from setting labels under this prefix on its own Node, so
/// a compromised worker cannot attract Traefik:
/// <https://kubernetes.io/docs/reference/access-authn-authz/admission-controllers/#noderestriction>
/// and <https://docs.k3s.io/security/hardening-guide>.
pub(crate) const GATEWAY_LABEL_KEY: &str = "node-restriction.kubernetes.io/k1ss-gateway";
pub(crate) const GATEWAY_LABEL_VALUE: &str = "true";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Member {
    pub(crate) address: Ipv4Addr,
    pub(crate) controller: bool,
    pub(crate) gateway: bool,
    pub(crate) allow_applications: bool,
    pub(crate) dedicated: bool,
}

impl Member {
    fn candidate(&self) -> bool {
        (self.controller || self.gateway) && !self.allow_applications
    }

    fn worker(&self) -> bool {
        !self.candidate() && !self.dedicated
    }
}

pub(crate) fn plan(members: &[Member]) -> Vec<(Ipv4Addr, bool)> {
    let worker_exists = members.iter().any(Member::worker);
    members
        .iter()
        .map(|member| (member.address, worker_exists && member.candidate()))
        .collect()
}

/// Whether each member must carry the gateway label: whenever it has the
/// `gateway` role, reserved or not.
pub(crate) fn gateways(members: &[Member]) -> Vec<(Ipv4Addr, bool)> {
    members
        .iter()
        .map(|member| (member.address, member.gateway))
        .collect()
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    active: bool,
    reason: Option<&'static str>,
}

pub(crate) fn status(members: &[Member]) -> Status {
    let active = plan(members).iter().any(|(_, reserved)| *reserved);
    let waiting = !active && members.iter().any(Member::candidate);
    Status {
        active,
        reason: waiting.then_some("noWorker"),
    }
}

pub(crate) async fn load(db: &impl ConnectionTrait, cluster: Uuid) -> Result<Vec<Member>, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT node_network.address_slot,
                EXISTS(SELECT 1 FROM node_roles WHERE node_roles.node_id = nodes.id AND role = 'controller'),
                EXISTS(SELECT 1 FROM node_roles WHERE node_roles.node_id = nodes.id AND role = 'gateway'),
                nodes.application_placement = 'allow',
                cluster_nodes.dedicated
             FROM cluster_nodes
             JOIN nodes ON nodes.id = cluster_nodes.node_id
             JOIN node_network ON node_network.node_id = cluster_nodes.node_id
             WHERE cluster_nodes.cluster_id = ? AND nodes.revoked_at IS NULL
               AND cluster_nodes.phase = 'installed'
             ORDER BY node_network.address_slot",
            [cluster.into()],
        ))
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(Member {
                address: address_for_slot(row.try_get_by_index(0)?),
                controller: row.try_get_by_index(1)?,
                gateway: row.try_get_by_index(2)?,
                allow_applications: row.try_get_by_index(3)?,
                dedicated: row.try_get_by_index(4)?,
            })
        })
        .collect()
}

/// A node whose taint or label must be set (`set`) or removed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) node: String,
    pub(crate) set: bool,
}

/// The changes that bring the `observed` nodes, as (name, address, carries
/// the taint or label), to the `wanted` state. Unknown nodes are left alone.
pub(crate) fn changes(
    wanted: &[(Ipv4Addr, bool)],
    observed: &[(String, Option<Ipv4Addr>, bool)],
) -> Vec<Change> {
    observed
        .iter()
        .filter_map(|(node, address, present)| {
            let (_, set) = wanted
                .iter()
                .find(|(candidate, _)| Some(*candidate) == *address)?;
            (set != present).then(|| Change {
                node: node.clone(),
                set: *set,
            })
        })
        .collect()
}

/// Like [`changes`], but a node that is not wanted, such as a revoked
/// machine still in Kubernetes, loses the gateway label: the label is owned
/// by k1ss, unlike the nodes the taint leaves alone. Nodes are known by the
/// address they report, so when two nodes report the same address neither
/// gets the label: one of them may claim the address of a gateway.
pub(crate) fn label_changes(
    wanted: &[(Ipv4Addr, bool)],
    observed: &[(String, Option<Ipv4Addr>, bool)],
) -> Vec<Change> {
    let shared = |address: &Option<Ipv4Addr>| {
        observed
            .iter()
            .filter(|(_, other, _)| other == address)
            .count()
            > 1
    };
    observed
        .iter()
        .filter_map(|(node, address, present)| {
            let set = !shared(address)
                && wanted
                    .iter()
                    .any(|(candidate, set)| Some(*candidate) == *address && *set);
            (set != *present).then(|| Change {
                node: node.clone(),
                set,
            })
        })
        .collect()
}

pub(crate) fn command_args(change: &Change) -> Vec<String> {
    if change.set {
        vec![
            "taint".to_owned(),
            "nodes".to_owned(),
            change.node.clone(),
            TAINT.to_owned(),
            "--overwrite".to_owned(),
        ]
    } else {
        vec![
            "taint".to_owned(),
            "nodes".to_owned(),
            change.node.clone(),
            format!("{TAINT_KEY}:{TAINT_EFFECT}-"),
        ]
    }
}

pub(crate) fn label_args(change: &Change) -> Vec<String> {
    let label = if change.set {
        format!("{GATEWAY_LABEL_KEY}={GATEWAY_LABEL_VALUE}")
    } else {
        format!("{GATEWAY_LABEL_KEY}-")
    };
    let mut args = vec![
        "label".to_owned(),
        "nodes".to_owned(),
        change.node.clone(),
        label,
    ];
    if change.set {
        args.push("--overwrite".to_owned());
    }
    args
}

/// The label key k1ss used before NodeRestriction protected it, removed from
/// the nodes that still carry it.
pub(crate) const LEGACY_GATEWAY_LABEL_KEY: &str = "k1ss.dev/gateway";

pub(crate) fn legacy_label_args(node: &str) -> Vec<String> {
    vec![
        "label".to_owned(),
        "nodes".to_owned(),
        node.to_owned(),
        format!("{LEGACY_GATEWAY_LABEL_KEY}-"),
    ]
}

/// The tolerations of the system services k1ss places on the reserved
/// machines and the K3s server, as K3s lists them for its own add-ons, plus
/// the reservation taint.
pub(crate) fn system_tolerations() -> serde_json::Value {
    serde_json::json!([
        {"key": "CriticalAddonsOnly", "operator": "Exists"},
        {"key": "node-role.kubernetes.io/control-plane", "operator": "Exists", "effect": "NoSchedule"},
        {"key": TAINT_KEY, "operator": "Equal", "value": "true", "effect": TAINT_EFFECT}
    ])
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::database::entity::{cluster, cluster_node, node, site};
    use sea_orm::{ActiveValue::Set, DatabaseConnection, EntityTrait, prelude::DateTimeUtc};

    fn member(slot: u16, controller: bool, gateway: bool) -> Member {
        Member {
            address: address_for_slot(slot),
            controller,
            gateway,
            allow_applications: false,
            dedicated: false,
        }
    }

    pub(in crate::clusters) async fn machine(
        database: &DatabaseConnection,
        slot: u16,
        roles: &[&str],
    ) -> anyhow::Result<Uuid> {
        let site = site::Entity::find()
            .one(database)
            .await?
            .ok_or_else(|| anyhow::anyhow!("default site"))?;
        let id = Uuid::new_v4();
        let now = DateTimeUtc::UNIX_EPOCH;
        node::Entity::insert(node::ActiveModel {
            id: Set(id),
            site_id: Set(site.id),
            name: Set(format!("Machine {slot}")),
            hostname: Set(format!("host{slot}")),
            status: Set(node::NodeStatus::Online),
            created_at: Set(now),
            updated_at: Set(now),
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
        for role in roles {
            database
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO node_roles (node_id, role) VALUES (?, ?)",
                    [id.into(), (*role).into()],
                ))
                .await?;
        }
        Ok(id)
    }

    #[test]
    fn reserves_controller_and_gateway_when_a_worker_exists() {
        let members = [
            member(1, true, false),
            member(2, false, true),
            member(3, false, false),
        ];
        assert_eq!(
            plan(&members),
            vec![
                (address_for_slot(1), true),
                (address_for_slot(2), true),
                (address_for_slot(3), false),
            ]
        );
        assert_eq!(
            status(&members),
            Status {
                active: true,
                reason: None
            }
        );
    }

    #[test]
    fn reserves_nothing_without_a_worker() {
        let members = [member(1, true, false), member(2, false, true)];
        assert_eq!(
            plan(&members),
            vec![(address_for_slot(1), false), (address_for_slot(2), false)]
        );
        assert_eq!(
            status(&members),
            Status {
                active: false,
                reason: Some("noWorker")
            }
        );
    }

    #[test]
    fn dedicated_server_does_not_count_as_a_worker() {
        let server = Member {
            dedicated: true,
            ..member(2, false, false)
        };
        let members = [server, member(1, false, true)];
        assert_eq!(
            plan(&members),
            vec![(address_for_slot(2), false), (address_for_slot(1), false)]
        );
    }

    #[test]
    fn allow_placement_keeps_a_gateway_schedulable() {
        let gateway = Member {
            allow_applications: true,
            ..member(2, false, true)
        };
        let members = [member(1, true, false), gateway, member(3, false, false)];
        assert_eq!(
            plan(&members),
            vec![
                (address_for_slot(1), true),
                (address_for_slot(2), false),
                (address_for_slot(3), false),
            ]
        );
    }

    #[test]
    fn removing_the_last_worker_lifts_the_reservation() {
        let with_worker = [member(1, true, false), member(2, false, false)];
        assert_eq!(plan(&with_worker)[0], (address_for_slot(1), true));
        assert_eq!(plan(&with_worker[..1]), vec![(address_for_slot(1), false)]);
    }

    #[test]
    fn changes_only_touch_differing_known_nodes() {
        let wanted = [(address_for_slot(1), true), (address_for_slot(2), false)];
        let observed = [
            ("controller".to_owned(), Some(address_for_slot(1)), true),
            ("worker".to_owned(), Some(address_for_slot(2)), true),
            ("stranger".to_owned(), Some(address_for_slot(9)), false),
            ("unaddressed".to_owned(), None, true),
        ];
        assert_eq!(
            changes(&wanted, &observed),
            vec![Change {
                node: "worker".to_owned(),
                set: false
            }]
        );
        let observed = [("controller".to_owned(), Some(address_for_slot(1)), false)];
        assert_eq!(
            changes(&wanted, &observed),
            vec![Change {
                node: "controller".to_owned(),
                set: true
            }]
        );
    }

    #[test]
    fn taint_effect_is_no_schedule_and_release_targets_our_key_only() {
        let reserve = command_args(&Change {
            node: "controller".to_owned(),
            set: true,
        });
        assert_eq!(
            reserve,
            [
                "taint",
                "nodes",
                "controller",
                "k1ss.dev/reserved=true:NoSchedule",
                "--overwrite"
            ]
        );
        assert!(reserve.iter().all(|arg| !arg.contains("NoExecute")));
        let release = command_args(&Change {
            node: "controller".to_owned(),
            set: false,
        });
        assert_eq!(
            release,
            [
                "taint",
                "nodes",
                "controller",
                "k1ss.dev/reserved:NoSchedule-"
            ]
        );
        assert!(release[3].starts_with(&format!("{TAINT_KEY}:")));
    }

    #[test]
    fn gateway_label_follows_the_role_whatever_the_reservation() {
        // No worker: nothing is reserved, the gateway is still labelled.
        let members = [member(1, true, false), member(2, false, true)];
        assert!(plan(&members).iter().all(|(_, reserved)| !reserved));
        let wanted = gateways(&members);
        assert_eq!(
            wanted,
            vec![(address_for_slot(1), false), (address_for_slot(2), true)]
        );
        let observed = [
            ("controller".to_owned(), Some(address_for_slot(1)), false),
            ("agent".to_owned(), Some(address_for_slot(2)), false),
        ];
        let label = label_changes(&wanted, &observed);
        assert_eq!(
            label,
            vec![Change {
                node: "agent".to_owned(),
                set: true
            }]
        );
        assert_eq!(
            label_args(&label[0]),
            [
                "label",
                "nodes",
                "agent",
                "node-restriction.kubernetes.io/k1ss-gateway=true",
                "--overwrite"
            ]
        );

        // The role goes away: the label is removed, and only ours.
        let wanted = gateways(&[member(1, true, false), member(2, false, false)]);
        let observed = [
            ("controller".to_owned(), Some(address_for_slot(1)), false),
            ("agent".to_owned(), Some(address_for_slot(2)), true),
        ];
        let unlabel = label_changes(&wanted, &observed);
        assert_eq!(
            unlabel,
            vec![Change {
                node: "agent".to_owned(),
                set: false
            }]
        );
        assert_eq!(
            label_args(&unlabel[0]),
            [
                "label",
                "nodes",
                "agent",
                "node-restriction.kubernetes.io/k1ss-gateway-"
            ]
        );
    }

    #[test]
    fn an_unwanted_node_loses_the_gateway_label() {
        // A revoked gateway is no longer a member: `load` leaves it out.
        let wanted = gateways(&[member(1, true, false)]);
        let observed = [
            ("controller".to_owned(), Some(address_for_slot(1)), false),
            ("revoked".to_owned(), Some(address_for_slot(2)), true),
            ("unaddressed".to_owned(), None, true),
            ("plain".to_owned(), Some(address_for_slot(3)), false),
        ];
        assert_eq!(
            label_changes(&wanted, &observed),
            vec![
                Change {
                    node: "revoked".to_owned(),
                    set: false
                },
                Change {
                    node: "unaddressed".to_owned(),
                    set: false
                },
            ]
        );
        // The reservation taint keeps leaving unknown nodes alone.
        let reserved = [("revoked".to_owned(), Some(address_for_slot(2)), true)];
        assert!(changes(&[(address_for_slot(1), true)], &reserved).is_empty());
    }

    #[test]
    fn two_nodes_reporting_the_same_address_get_no_gateway_label() {
        // A node can report any InternalIP: one that claims the address of
        // the gateway must not get the label, so neither does.
        let wanted = gateways(&[member(1, true, false), member(2, false, true)]);
        let observed = [
            ("controller".to_owned(), Some(address_for_slot(1)), false),
            ("gateway".to_owned(), Some(address_for_slot(2)), true),
            ("impostor".to_owned(), Some(address_for_slot(2)), false),
        ];
        assert_eq!(
            label_changes(&wanted, &observed),
            vec![Change {
                node: "gateway".to_owned(),
                set: false
            }]
        );
    }

    #[test]
    fn the_label_a_kubelet_cannot_set_replaces_the_old_one() {
        // NodeRestriction keeps kubelets from setting labels under this
        // prefix on their own Node.
        assert!(GATEWAY_LABEL_KEY.starts_with("node-restriction.kubernetes.io/"));
        assert_eq!(
            legacy_label_args("agent"),
            ["label", "nodes", "agent", "k1ss.dev/gateway-"]
        );
    }

    #[tokio::test]
    async fn revoked_or_uninstalled_workers_do_not_count_as_workers() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let controller = machine(&database, 1, &["controller"]).await?;
        let worker = machine(&database, 2, &[]).await?;
        let cluster = Uuid::new_v4();
        cluster::Entity::insert(cluster::ActiveModel {
            id: Set(cluster),
            name: Set("primary".to_owned()),
            network_slot: Set(0),
            version: Set("v1".to_owned()),
            observed_at: Set(None),
            inventory: Set(None),
            deletion_mode: Set(None),
            created_at: Set(DateTimeUtc::UNIX_EPOCH),
        })
        .exec(&database)
        .await?;
        for (node, role, phase) in [
            (controller, "server", "installed"),
            (worker, "worker", "provisioning"),
        ] {
            cluster_node::Entity::insert(cluster_node::ActiveModel {
                node_id: Set(node),
                cluster_id: Set(cluster),
                role: Set(role.to_owned()),
                phase: Set(phase.to_owned()),
                ready: Set(true),
                dedicated: Set(false),
                ..Default::default()
            })
            .exec(&database)
            .await?;
        }
        let planned = |members: Vec<Member>| plan(&members);
        assert_eq!(
            planned(load(&database, cluster).await?),
            vec![(address_for_slot(1), false)]
        );

        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE cluster_nodes SET phase = 'installed' WHERE node_id = ?",
                [worker.into()],
            ))
            .await?;
        assert_eq!(
            planned(load(&database, cluster).await?),
            vec![(address_for_slot(1), true), (address_for_slot(2), false)]
        );

        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE nodes SET revoked_at = '1970-01-01T00:00:00Z' WHERE id = ?",
                [worker.into()],
            ))
            .await?;
        assert_eq!(
            planned(load(&database, cluster).await?),
            vec![(address_for_slot(1), false)]
        );

        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE nodes SET revoked_at = NULL WHERE id = ?",
                [worker.into()],
            ))
            .await?;
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE nodes SET application_placement = 'allow' WHERE id = ?",
                [controller.into()],
            ))
            .await?;
        let members = load(&database, cluster).await?;
        assert!(members[0].controller && members[0].allow_applications);
        assert_eq!(
            plan(&members),
            vec![(address_for_slot(1), false), (address_for_slot(2), false)]
        );
        database.close().await?;
        Ok(())
    }
}
