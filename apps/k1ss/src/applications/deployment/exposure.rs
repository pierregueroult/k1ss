//! The public routes of an environment in its namespace: one Ingress per
//! active route, served by Traefik on `websecure` with a certificate that
//! cert-manager's ingress-shim requests from the `k1ss-acme` ClusterIssuer,
//! and the NetworkPolicies that let Traefik reach the exposed components and
//! the HTTP-01 solvers.
//!
//! - Ingress annotations: <https://cert-manager.io/docs/usage/ingress/> and
//!   <https://doc.traefik.io/traefik/v3.7/reference/routing-configuration/kubernetes/ingress/>
//!   (`router.entrypoints`, `router.tls`).
//! - Solver pods carry `acme.cert-manager.io/http01-solver: "true"` and listen
//!   on 8089:
//!   <https://raw.githubusercontent.com/cert-manager/cert-manager/v1.22.0/pkg/issuer/acme/http/pod.go>.
//! - `enableCertificateOwnerRef` makes the Secret follow its Certificate, and
//!   the ingress-shim makes the Certificate follow its Ingress (controller
//!   owner reference), so deleting an Ingress removes its certificate.
//!
//! The routes are computed by the controller when it sends the Apply job,
//! from the release being applied: a route never points at a Service this
//! release lacks. Each operation records the routes it was sent, so that the
//! controller can compare them with the routes active now
//! ([`crate::applications::routes::converge`]).
//!
//! Only objects labelled `k1ss.dev/resource=public-route` and owned by the
//! environment are pruned: the solver Ingresses, Services and Pods and the
//! TLS Secrets that cert-manager creates in the namespace carry no k1ss label
//! and are left to cert-manager.

use std::{collections::BTreeSet, net::Ipv4Addr};

use anyhow::{Context, Result, ensure};
use sea_orm::{ConnectionTrait, DbBackend, Statement, prelude::DateTimeUtc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Error, Plan,
    kubernetes::{MANAGER, OWNER, get, metadata, owned, run_with_json},
};
use crate::{
    applications::{
        networking::Protocol,
        routes::{ActiveRoute, ingress_name},
    },
    clusters::kubernetes::kubectl,
    exposure::cert_manager::ISSUER,
};

const RESOURCE: &str = "k1ss.dev/resource";
pub(super) const PUBLIC_ROUTE: &str = "public-route";
pub(super) const PUBLIC_ROUTES: &str = "public-routes";
pub(super) const ACME_SOLVERS: &str = "acme-solvers";
const SOLVER_PORT: u16 = 8089;

/// The active routes served by `plan`: those whose endpoint is a TCP
/// endpoint of the release, with that endpoint's Service and port, sorted by
/// route.
pub(super) fn select(active: &[ActiveRoute], plan: &Plan) -> Vec<ActiveRoute> {
    let mut routes = active
        .iter()
        .filter_map(|item| {
            let endpoint = plan.network.endpoints.iter().find(|endpoint| {
                endpoint.id == item.route.endpoint_id && endpoint.protocol == Protocol::Tcp
            })?;
            Some(ActiveRoute {
                route: item.route.clone(),
                port: endpoint.port,
                service: format!("endpoint-{}", endpoint.id.simple()),
            })
        })
        .collect::<Vec<_>>();
    routes.sort_by_key(|item| item.route.id);
    routes
}

fn owned_metadata(plan: &Plan, name: &str) -> Value {
    let mut meta = metadata(plan, name);
    meta["labels"][RESOURCE] = json!(PUBLIC_ROUTE);
    meta
}

/// One Ingress per route, named `route-<route id>`.
pub(super) fn ingresses(plan: &Plan, routes: &[ActiveRoute]) -> Vec<Value> {
    routes
        .iter()
        .map(|item| {
            let name = ingress_name(item.route.id);
            let path = if item.route.path.is_empty() {
                "/"
            } else {
                item.route.path.as_str()
            };
            let mut meta = owned_metadata(plan, &name);
            meta["annotations"] = json!({
                "cert-manager.io/cluster-issuer": ISSUER,
                "traefik.ingress.kubernetes.io/router.entrypoints": "websecure",
                "traefik.ingress.kubernetes.io/router.tls": "true"
            });
            json!({
                "apiVersion": "networking.k8s.io/v1",
                "kind": "Ingress",
                "metadata": meta,
                "spec": {
                    "ingressClassName": "traefik",
                    "tls": [{"hosts": [item.route.hostname], "secretName": format!("{name}-tls")}],
                    "rules": [{
                        "host": item.route.hostname,
                        "http": {"paths": [{
                            "path": path,
                            "pathType": "Prefix",
                            "backend": {"service": {
                                "name": item.service,
                                "port": {"number": item.port}
                            }}
                        }]}
                    }]
                }
            })
        })
        .collect()
}

