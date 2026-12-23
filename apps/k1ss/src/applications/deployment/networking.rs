use std::{collections::HashSet, net::Ipv4Addr};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Plan,
    kubernetes::{MANAGER, OWNER, get, metadata, run_with_json, submit},
};
use crate::clusters::kubernetes::kubectl;

const RESOURCE: &str = "k1ss.dev/resource";
const ENDPOINT: &str = "internal-endpoint";

pub(super) fn apply(address: Ipv4Addr, plan: &Plan, auth: &[&str]) -> Result<()> {
    for policy in policies(plan) {
        upsert(address, plan, auth, &policy)?;
    }

    let mut desired = HashSet::new();
    for service in endpoint_services(plan) {
        upsert(address, plan, auth, &service)?;
        if let Some(name) = service["metadata"]["name"].as_str() {
            desired.insert(name.to_owned());
        }
    }
    prune_endpoints(address, auth, plan, &desired)
}

/// The connection policy of every workload.
pub(super) fn policies(plan: &Plan) -> Vec<Value> {
    plan.workloads
        .iter()
        .map(|workload| policy(plan, workload.id))
        .collect()
}

/// The name of the ClusterIP Service of endpoint `id`, also the host name
/// connected components reach it by within the namespace.
pub(in crate::applications) fn endpoint_service(id: Uuid) -> String {
    format!("endpoint-{}", id.simple())
}

/// One ClusterIP Service per endpoint, named by [`endpoint_service`].
pub(super) fn endpoint_services(plan: &Plan) -> Vec<Value> {
    plan.network
        .endpoints
        .iter()
        .map(|endpoint| {
            let name = endpoint_service(endpoint.id);
            let mut meta = metadata(plan, &name);
            meta["labels"][RESOURCE] = json!(ENDPOINT);
            json!({
                "apiVersion":"v1", "kind":"Service", "metadata":meta,
                "spec":{
                    "type":"ClusterIP",
                    "selector":selector(plan, endpoint.component_id),
                    "ports":[{"name":"endpoint", "port":endpoint.port, "targetPort":endpoint.port, "protocol":endpoint.protocol.kubernetes()}]
                }
            })
        })
        .collect()
}

fn upsert(address: Ipv4Addr, plan: &Plan, auth: &[&str], object: &Value) -> Result<()> {
    let kind = object["kind"]
        .as_str()
        .context("Missing network resource kind")?;
    let name = object["metadata"]["name"]
        .as_str()
        .context("Missing network resource name")?;
    let Some(current) = get(address, auth, kind, name, Some(&plan.namespace))? else {
        return submit(address, auth, object, false);
    };
    ensure!(
        current["metadata"]["labels"][OWNER] == json!(plan.environment)
            && current["metadata"]["labels"]["app.kubernetes.io/managed-by"] == MANAGER,
        "Kubernetes resource {kind}/{name} belongs to another manager"
    );
    if kind == "Service" {
        ensure!(
            current["metadata"]["labels"][RESOURCE] == ENDPOINT,
            "Kubernetes Service {name} is not a managed endpoint"
        );
    }
    let version = current["metadata"]["resourceVersion"]
        .as_str()
        .context("Missing resource version")?;
    let patch = json!({"metadata":{"resourceVersion":version},"spec":object["spec"]});
    let mut command = kubectl(address, auth);
    command.args([
        "patch",
        kind,
        name,
        "-n",
        &plan.namespace,
        "--type=merge",
        "--patch-file",
        "/dev/stdin",
    ]);
    run_with_json(command, &patch)
}

fn selector(plan: &Plan, component: Uuid) -> Value {
    json!({ (OWNER): plan.environment, "k1ss.dev/component": component })
}

fn policy(plan: &Plan, component: Uuid) -> Value {
    let mut ingress = Vec::new();
    let mut egress = Vec::new();
    for connection in &plan.network.connections {
        let Some(endpoint) = plan
            .network
            .endpoints
            .iter()
            .find(|endpoint| endpoint.id == connection.endpoint_id)
        else {
            continue;
        };
        let ports = json!([{"port":endpoint.port,"protocol":endpoint.protocol.kubernetes()}]);
        if endpoint.component_id == component {
            ingress.push(json!({
                "from":[{"podSelector":{"matchLabels":selector(plan, connection.source_id)}}], "ports":ports
            }));
        }
        if connection.source_id == component {
            egress.push(json!({
                "to":[{"podSelector":{"matchLabels":selector(plan, endpoint.component_id)}}], "ports":ports
            }));
        }
    }
    json!({
        "apiVersion":"networking.k8s.io/v1", "kind":"NetworkPolicy",
        "metadata":metadata(plan, &format!("connections-{}", component.simple())),
        "spec":{
            "podSelector":{"matchLabels":selector(plan, component)}, "policyTypes":["Ingress","Egress"],
            "ingress":ingress, "egress":egress,
        }
    })
}

#[derive(Deserialize)]
struct Services {
    items: Vec<Service>,
}

#[derive(Deserialize)]
struct Service {
    metadata: Metadata,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    name: String,
    uid: String,
    resource_version: String,
}

fn prune_endpoints(
    address: Ipv4Addr,
    auth: &[&str],
    plan: &Plan,
    desired: &HashSet<String>,
) -> Result<()> {
    let selector = format!(
        "{OWNER}={},app.kubernetes.io/managed-by={MANAGER},{RESOURCE}={ENDPOINT}",
        plan.environment
    );
    let response = kubectl(address, auth)
        .args([
            "get",
            "services",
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
        "Cannot list managed internal endpoints"
    );
    let current: Services = serde_json::from_slice(&response.stdout)?;
    for Service { metadata } in current.items {
        let Some(id) = metadata.name.strip_prefix("endpoint-") else {
            continue;
        };
        if desired.contains(&metadata.name) || id.len() != 32 || Uuid::parse_str(id).is_err() {
            continue;
        }
        let path = format!(
            "--raw=/api/v1/namespaces/{}/services/{}",
            plan.namespace, metadata.name
        );
        let mut command = kubectl(address, auth);
        command.args(["delete", &path, "-f", "-"]);
        run_with_json(
            command,
            &json!({
                "apiVersion":"v1", "kind":"DeleteOptions",
                "preconditions":{"uid":metadata.uid,"resourceVersion":metadata.resource_version},
            }),
        )
        .context("Cannot remove retired internal endpoint")?;
    }
    Ok(())
}
