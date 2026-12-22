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
const VARIABLES: &str = "k1ss.dev/variables";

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

pub(super) fn variable_names(plan: &Plan, component: Uuid) -> Option<String> {
    let names = plan
        .variables
        .iter()
        .filter(|variable| variable.component == component)
        .map(|variable| variable.name.as_str())
        .collect::<Vec<_>>()
        .join(",");
    (!names.is_empty()).then_some(names)
}

pub(super) fn inject(plan: &Plan, component: Uuid, template: &mut Value) {
    let bindings = plan
        .bindings
        .iter()
        .filter(|binding| binding.component == component)
        .map(|binding| {
            json!({
                "name":binding.variable,
                "valueFrom":{"secretKeyRef":{"name":name(binding.secret),"key":"value"}}
            })
        });
    let variables = plan
        .variables
        .iter()
        .filter(|variable| variable.component == component)
        .map(|variable| {
            if variable.value.is_empty() {
                json!({"name":variable.name})
            } else {
                json!({"name":variable.name,"value":variable.value})
            }
        });
    let env = bindings.chain(variables).collect::<Vec<_>>();
    if env.is_empty() {
        return;
    }
    if let Some(version) = version(plan, component) {
        template["metadata"]["annotations"][ANNOTATION] = json!(version);
    }
    if let Some(names) = variable_names(plan, component) {
        template["metadata"]["annotations"][VARIABLES] = json!(names);
    }
    template["spec"]["containers"][0]["env"] = json!(env);
}

pub(super) fn reconcile(
    address: Ipv4Addr,
    auth: &[&str],
    current: &Value,
    desired: &Value,
) -> Result<bool> {
    let Some(patch) = patch(current, desired)? else {
        return Ok(false);
    };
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

fn patch(current: &Value, desired: &Value) -> Result<Option<Vec<Value>>> {
    let previous = &current["spec"]["template"];
    let next = &desired["spec"]["template"];
    let keys = [ANNOTATION, VARIABLES];
    if keys.iter().all(|key| {
        previous["metadata"]["annotations"][key].is_null()
            && next["metadata"]["annotations"][key].is_null()
    }) {
        return Ok(None);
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
    let plain = previous["metadata"]["annotations"][VARIABLES]
        .as_str()
        .map(|names| names.split(',').collect::<Vec<_>>())
        .unwrap_or_default();
    let managed = |item: &Value| {
        let secret = item["valueFrom"]["secretKeyRef"]["name"]
            .as_str()
            .and_then(|name| name.strip_prefix("secret-"))
            .is_some_and(|id| id.len() == 32 && Uuid::parse_str(id).is_ok())
            && item["valueFrom"]["secretKeyRef"]["key"] == "value";
        secret
            || item["valueFrom"].is_null()
                && item["name"]
                    .as_str()
                    .is_some_and(|name| plain.contains(&name))
    };

    let mut patch = vec![json!({
        "op":"test","path":"/metadata/resourceVersion","value":current["metadata"]["resourceVersion"]
    })];
    let mut annotations = !previous["metadata"]["annotations"].is_null();
    for key in keys {
        let current_value = &previous["metadata"]["annotations"][key];
        let next_value = &next["metadata"]["annotations"][key];
        if current_value == next_value {
            continue;
        }
        let path = format!(
            "/spec/template/metadata/annotations/{}",
            key.replace('~', "~0").replace('/', "~1")
        );
        patch.push(if next_value.is_null() {
            json!({"op":"remove","path":path})
        } else if !annotations {
            annotations = true;
            json!({"op":"add","path":"/spec/template/metadata/annotations","value":{ (key):next_value }})
        } else {
            json!({"op":"add","path":path,"value":next_value})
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
    Ok((patch.len() > 1).then_some(patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workload(annotations: Value, env: Value) -> Value {
        let mut template = json!({"spec":{"containers":[{"name":"application","env":env}]}});
        if !annotations.is_null() {
            template["metadata"]["annotations"] = annotations;
        }
        json!({"metadata":{"resourceVersion":"7"},"spec":{"template":template}})
    }

    #[test]
    fn workload_without_managed_entries_needs_no_patch() -> Result<()> {
        let current = workload(Value::Null, json!([{"name":"EXTERNAL","value":"kept"}]));
        let desired = workload(Value::Null, Value::Null);
        assert!(patch(&current, &desired)?.is_none());
        Ok(())
    }

    #[test]
    fn plain_variables_are_added_then_removed_without_touching_external_ones() -> Result<()> {
        let external = json!({"name":"EXTERNAL","value":"kept"});
        let mode = json!({"name":"MODE","value":"production"});
        let before = workload(Value::Null, json!([external]));
        let with_mode = workload(json!({"k1ss.dev/variables":"MODE"}), json!([mode]));
        let added = patch(&before, &with_mode)?.context("Expected a patch")?;
        assert!(added.contains(&json!({"op":"add","path":"/spec/template/metadata/annotations","value":{"k1ss.dev/variables":"MODE"}})));
        assert!(added.contains(&json!({"op":"add","path":"/spec/template/spec/containers/0/env","value":[external, mode]})));

        let deployed = workload(
            json!({"k1ss.dev/variables":"MODE"}),
            json!([external, mode]),
        );
        assert!(patch(&deployed, &with_mode)?.is_none());

        let removed =
            patch(&deployed, &workload(Value::Null, Value::Null))?.context("Expected a patch")?;
        assert!(removed.contains(
            &json!({"op":"remove","path":"/spec/template/metadata/annotations/k1ss.dev~1variables"})
        ));
        assert!(removed.contains(
            &json!({"op":"add","path":"/spec/template/spec/containers/0/env","value":[external]})
        ));
        Ok(())
    }

    #[test]
    fn plain_variable_cannot_take_over_an_external_one() {
        let current = workload(Value::Null, json!([{"name":"MODE","value":"manual"}]));
        let desired = workload(
            json!({"k1ss.dev/variables":"MODE"}),
            json!([{"name":"MODE","value":"production"}]),
        );
        assert!(patch(&current, &desired).is_err());
    }
}