/// Traefik's pods, the only source the policies admit.
fn traefik() -> Value {
    json!({
        "namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "kube-system"}},
        "podSelector": {"matchLabels": {"app.kubernetes.io/name": "traefik"}}
    })
}

/// The policies that let Traefik in, none without a route. `public-routes`
/// opens the ports of the exposed endpoints on the pods of their components;
/// with several exposed components each of them accepts Traefik on every
/// exposed port, which Traefik only uses through the Ingress backends.
/// `acme-solvers` opens the HTTP-01 solver port.
pub(super) fn policies(plan: &Plan, routes: &[ActiveRoute]) -> Vec<Value> {
    let mut components = BTreeSet::new();
    let mut ports = BTreeSet::new();
    for item in routes {
        if let Some(endpoint) = plan
            .network
            .endpoints
            .iter()
            .find(|endpoint| endpoint.id == item.route.endpoint_id)
        {
            components.insert(endpoint.component_id);
            ports.insert(item.port);
        }
    }
    if components.is_empty() {
        return Vec::new();
    }
    vec![
        json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": owned_metadata(plan, PUBLIC_ROUTES),
            "spec": {
                "podSelector": {
                    "matchLabels": {(OWNER): plan.environment},
                    "matchExpressions": [{
                        "key": "k1ss.dev/component",
                        "operator": "In",
                        "values": components
                    }]
                },
                "policyTypes": ["Ingress"],
                "ingress": [{
                    "from": [traefik()],
                    "ports": ports
                        .iter()
                        .map(|port| json!({"protocol": "TCP", "port": port}))
                        .collect::<Vec<_>>()
                }]
            }
        }),
        json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": owned_metadata(plan, ACME_SOLVERS),
            "spec": {
                "podSelector": {"matchLabels": {"acme.cert-manager.io/http01-solver": "true"}},
                "policyTypes": ["Ingress"],
                "ingress": [{
                    "from": [traefik()],
                    "ports": [{"protocol": "TCP", "port": SOLVER_PORT}]
                }]
            }
        }),
    ]
}

/// Runs on the server Agent: applies the Ingresses and policies of `routes`
/// and deletes those of the routes that are gone.
pub(super) fn apply(
    address: Ipv4Addr,
    plan: &Plan,
    auth: &[&str],
    routes: &[ActiveRoute],
) -> Result<()> {
    let ingresses = ingresses(plan, routes);
    let policies = policies(plan, routes);
    for object in ingresses.iter().chain(&policies) {
        owned(address, plan, auth, object)?;
    }
    let desired = ingresses
        .iter()
        .chain(&policies)
        .filter_map(|object| object["metadata"]["name"].as_str())
        .collect::<BTreeSet<_>>();
    prune_ingresses(address, plan, auth, &desired)?;
    for name in [PUBLIC_ROUTES, ACME_SOLVERS] {
        if !desired.contains(name) {
            remove_policy(address, plan, auth, name)?;
        }
    }
    Ok(())
}

/// The label selector of the objects this module owns in the namespace.
pub(super) fn selector(plan: &Plan) -> String {
    format!(
        "{OWNER}={},app.kubernetes.io/managed-by={MANAGER},{RESOURCE}={PUBLIC_ROUTE}",
        plan.environment
    )
}

#[derive(Deserialize)]
struct Objects {
    items: Vec<Object>,
}

#[derive(Deserialize)]
struct Object {
    metadata: Metadata,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    name: String,
    uid: String,
    resource_version: String,
    #[serde(default)]
    labels: std::collections::BTreeMap<String, String>,
}

