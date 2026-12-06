use std::{collections::HashSet, net::Ipv4Addr};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::clusters::kubernetes::kubectl;

use super::{
    Plan,
    kubernetes::{MANAGER, OWNER, get, metadata, run_with_json, submit},
};
use crate::applications::volumes::Volume;

const CLASS: &str = "k1ss-local-retained";
const PROVISIONER: &str = "rancher.io/local-path";
const BINDING: &str = "WaitForFirstConsumer";

fn claim_name(volume: &Volume) -> String {
    format!("volume-{}", volume.id.simple())
}

pub(super) fn provision(address: Ipv4Addr, plan: &Plan, auth: &[&str]) -> Result<()> {
    if plan.volumes.is_empty() {
        return Ok(());
    }
    storage_class(address)?;
    for volume in &plan.volumes {
        let name = claim_name(volume);
        let capacity = match volume.size_mib {
            1_048_576 => "1Ti".to_owned(),
            amount if amount.is_multiple_of(1024) => format!("{}Gi", amount / 1024),
            amount => format!("{amount}Mi"),
        };
        if let Some(claim) = get(
            address,
            auth,
            "persistentvolumeclaim",
            &name,
            Some(&plan.namespace),
        )? {
            let spec = &claim["spec"];
            ensure!(
                claim["metadata"]["labels"][OWNER] == json!(plan.environment)
                    && claim["metadata"]["labels"]["app.kubernetes.io/managed-by"] == MANAGER
                    && claim["metadata"]["labels"]["k1ss.dev/volume"] == json!(volume.id)
                    && claim["metadata"]["deletionTimestamp"].is_null(),
                "Persistent volume claim {name} has a different owner or is being deleted"
            );
            ensure!(
                spec["storageClassName"] == CLASS
                    && spec["accessModes"] == json!(["ReadWriteOnce"])
                    && spec["resources"]["requests"]["storage"] == capacity,
                "Persistent volume claim {name} has incompatible storage settings"
            );
            if let Some(bound) = spec["volumeName"].as_str().filter(|name| !name.is_empty()) {
                let persistent = get(address, &[], "persistentvolume", bound, None)?;
                ensure!(
                    persistent.is_some_and(
                        |volume| volume["spec"]["persistentVolumeReclaimPolicy"] == "Retain"
                    ),
                    "Bound volume {bound} does not have a Retain policy"
                );
            }
            continue;
        }
        ensure_unclaimed(address, &plan.namespace, &name)?;
        let mut meta = metadata(plan, &name);
        meta["labels"]["k1ss.dev/volume"] = json!(volume.id);
        submit(
            address,
            auth,
            &json!({
                "apiVersion":"v1", "kind":"PersistentVolumeClaim", "metadata":meta,
                "spec":{
                    "storageClassName":CLASS, "accessModes":["ReadWriteOnce"],
                    "resources":{"requests":{"storage":capacity}}
                }
            }),
            false,
        )?;
    }
    Ok(())
}

fn ensure_unclaimed(address: Ipv4Addr, namespace: &str, name: &str) -> Result<()> {
    let output = kubectl(address, &["get", "persistentvolumes", "-o", "json"]).output()?;
    ensure!(
        output.status.success(),
        "Cannot check for an existing retained volume"
    );
    let list: Value = serde_json::from_slice(&output.stdout)?;
    let Some(items) = list["items"].as_array() else {
        anyhow::bail!("Kubernetes did not return a persistent volume inventory");
    };
    ensure!(
        !items.iter().any(|item| {
            let claim = &item["spec"]["claimRef"];
            claim["namespace"] == namespace && claim["name"] == name
        }),
        "A retained volume already references {namespace}/{name}; recover the original claim before deploying"
    );
    Ok(())
}

