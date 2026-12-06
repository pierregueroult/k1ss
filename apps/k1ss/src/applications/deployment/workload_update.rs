use std::net::Ipv4Addr;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    Plan,
    kubernetes::{MANAGER, OWNER, get, run_with_json},
};
use crate::clusters::kubernetes::kubectl;

pub(super) fn apply(address: Ipv4Addr, auth: &[&str], plan: &Plan, desired: &Value) -> Result<()> {
    let kind = desired["kind"].as_str().context("Missing workload kind")?;
    let name = desired["metadata"]["name"]
        .as_str()
        .context("Missing workload name")?;
    let current = get(address, auth, kind, name, Some(&plan.namespace))?
        .context("Managed workload changed during reconciliation")?;
    ensure!(
        current["metadata"]["labels"][OWNER] == json!(plan.environment)
            && current["metadata"]["labels"]["app.kubernetes.io/managed-by"] == MANAGER,
        "Kubernetes resource {kind}/{name} belongs to another manager"
    );
    let containers = current["spec"]["template"]["spec"]["containers"]
        .as_array()
        .context("Missing workload containers")?;
    let (index, current_container) = containers
        .iter()
        .enumerate()
        .find(|(_, container)| container["name"] == "application")
        .context("Missing application container")?;
    let target = &desired["spec"]["template"]["spec"]["containers"][0];
    let path = format!("/spec/template/spec/containers/{index}");
    let mut patch = vec![json!({
        "op":"test","path":"/metadata/resourceVersion","value":current["metadata"]["resourceVersion"]
    })];
    if current["spec"]["replicas"] != desired["spec"]["replicas"] {
        patch.push(json!({"op":"add","path":"/spec/replicas","value":desired["spec"]["replicas"]}));
    }
    if current_container["image"] != target["image"] {
        patch.push(json!({"op":"add","path":format!("{path}/image"),"value":target["image"]}));
    }
    let previous_probe = &current_container["readinessProbe"];
    let next_probe = &target["readinessProbe"];
    let probe_path = format!("{path}/readinessProbe");
    if next_probe.is_null() && !previous_probe.is_null() {
        patch.push(json!({"op":"remove","path":probe_path}));
    } else if !next_probe.is_null()
        && (previous_probe["httpGet"]["path"] != next_probe["httpGet"]["path"]
            || previous_probe["httpGet"]["port"] != next_probe["httpGet"]["port"])
    {
        patch.push(json!({"op":"add","path":probe_path,"value":next_probe}));
    }
    let current_resources = current_container["resources"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut resources = current_resources.clone();
    for scope in ["requests", "limits"] {
        let mut quantities = resources
            .get(scope)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for resource in ["cpu", "memory"] {
            if let Some(value) = target["resources"][scope].get(resource) {
                quantities.insert(resource.to_owned(), value.clone());
            } else {
                quantities.remove(resource);
            }
        }
        if quantities.is_empty() {
            resources.remove(scope);
        } else {
            resources.insert(scope.to_owned(), Value::Object(quantities));
        }
    }
    if resources != current_resources {
        patch.push(json!({"op":"add","path":format!("{path}/resources"),"value":resources}));
    }
    if patch.len() == 1 {
        return Ok(());
    }

    let mut command = kubectl(address, auth);
    command.args([
        "patch",
        kind,
        name,
        "-n",
        &plan.namespace,
        "--type=json",
        "--field-manager",
        "k1ss-workload-settings",
        "--patch-file",
        "/dev/stdin",
    ]);
    run_with_json(command, &json!(patch))
}