/// Whether `name` is the name of a route Ingress.
fn is_route_ingress(name: &str) -> bool {
    name.strip_prefix("route-")
        .is_some_and(|id| id.len() == 32 && Uuid::parse_str(id).is_ok())
}

fn prune_ingresses(
    address: Ipv4Addr,
    plan: &Plan,
    auth: &[&str],
    desired: &BTreeSet<&str>,
) -> Result<()> {
    let selector = selector(plan);
    let response = kubectl(address, auth)
        .args([
            "get",
            "ingresses.networking.k8s.io",
            "-n",
            &plan.namespace,
            "-l",
            &selector,
            "-o",
            "json",
        ])
        .output()?;
    ensure!(
        response.status.success(),
        "Cannot list the public route Ingresses"
    );
    let current: Objects = serde_json::from_slice(&response.stdout)?;
    for Object { metadata } in current.items {
        if desired.contains(metadata.name.as_str()) || !is_route_ingress(&metadata.name) {
            continue;
        }
        delete(address, plan, auth, "ingresses", &metadata)
            .context("Cannot remove the Ingress of a retired route")?;
    }
    Ok(())
}

fn remove_policy(address: Ipv4Addr, plan: &Plan, auth: &[&str], name: &str) -> Result<()> {
    let Some(current) = get(address, auth, "networkpolicy", name, Some(&plan.namespace))? else {
        return Ok(());
    };
    let metadata: Metadata = serde_json::from_value(current["metadata"].clone())?;
    let ours = metadata.labels.get(OWNER) == Some(&plan.environment.to_string())
        && metadata
            .labels
            .get("app.kubernetes.io/managed-by")
            .map(String::as_str)
            == Some(MANAGER)
        && metadata.labels.get(RESOURCE).map(String::as_str) == Some(PUBLIC_ROUTE);
    if !ours {
        return Ok(());
    }
    delete(address, plan, auth, "networkpolicies", &metadata)
        .context("Cannot remove a public route policy")
}

/// Deletes the object only if it is still the one that was read.
fn delete(
    address: Ipv4Addr,
    plan: &Plan,
    auth: &[&str],
    resource: &str,
    metadata: &Metadata,
) -> Result<()> {
    let path = format!(
        "--raw=/apis/networking.k8s.io/v1/namespaces/{}/{resource}/{}",
        plan.namespace, metadata.name
    );
    let mut command = kubectl(address, auth);
    command.args(["delete", &path, "-f", "-"]);
    run_with_json(
        command,
        &json!({
            "apiVersion": "v1", "kind": "DeleteOptions",
            "preconditions": {"uid": metadata.uid, "resourceVersion": metadata.resource_version},
        }),
    )
}

/// Records the routes an operation is sent with.
pub(super) async fn record(
    db: &impl ConnectionTrait,
    operation: Uuid,
    routes: &[ActiveRoute],
) -> Result<(), Error> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "UPDATE application_deployment_operations SET public_routes = ? WHERE id = ?",
        [serde_json::to_string(routes)?.into(), operation.into()],
    ))
    .await?;
    Ok(())
}

/// Every distinct set of routes sent since the last successful operation
/// that sent routes, that one included. Before any such success, nothing was
/// served: the empty set stands for it, next to every set sent so far. The
/// scan starts at the last success and uses the `(environment_id,
/// created_at)` index.
async fn sent_since_success(
    db: &impl ConnectionTrait,
    environment: Uuid,
) -> Result<Vec<Vec<ActiveRoute>>, Error> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "WITH success AS (
                SELECT created_at FROM application_deployment_operations
                WHERE environment_id = ? AND public_routes IS NOT NULL AND phase = 'succeeded'
                ORDER BY created_at DESC LIMIT 1
             )
             SELECT public_routes FROM application_deployment_operations
             WHERE environment_id = ? AND public_routes IS NOT NULL
                AND created_at >= COALESCE((SELECT created_at FROM success), '')
             UNION
             SELECT '[]' WHERE NOT EXISTS (SELECT 1 FROM success)",
            [environment.into(), environment.into()],
        ))
        .await?;
    rows.iter()
        .map(|row| Ok(serde_json::from_str(&row.try_get_by_index::<String>(0)?)?))
        .collect()
}