fn storage_class(address: Ipv4Addr) -> Result<()> {
    if let Some(class) = get(address, &[], "storageclass", CLASS, None)? {
        ensure!(
            class["metadata"]["labels"]["app.kubernetes.io/managed-by"] == MANAGER
                && class["provisioner"] == PROVISIONER
                && class["volumeBindingMode"] == BINDING
                && class["reclaimPolicy"] == "Retain"
                && class["parameters"]
                    .as_object()
                    .is_none_or(|parameters| parameters.is_empty()),
            "StorageClass {CLASS} is incompatible with retained local volumes"
        );
        return Ok(());
    }
    submit(
        address,
        &[],
        &json!({
            "apiVersion":"storage.k8s.io/v1", "kind":"StorageClass",
            "metadata":{"name":CLASS,"labels":{"app.kubernetes.io/managed-by":MANAGER}},
            "provisioner":PROVISIONER, "volumeBindingMode":BINDING, "reclaimPolicy":"Retain"
        }),
        false,
    )
}

pub(super) fn mount(plan: &Plan, workload: Uuid, template: &mut Value) {
    let volumes = plan
        .volumes
        .iter()
        .filter_map(|volume| {
            volume
                .mount
                .as_ref()
                .filter(|mount| mount.component_id == workload)
                .map(|mount| (volume, mount))
        })
        .collect::<Vec<_>>();
    if volumes.is_empty() {
        return;
    }
    template["spec"]["securityContext"]["fsGroup"] = json!(1000);
    template["spec"]["volumes"] = json!(
        volumes
            .iter()
            .map(|(volume, _)| {
                let name = claim_name(volume);
                json!({"name":name,"persistentVolumeClaim":{"claimName":name}})
            })
            .collect::<Vec<_>>()
    );
    template["spec"]["containers"][0]["volumeMounts"] = json!(
        volumes
            .iter()
            .map(|(volume, mount)| {
                let mut item = json!({"name":claim_name(volume),"mountPath":mount.path});
                if mount.read_only {
                    item["readOnly"] = json!(true);
                }
                item
            })
            .collect::<Vec<_>>()
    );
}

pub(super) fn reconcile_mounts(
    address: Ipv4Addr,
    auth: &[&str],
    plan: &Plan,
    name: &str,
    current: &Value,
    desired: &Value,
) -> Result<()> {
    use anyhow::Context;

    if plan.volumes.is_empty() {
        return Ok(());
    }
    let names = plan.volumes.iter().map(claim_name).collect::<HashSet<_>>();
    let current_spec = &current["spec"]["template"]["spec"];
    let desired_spec = &desired["spec"]["template"]["spec"];
    let containers = current_spec["containers"]
        .as_array()
        .context("Missing StatefulSet containers")?;
    let (index, container) = containers
        .iter()
        .enumerate()
        .find(|(_, container)| container["name"] == "application")
        .context("Missing application container")?;

    let volumes = storage_items(&current_spec["volumes"], &desired_spec["volumes"], &names);
    let mounts = storage_items(
        &container["volumeMounts"],
        &desired_spec["containers"][0]["volumeMounts"],
        &names,
    );

    let mut patch = vec![json!({
        "op":"test","path":"/metadata/resourceVersion","value":current["metadata"]["resourceVersion"]
    })];
    if let Some(volumes) = volumes {
        patch.push(json!({"op":"add","path":"/spec/template/spec/volumes","value":volumes}));
    }
    if let Some(mounts) = mounts {
        patch.push(json!({
            "op":"add","path":format!("/spec/template/spec/containers/{index}/volumeMounts"),"value":mounts
        }));
    }
    if patch.len() == 1 {
        return Ok(());
    }

    let mut command = kubectl(address, auth);
    command.args([
        "patch",
        "statefulset",
        name,
        "-n",
        &plan.namespace,
        "--type=json",
        "--field-manager",
        "k1ss-volume-mounts",
        "--patch-file",
        "/dev/stdin",
    ]);
    run_with_json(command, &json!(patch))
}

fn storage_items(current: &Value, desired: &Value, names: &HashSet<String>) -> Option<Vec<Value>> {
    let current = current.as_array().map(Vec::as_slice).unwrap_or_default();
    let desired = desired.as_array().map(Vec::as_slice).unwrap_or_default();
    let managed = |item: &Value| {
        item["name"]
            .as_str()
            .is_some_and(|name| names.contains(name))
    };
    if current.iter().filter(|item| managed(item)).eq(desired) {
        return None;
    }
    Some(
        current
            .iter()
            .filter(|item| !managed(item))
            .chain(desired)
            .cloned()
            .collect(),
    )
}
