use std::{
    io::Write,
    net::Ipv4Addr,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Plan,
    kubernetes::{MANAGER, OWNER, get, metadata},
};
use crate::{
    applications::secrets::Material,
    clusters::{distribution, kubernetes::kubectl},
};

fn name(id: Uuid) -> String {
    format!("secret-{}", id.simple())
}

pub(super) fn provision(address: Ipv4Addr, plan: &Plan, values: &[Material]) -> Result<()> {
    if plan.bindings.is_empty() {
        return Ok(());
    }
    ensure!(
        address == crate::network::CONTROLLER_ADDRESS,
        "Secret injection requires the local cluster agent"
    );
    ensure!(
        plan.bindings.iter().all(|needed| {
            values
                .iter()
                .any(|value| needed.secret == value.id && needed.version == value.version)
        }),
        "Required application secret material is unavailable"
    );
    let status = Command::new(distribution::cached_path(Path::new(crate::path::CACHE_DIR)))
        .args([
            "secrets-encrypt",
            "status",
            "--data-dir",
            crate::clusters::node::DATA_DIR,
            "--server",
            &format!("https://{address}:6443"),
        ])
        .env(
            "K3S_CONFIG_FILE",
            Path::new(crate::path::CONFIG_DIR).join("k3s/config.yaml"),
        )
        .output()?;
    ensure!(
        status.status.success()
            && String::from_utf8_lossy(&status.stdout)
                .lines()
                .any(|line| line.trim() == "Encryption Status: Enabled"),
        "K3s datastore secret encryption is required"
    );

    for value in values {
        let resource = name(value.id);
        let version = value.version.to_string();
        let mut meta = metadata(plan, &resource);
        meta["annotations"]["k1ss.dev/secret-version"] = json!(version);
        let mut verb = "create";
        if let Some(current) = get(address, &[], "secret", &resource, Some(&plan.namespace))? {
            ensure!(
                current["metadata"]["labels"][OWNER] == json!(plan.environment)
                    && current["metadata"]["labels"]["app.kubernetes.io/managed-by"] == MANAGER,
                "Kubernetes Secret belongs to another manager"
            );
            if current["metadata"]["annotations"]["k1ss.dev/secret-version"] == version
                && current["data"]["value"] == value.encoded
            {
                continue;
            }
            meta["resourceVersion"] = current["metadata"]["resourceVersion"].clone();
            verb = "replace";
        }
        let object = json!({
            "apiVersion":"v1","kind":"Secret","type":"Opaque","metadata":meta,
            "data":{"value":value.encoded}
        });
        let mut child = kubectl(address, &[])
            .args([verb, "-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut input = child
            .stdin
            .take()
            .context("Secret write pipe unavailable")?;
        let sent = serde_json::to_writer(&mut input, &object).is_ok() && input.flush().is_ok();
        drop(input);
        ensure!(
            child.wait()?.success() && sent,
            "Kubernetes rejected application secret delivery"
        );
    }
    Ok(())
}

const ANNOTATION: &str = "k1ss.dev/secret-versions";

pub(super) fn version(plan: &Plan, component: Uuid) -> Option<String> {
    let version = plan
        .bindings
        .iter()
        .filter(|binding| binding.component == component)
        .map(|binding| format!("{}:{}", binding.secret, binding.version))
        .collect::<Vec<_>>()
        .join(",");
    (!version.is_empty()).then_some(version)
}

pub(super) fn inject(plan: &Plan, component: Uuid, template: &mut Value) {
    let bindings = plan
        .bindings
        .iter()
        .filter(|binding| binding.component == component)
        .collect::<Vec<_>>();
    if bindings.is_empty() {
        return;
    }
    template["metadata"]["annotations"][ANNOTATION] = json!(version(plan, component));
    template["spec"]["containers"][0]["env"] = json!(
        bindings
            .iter()
            .map(|binding| json!({
                "name":binding.variable,
                "valueFrom":{"secretKeyRef":{"name":name(binding.secret),"key":"value"}}
            }))
            .collect::<Vec<_>>()
    );
}

pub(super) fn reconcile(
    address: Ipv4Addr,
    auth: &[&str],
    current: &Value,
    desired: &Value,
) -> Result<bool> {
    let previous = &current["spec"]["template"];
    let next = &desired["spec"]["template"];
    let current_version = &previous["metadata"]["annotations"][ANNOTATION];
    let next_version = &next["metadata"]["annotations"][ANNOTATION];
    if current_version.is_null() && next_version.is_null() {
        return Ok(false);
    }

    let containers = previous["spec"]["containers"]
        .as_array()
        .context("Missing workload containers")?;
    let (index, container) = containers
        .iter()
        .enumerate()
        .find(|(_, container)| container["name"] == "application")
        .context("Missing application container")?;
    let existing = container["env"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let desired_vars = next["spec"]["containers"][0]["env"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let managed = |item: &Value| {
        item["valueFrom"]["secretKeyRef"]["name"]
            .as_str()
            .and_then(|name| name.strip_prefix("secret-"))
            .is_some_and(|id| id.len() == 32 && Uuid::parse_str(id).is_ok())
            && item["valueFrom"]["secretKeyRef"]["key"] == "value"
    };

    let mut patch = vec![json!({
        "op":"test","path":"/metadata/resourceVersion","value":current["metadata"]["resourceVersion"]
    })];
    if current_version != next_version {
        let path = "/spec/template/metadata/annotations/k1ss.dev~1secret-versions";
        patch.push(if next_version.is_null() {
            json!({"op":"remove","path":path})
        } else if previous["metadata"]["annotations"].is_null() {
            json!({"op":"add","path":"/spec/template/metadata/annotations","value":{ (ANNOTATION):next_version }})
        } else {
            json!({"op":"add","path":path,"value":next_version})
        });
    }
    if !existing
        .iter()
        .filter(|item| managed(item))
        .eq(desired_vars)
    {
        let unrelated = existing.iter().filter(|item| !managed(item));
        ensure!(
            !unrelated.clone().any(|item| desired_vars
                .iter()
                .any(|expected| item["name"] == expected["name"])),
            "A secret binding conflicts with an externally managed environment variable"
        );
        let value = unrelated.chain(desired_vars).collect::<Vec<_>>();
        let path = format!("/spec/template/spec/containers/{index}/env");
        patch.push(json!({"op":"add","path":path,"value":value}));
    }
    if patch.len() == 1 {
        return Ok(false);
    }

    let kind = desired["kind"].as_str().context("Missing workload kind")?;
    let name = desired["metadata"]["name"]
        .as_str()
        .context("Missing workload name")?;
    let namespace = desired["metadata"]["namespace"]
        .as_str()
        .context("Missing workload namespace")?;
    let mut command = kubectl(address, auth);
    command.args([
        "patch",
        kind,
        name,
        "-n",
        namespace,
        "--type=json",
        "--field-manager",
        "k1ss-secret-bindings",
        "--patch-file",
        "/dev/stdin",
    ]);
    super::kubernetes::run_with_json(command, &json!(patch))?;
    Ok(true)
}