/// Whether the routes live in the namespace may differ from `desired`. An
/// operation applies its routes before its workloads, so a failed one may
/// have left its routes live, and a later failed one may have stopped before
/// pruning them: the live routes are only known when the last success and
/// every operation sent routes since then agree with `desired`.
pub(super) async fn may_differ(
    db: &impl ConnectionTrait,
    environment: Uuid,
    desired: &[ActiveRoute],
) -> Result<bool, Error> {
    Ok(sent_since_success(db, environment)
        .await?
        .iter()
        .any(|routes| routes != desired))
}

/// The routes operation `id` was sent with, `None` when it was sent none.
pub(super) async fn sent_with(
    db: &impl ConnectionTrait,
    id: Uuid,
) -> Result<Option<Vec<ActiveRoute>>, Error> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT public_routes FROM application_deployment_operations WHERE id = ?",
            [id.into()],
        ))
        .await?;
    match row.map(|row| row.try_get_by_index::<Option<String>>(0)) {
        Some(Ok(Some(routes))) => Ok(Some(serde_json::from_str(&routes)?)),
        Some(Ok(None)) | None => Ok(None),
        Some(Err(error)) => Err(error.into()),
    }
}

/// The routes the last successful operation of the environment applied,
/// with the time it ended; none when no successful operation sent routes.
pub(in crate::applications) async fn served(
    db: &impl ConnectionTrait,
    environment: Uuid,
) -> Result<Option<(Vec<ActiveRoute>, DateTimeUtc)>, Error> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT public_routes, updated_at FROM application_deployment_operations
             WHERE environment_id = ? AND public_routes IS NOT NULL AND phase = 'succeeded'
             ORDER BY created_at DESC LIMIT 1",
            [environment.into()],
        ))
        .await?;
    row.map(|row| {
        Ok((
            serde_json::from_str(&row.try_get_by_index::<String>(0)?)?,
            row.try_get_by_index::<DateTimeUtc>(1)?,
        ))
    })
    .transpose()
}

/// The environments that were ever sent a public route.
pub(in crate::applications) async fn recorded_environments(
    db: &impl ConnectionTrait,
) -> Result<Vec<Uuid>, Error> {
    let rows = db
        .query_all_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT DISTINCT environment_id FROM application_deployment_operations
             WHERE public_routes IS NOT NULL AND public_routes <> '[]'",
        ))
        .await?;
    Ok(rows
        .iter()
        .map(|row| row.try_get_by_index::<Uuid>(0))
        .collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::applications::routes::Route;

    const PLAN: &str = include_str!("../testdata/pre-lot3-plan.json");
    /// The `http` endpoint of the plan, port 8080 on the `web` component.
    const HTTP: &str = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
    const API: &str = "b2c3d4e5-f6a7-4b8c-9d0e-1f2a3b4c5d6e";
    const WEB: &str = "6a0e5d1c-2b3f-4c8d-9e7a-1f2b3c4d5e6f";

    fn active(endpoint: &str, hostname: &str, path: &str) -> ActiveRoute {
        ActiveRoute {
            route: Route {
                id: Uuid::new_v4(),
                endpoint_id: endpoint.parse().expect("uuid"),
                hostname: hostname.to_owned(),
                path: path.to_owned(),
            },
            port: 1,
            service: "stale".to_owned(),
        }
    }

    #[test]
    fn an_ingress_serves_one_route_over_https_only() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PLAN)?;
        let route = active(HTTP, "reservations.hotel-vaulnaire.test", "/booking");
        let routes = select(std::slice::from_ref(&route), &plan);
        let items = ingresses(&plan, &routes);
        assert_eq!(items.len(), 1);
        let name = format!("route-{}", route.route.id.simple());
        assert_eq!(
            items[0],
            json!({
                "apiVersion": "networking.k8s.io/v1",
                "kind": "Ingress",
                "metadata": {
                    "name": name,
                    "namespace": "brumelonde-prod",
                    "labels": {
                        "k1ss.dev/environment": "3f1c7a52-8d4e-4b6a-9c21-5e7f0a1b2c3d",
                        "app.kubernetes.io/managed-by": "k1ss-applications",
                        "k1ss.dev/resource": "public-route"
                    },
                    "annotations": {
                        "cert-manager.io/cluster-issuer": "k1ss-acme",
                        "traefik.ingress.kubernetes.io/router.entrypoints": "websecure",
                        "traefik.ingress.kubernetes.io/router.tls": "true"
                    }
                },
                "spec": {
                    "ingressClassName": "traefik",
                    "tls": [{
                        "hosts": ["reservations.hotel-vaulnaire.test"],
                        "secretName": format!("{name}-tls")
                    }],
                    "rules": [{
                        "host": "reservations.hotel-vaulnaire.test",
                        "http": {"paths": [{
                            "path": "/booking",
                            "pathType": "Prefix",
                            "backend": {"service": {
                                "name": "endpoint-a1b2c3d4e5f64a7b8c9d0e1f2a3b4c5d",
                                "port": {"number": 8080}
                            }}
                        }]}
                    }]
                }
            })
        );
        Ok(())
    }

    #[test]
    fn a_route_outside_the_release_gets_no_ingress() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PLAN)?;
        let gone = active(&Uuid::new_v4().to_string(), "old.hotel-vaulnaire.test", "/");
        let kept = active(HTTP, "www.hotel-vaulnaire.test", "");
        let routes = select(&[gone, kept.clone()], &plan);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].route, kept.route);
        assert_eq!(
            ingresses(&plan, &routes)[0]["spec"]["rules"][0]["http"]["paths"][0]["path"],
            "/"
        );
        Ok(())
    }

    #[test]
    fn policies_exist_only_with_an_active_route() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PLAN)?;
        assert!(policies(&plan, &[]).is_empty());

        let routes = select(&[active(HTTP, "www.hotel-vaulnaire.test", "/")], &plan);
        let items = policies(&plan, &routes);
        assert_eq!(
            items
                .iter()
                .map(|item| item["metadata"]["name"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["public-routes", "acme-solvers"]
        );
        let traefik = json!([{
            "namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "kube-system"}},
            "podSelector": {"matchLabels": {"app.kubernetes.io/name": "traefik"}}
        }]);
        assert_eq!(
            items[0]["spec"],
            json!({
                "podSelector": {
                    "matchLabels": {"k1ss.dev/environment": "3f1c7a52-8d4e-4b6a-9c21-5e7f0a1b2c3d"},
                    "matchExpressions": [{
                        "key": "k1ss.dev/component", "operator": "In", "values": [WEB]
                    }]
                },
                "policyTypes": ["Ingress"],
                "ingress": [{"from": traefik, "ports": [{"protocol": "TCP", "port": 8080}]}]
            }),
            "only the port of the exposed endpoint opens, not 9000 of the api"
        );
        assert_eq!(
            items[1]["spec"],
            json!({
                "podSelector": {"matchLabels": {"acme.cert-manager.io/http01-solver": "true"}},
                "policyTypes": ["Ingress"],
                "ingress": [{"from": traefik, "ports": [{"protocol": "TCP", "port": 8089}]}]
            })
        );
        assert_eq!(
            items[1]["metadata"]["labels"]["k1ss.dev/resource"],
            "public-route"
        );

        let both = select(
            &[
                active(HTTP, "www.hotel-vaulnaire.test", "/"),
                active(API, "api.hotel-vaulnaire.test", "/"),
            ],
            &plan,
        );
        let items = policies(&plan, &both);
        assert_eq!(
            items[0]["spec"]["ingress"][0]["ports"],
            json!([{"protocol": "TCP", "port": 8080}, {"protocol": "TCP", "port": 9000}])
        );
        assert_eq!(
            items[0]["spec"]["podSelector"]["matchExpressions"][0]["values"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        Ok(())
    }

    #[test]
    fn only_owned_route_ingresses_are_pruned() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PLAN)?;
        // cert-manager's solver Ingresses, Services and Pods and the TLS
        // Secrets carry none of these labels.
        assert_eq!(
            selector(&plan),
            "k1ss.dev/environment=3f1c7a52-8d4e-4b6a-9c21-5e7f0a1b2c3d,\
             app.kubernetes.io/managed-by=k1ss-applications,k1ss.dev/resource=public-route"
        );
        assert!(is_route_ingress(&ingress_name(Uuid::new_v4())));
        assert!(!is_route_ingress("cm-acme-http-solver-x7k2p"));
        assert!(!is_route_ingress("route-1"));
        Ok(())
    }
}
