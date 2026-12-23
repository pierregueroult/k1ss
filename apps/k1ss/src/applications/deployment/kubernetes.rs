use std::{
    io::{Seek, Write},
    net::Ipv4Addr,
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Action, Kind, Plan, Workload};
use crate::clusters::kubernetes::kubectl;

pub(super) const OWNER: &str = "k1ss.dev/environment";
pub(super) const MANAGER: &str = "k1ss-applications";

fn labels(plan: &Plan) -> Value {
    json!({ (OWNER): plan.environment, "app.kubernetes.io/managed-by": MANAGER })
}

fn name(workload: &Workload) -> String {
    format!("component-{}", workload.id.simple())
}

fn kind(workload: &Workload) -> &'static str {
    match workload.kind {
        Kind::Service => "Deployment",
        Kind::Stateful => "StatefulSet",
    }
}

pub(super) fn metadata(plan: &Plan, resource: &str) -> Value {
    json!({"name": resource, "namespace": plan.namespace, "labels": labels(plan)})
}

pub(super) fn apply(
    address: Ipv4Addr,
    plan: &Plan,
    materials: &[crate::applications::secrets::Material],
    routes: Option<&[crate::applications::routes::ActiveRoute]>,
) -> Result<()> {
    ensure!(
        plan.workloads.iter().all(|workload| {
            workload
                .image
                .split_once('@')
                .is_some_and(|(_, digest)| super::registry::valid_digest(digest))
        }),
        "Workload image must use a pinned digest"
    );
    owned(address, plan, &[], &namespace(plan))?;
    for item in bootstrap(plan) {
        owned(address, plan, &[], &item)?;
    }

    let user = format!("--as=system:serviceaccount:{}:{MANAGER}", plan.namespace);
    let args = [user.as_str()];
    owned(address, plan, &args, &default_isolation(plan))?;

    super::runtime_secrets::provision(address, plan, materials)?;
    super::networking::apply(address, plan, &args)?;
    if let Some(routes) = routes {
        super::exposure::apply(address, plan, &args, routes)?;
    }
    if !plan.volumes.is_empty() {
        for resource in storage_permissions(plan) {
            owned(address, plan, &[], &resource)?;
        }
        super::storage::provision(address, plan, &args)?;
    }

    for workload in &plan.workloads {
        if workload.kind == Kind::Stateful {
            owned(address, plan, &args, &stateful_service(plan, workload))?;
        }
        owned(address, plan, &args, &workload_resource(plan, workload))?;
    }
    Ok(())
}

fn namespace(plan: &Plan) -> Value {
    let mut namespace = json!({
        "apiVersion": "v1", "kind": "Namespace",
        "metadata": {"name": plan.namespace, "labels": labels(plan)}
    });
    namespace["metadata"]["labels"]["pod-security.kubernetes.io/enforce"] = json!("restricted");
    namespace
}

fn default_isolation(plan: &Plan) -> Value {
    json!({
        "apiVersion":"networking.k8s.io/v1", "kind":"NetworkPolicy",
        "metadata":metadata(plan, "default-isolation"),
        "spec":{
            "podSelector":{}, "policyTypes":["Ingress","Egress"],
            "egress":[{
                "to":[{
                    "namespaceSelector":{"matchLabels":{"kubernetes.io/metadata.name":"kube-system"}},
                    "podSelector":{"matchLabels":{"k8s-app":"kube-dns"}}
                }],
                "ports":[{"protocol":"UDP","port":53},{"protocol":"TCP","port":53}]
            }]
        }
    })
}

fn stateful_service(plan: &Plan, workload: &Workload) -> Value {
    json!({
        "apiVersion":"v1", "kind":"Service", "metadata":metadata(plan, &name(workload)),
        "spec":{"clusterIP":"None","selector":{"k1ss.dev/component":workload.id}}
    })
}

fn bootstrap(plan: &Plan) -> [Value; 6] {
    [
        json!({"apiVersion":"v1","kind":"ServiceAccount","metadata":metadata(plan, MANAGER),"automountServiceAccountToken":false}),
        json!({"apiVersion":"v1","kind":"ServiceAccount","metadata":metadata(plan, "k1ss-workload"),"automountServiceAccountToken":false}),
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"Role","metadata":metadata(plan, MANAGER),
            "rules":[
                {"apiGroups":["apps"],"resources":["deployments","statefulsets"],"verbs":["get","create","patch"]},
                {"apiGroups":[""],"resources":["services"],"verbs":["get","create","patch"]},
                {"apiGroups":["networking.k8s.io"],"resources":["networkpolicies"],"verbs":["get","create","patch"]},
                {"apiGroups":["networking.k8s.io"],"resources":["ingresses"],"verbs":["get","list","create","patch","delete"]},
                {"apiGroups":["networking.k8s.io"],"resources":["networkpolicies"],
                    "resourceNames":[super::exposure::PUBLIC_ROUTES, super::exposure::ACME_SOLVERS],"verbs":["delete"]},
                {"apiGroups":["traefik.io"],"resources":["middlewares"],"verbs":["create"]},
                {"apiGroups":["traefik.io"],"resources":["middlewares"],
                    "resourceNames":[super::exposure::HTTPS_REDIRECT],"verbs":["get","patch","delete"]}
            ]
        }),
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"RoleBinding","metadata":metadata(plan, MANAGER),
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"Role","name":MANAGER},
            "subjects":[{"kind":"ServiceAccount","name":MANAGER,"namespace":plan.namespace}]
        }),
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"Role","metadata":metadata(plan, "k1ss-endpoint-cleanup"),
            "rules":[{"apiGroups":[""],"resources":["services"],"verbs":["list","delete"]}]
        }),
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"RoleBinding","metadata":metadata(plan, "k1ss-endpoint-cleanup"),
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"Role","name":"k1ss-endpoint-cleanup"},
            "subjects":[{"kind":"ServiceAccount","name":MANAGER,"namespace":plan.namespace}]
        }),
    ]
}

fn storage_permissions(plan: &Plan) -> [Value; 2] {
    [
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"Role","metadata":metadata(plan, "k1ss-persistent-volumes"),
            "rules":[{"apiGroups":[""],"resources":["persistentvolumeclaims"],"verbs":["get","create"]}]
        }),
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"RoleBinding","metadata":metadata(plan, "k1ss-persistent-volumes"),
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"Role","name":"k1ss-persistent-volumes"},
            "subjects":[{"kind":"ServiceAccount","name":MANAGER,"namespace":plan.namespace}]
        }),
    ]
}

fn workload_resource(plan: &Plan, workload: &Workload) -> Value {
    let mut resources = json!({});
    if let Some(cpu) = workload.cpu_millis {
        let amount = json!(format!("{cpu}m"));
        resources["requests"]["cpu"] = amount.clone();
        resources["limits"]["cpu"] = amount;
    }
    if let Some(memory) = workload.memory_mib {
        let amount = json!(format!("{memory}Mi"));
        resources["requests"]["memory"] = amount.clone();
        resources["limits"]["memory"] = amount;
    }
    let mut container = json!({
        "name": "application", "image": workload.image, "resources": resources,
        "securityContext": {"allowPrivilegeEscalation":false, "capabilities":{"drop":["ALL"]}}
    });
    if let Some(probe) = &workload.readiness {
        container["readinessProbe"] = json!({"httpGet":{"port":probe.port,"path":probe.path}});
    }
    let selector = json!({"k1ss.dev/component":workload.id});
    let mut pod_labels = labels(plan);
    pod_labels["k1ss.dev/component"] = json!(workload.id);
    let mut object = json!({
        "apiVersion":"apps/v1", "kind":kind(workload), "metadata":metadata(plan, &name(workload)),
        "spec":{
            "replicas":plan.replicas(workload), "selector":{"matchLabels":selector},
            "template":{
                "metadata":{"labels":pod_labels},
                "spec":{
                    "serviceAccountName":"k1ss-workload", "automountServiceAccountToken":false,
                    "securityContext":{"runAsNonRoot":true,"seccompProfile":{"type":"RuntimeDefault"}},
                    "containers":[container]
                }
            }
        }
    });
    if workload.kind == Kind::Stateful {
        object["spec"]["serviceName"] = json!(name(workload));
    }
    super::storage::mount(plan, workload.id, &mut object["spec"]["template"]);
    super::runtime_secrets::inject(plan, workload.id, &mut object["spec"]["template"]);
    if let Some(postgres) = &workload.postgres {
        postgres_settings(postgres, &mut object["spec"]["template"]["spec"]);
    }
    object
}

/// Runs the official image as its `postgres` account, which owns the data
/// directory it creates under the volume, and reports ready once the server
/// accepts connections. Every other workload keeps the rendering it had.
fn postgres_settings(postgres: &crate::applications::postgres::PostgresRuntime, pod: &mut Value) {
    use crate::applications::postgres::UID;

    let context = &mut pod["securityContext"];
    context["runAsUser"] = json!(UID);
    context["runAsGroup"] = json!(UID);
    context["fsGroup"] = json!(UID);
    // One second, the default, is too tight for a busy node.
    pod["containers"][0]["readinessProbe"] = json!({
        "exec":{"command":[
            "pg_isready", "-U", postgres.user, "-d", postgres.database, "-h", "127.0.0.1"
        ]},
        "timeoutSeconds":5
    });
}

pub(super) fn owned(address: Ipv4Addr, plan: &Plan, auth: &[&str], object: &Value) -> Result<()> {
    let kind = object["kind"].as_str().context("Missing resource kind")?;
    let name = object["metadata"]["name"]
        .as_str()
        .context("Missing resource name")?;
    let namespace = object["metadata"]["namespace"].as_str();
    if let Some(current) = get(address, auth, kind, name, namespace)? {
        ensure!(
            current["metadata"]["labels"][OWNER] == json!(plan.environment)
                && current["metadata"]["labels"]["app.kubernetes.io/managed-by"] == MANAGER,
            "Kubernetes resource {kind}/{name} belongs to another manager"
        );
        if matches!(kind, "StatefulSet" | "Deployment") {
            let patched = super::runtime_secrets::reconcile(address, auth, &current, object)?;
            if kind == "StatefulSet" {
                let current = if patched {
                    get(address, auth, kind, name, namespace)?
                        .context("StatefulSet changed during deployment")?
                } else {
                    current
                };
                super::storage::reconcile_mounts(address, auth, plan, name, &current, object)?;
            }
            super::workload_update::apply(address, auth, plan, object)?;
        }
        submit(address, auth, object, true)?;
    } else {
        submit(address, auth, object, false)?;
    }
    Ok(())
}

pub(super) fn get(
    address: Ipv4Addr,
    auth: &[&str],
    kind: &str,
    name: &str,
    namespace: Option<&str>,
) -> Result<Option<Value>> {
    let mut command = kubectl(address, auth);
    command.args(["get", kind, name, "--ignore-not-found", "-o", "json"]);
    if let Some(namespace) = namespace {
        command.args(["-n", namespace]);
    }
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "Cannot read Kubernetes resource {kind}/{name}"
    );
    if output.stdout.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&output.stdout)?))
}

pub(super) fn submit(address: Ipv4Addr, auth: &[&str], object: &Value, exists: bool) -> Result<()> {
    let mut command = kubectl(address, auth);
    if exists {
        command.args(["apply", "--server-side"]);
        if takes_over(object) {
            command.arg("--force-conflicts");
        }
    } else {
        command.arg("create");
    }
    command.args(["--field-manager", MANAGER, "-f", "-"]);
    run_with_json(command, object)
}

/// Whether an update must take over the fields that the `create` of the same
/// object recorded under this manager: `kubectl create --field-manager`
/// records an `Update` entry, which server-side apply treats as another
/// manager, so changing an atomic list such as the rules of a Role, the
/// rules of an Ingress or the ports of a policy would otherwise conflict.
/// Only objects whose whole content k1ss writes are taken over; the
/// workloads keep their conflict checks.
fn takes_over(object: &Value) -> bool {
    object["kind"] == "Role"
        || object["metadata"]["labels"]["k1ss.dev/resource"] == super::exposure::PUBLIC_ROUTE
}

pub(super) fn run_with_json(mut command: std::process::Command, object: &Value) -> Result<()> {
    let mut input = tempfile::tempfile()?;
    serde_json::to_writer(&mut input, object)?;
    input.flush()?;
    input.rewind()?;
    let output = command.stdin(Stdio::from(input)).output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

pub(super) fn scale(address: Ipv4Addr, plan: &Plan) -> Result<()> {
    for object in [
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"Role","metadata":metadata(plan, "k1ss-lifecycle-observation"),
            "rules":[{"apiGroups":[""],"resources":["pods"],"verbs":["list"]}]
        }),
        json!({
            "apiVersion":"rbac.authorization.k8s.io/v1","kind":"RoleBinding","metadata":metadata(plan, "k1ss-lifecycle-observation"),
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"Role","name":"k1ss-lifecycle-observation"},
            "subjects":[{"kind":"ServiceAccount","name":MANAGER,"namespace":plan.namespace}]
        }),
    ] {
        owned(address, plan, &[], &object)?;
    }

    let user = format!("--as=system:serviceaccount:{}:{MANAGER}", plan.namespace);
    for workload in &plan.workloads {
        let kind = kind(workload);
        let name = name(workload);
        let current = get(address, &[&user], kind, &name, Some(&plan.namespace))?
            .context("A managed workload is missing")?;
        ensure!(
            current["metadata"]["labels"][OWNER] == json!(plan.environment)
                && current["metadata"]["labels"]["app.kubernetes.io/managed-by"] == MANAGER,
            "Kubernetes resource {kind}/{name} belongs to another manager"
        );
        if plan.action == Action::Resume {
            ensure!(
                matches_release(&current, plan, workload),
                "The workload has drifted from its release"
            );
        }
        let replicas = plan.replicas(workload);
        if current["spec"]["replicas"] == replicas {
            continue;
        }
        let version = current["metadata"]["resourceVersion"]
            .as_str()
            .context("Workload resource version is missing")?;
        let mut command = kubectl(address, &[&user]);
        command.args([
            "patch",
            kind,
            &name,
            "-n",
            &plan.namespace,
            "--type=merge",
            "--field-manager",
            MANAGER,
            "--patch-file",
            "/dev/stdin",
        ]);
        run_with_json(
            command,
            &json!({
                "metadata":{"resourceVersion":version}, "spec":{"replicas":replicas}
            }),
        )?;
    }
    Ok(())
}

fn matches_release(current: &Value, plan: &Plan, workload: &Workload) -> bool {
    let template = &current["spec"]["template"];
    let image_matches = template["spec"]["containers"]
        .as_array()
        .is_some_and(|containers| {
            containers.iter().any(|container| {
                container["name"] == "application" && container["image"] == workload.image
            })
        });
    image_matches
        && template["metadata"]["annotations"]["k1ss.dev/secret-versions"]
            == json!(super::runtime_secrets::version(plan, workload.id))
        && template["metadata"]["annotations"]["k1ss.dev/variables"]
            == json!(super::runtime_secrets::variable_names(plan, workload.id))
}

fn pods_terminated(address: Ipv4Addr, plan: &Plan, user: &str) -> bool {
    let selector = format!(
        "{OWNER}={},app.kubernetes.io/managed-by={MANAGER}",
        plan.environment
    );
    kubectl(address, &[user])
        .args([
            "get",
            "pods",
            "-n",
            &plan.namespace,
            "-l",
            &selector,
            "-o",
            "json",
        ])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| serde_json::from_slice::<Value>(&output.stdout).ok())
        .is_some_and(|list| list["items"].as_array().is_some_and(Vec::is_empty))
}

pub(super) fn ready(address: Ipv4Addr, plan: &Plan) -> bool {
    let user = format!("--as=system:serviceaccount:{}:{MANAGER}", plan.namespace);
    (!plan.suspended || pods_terminated(address, plan, &user))
        && plan.workloads.iter().all(|workload| {
            get(
                address,
                &[&user],
                kind(workload),
                &name(workload),
                Some(&plan.namespace),
            )
            .ok()
            .flatten()
            .is_some_and(|current| {
                let generation = current["metadata"]["generation"].as_u64();
                let observed = current["status"]["observedGeneration"].as_u64();
                let replicas = u64::from(plan.replicas(workload));
                let status = &current["status"];
                current["metadata"]["labels"][OWNER] == json!(plan.environment)
                    && (plan.action == Action::Suspend || matches_release(&current, plan, workload))
                    && current["spec"]["replicas"] == replicas
                    && generation.is_some()
                    && generation == observed
                    && status["replicas"].as_u64().unwrap_or_default() == replicas
                    && status["readyReplicas"].as_u64().unwrap_or_default() == replicas
                    && status["updatedReplicas"].as_u64().unwrap_or_default() == replicas
                    && (workload.kind != Kind::Service
                        || status["availableReplicas"].as_u64().unwrap_or_default() == replicas)
            })
        })
}

pub(super) fn api_available(address: Ipv4Addr) -> bool {
    kubectl(address, &["get", "--raw=/readyz"])
        .output()
        .is_ok_and(|output| output.status.success())
}

pub(super) fn drifted(address: Ipv4Addr, plan: &Plan) -> Result<bool> {
    let identity = format!("--as=system:serviceaccount:{}:{MANAGER}", plan.namespace);
    for workload in &plan.workloads {
        let Some(actual) = get(
            address,
            &[&identity],
            kind(workload),
            &name(workload),
            Some(&plan.namespace),
        )?
        else {
            return Ok(true);
        };
        if actual["metadata"]["labels"][OWNER] != json!(plan.environment)
            || actual["metadata"]["labels"]["app.kubernetes.io/managed-by"] != MANAGER
        {
            continue;
        }
        if !matches_release(&actual, plan, workload)
            || actual["spec"]["replicas"] != plan.replicas(workload)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRE_LOT3_PLAN: &str = include_str!("../testdata/pre-lot3-plan.json");
    /// What the code rendered from `PRE_LOT3_PLAN` before public routes
    /// existed, captured at 2601e0c.
    const PRE_LOT3_MANIFESTS: &str = include_str!("../testdata/pre-lot3-manifests.json");
    const PRE_LOT2_PLAN: &str = include_str!("../testdata/pre-lot2-plan.json");

    /// Every object [`apply`] renders from the plan alone, in its order; the
    /// Secrets and volume claims depend on the cluster.
    fn objects(plan: &Plan, routes: &[crate::applications::routes::ActiveRoute]) -> Vec<Value> {
        let mut items = vec![namespace(plan)];
        items.extend(bootstrap(plan));
        items.push(default_isolation(plan));
        items.extend(super::super::networking::policies(plan));
        items.extend(super::super::networking::endpoint_services(plan));
        items.extend(super::super::exposure::middlewares(plan, routes));
        items.extend(super::super::exposure::ingresses(plan, routes));
        items.extend(super::super::exposure::policies(plan, routes));
        if !plan.volumes.is_empty() {
            items.extend(storage_permissions(plan));
        }
        for workload in &plan.workloads {
            if workload.kind == Kind::Stateful {
                items.push(stateful_service(plan, workload));
            }
            items.push(workload_resource(plan, workload));
        }
        items
    }

    #[test]
    fn an_environment_without_routes_renders_what_it_did_before_lot3() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PRE_LOT3_PLAN)?;
        assert_eq!(serde_json::to_string(&plan)?, PRE_LOT3_PLAN.trim_end());
        let mut expected: Vec<Value> = serde_json::from_str(PRE_LOT3_MANIFESTS)?;
        // The one change: the manager Role may manage the route Ingresses and
        // the redirect Middleware and delete the two route policies, so that
        // removed routes are cleaned up.
        let role = expected
            .iter_mut()
            .find(|item| item["kind"] == "Role" && item["metadata"]["name"] == MANAGER)
            .expect("manager Role");
        let rules = role["rules"].as_array_mut().expect("rules");
        rules.push(
            json!({"apiGroups":["networking.k8s.io"],"resources":["ingresses"],
            "verbs":["get","list","create","patch","delete"]}),
        );
        rules.push(
            json!({"apiGroups":["networking.k8s.io"],"resources":["networkpolicies"],
            "resourceNames":["public-routes","acme-solvers"],"verbs":["delete"]}),
        );
        rules.extend(redirect_rules());
        assert_eq!(objects(&plan, &[]), expected);
        Ok(())
    }

    #[test]
    fn only_roles_and_public_route_objects_take_over_their_create() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PRE_LOT3_PLAN)?;
        let plain = objects(&plan, &[]);
        let taken = plain
            .iter()
            .filter(|item| takes_over(item))
            .map(|item| item["metadata"]["name"].as_str().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(
            taken,
            [MANAGER, "k1ss-endpoint-cleanup", "k1ss-persistent-volumes"]
        );
        let route: crate::applications::routes::ActiveRoute = serde_json::from_value(json!({
            "route": {"id": "5bde05c7-a0bb-40a1-b1b2-beff7f7ec279",
                "endpointId": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
                "hostname": "reservations.hotel-vaulnaire.test", "path": "/"},
            "port": 8080, "service": "endpoint-a1b2c3d4e5f64a7b8c9d0e1f2a3b4c5d"
        }))?;
        let exposed = objects(&plan, &[route]);
        assert_eq!(exposed.iter().filter(|item| takes_over(item)).count(), 8);
        Ok(())
    }

    /// The Role rules that manage the redirect Middleware.
    fn redirect_rules() -> [Value; 2] {
        [
            json!({"apiGroups":["traefik.io"],"resources":["middlewares"],
                "verbs":["create"]}),
            json!({"apiGroups":["traefik.io"],"resources":["middlewares"],
                "resourceNames":["k1ss-https"],"verbs":["get","patch","delete"]}),
        ]
    }

    #[test]
    fn the_manager_role_manages_ingresses() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PRE_LOT3_PLAN)?;
        let role = bootstrap(&plan)
            .into_iter()
            .find(|item| item["kind"] == "Role" && item["metadata"]["name"] == MANAGER)
            .expect("manager Role");
        assert!(role["rules"].as_array().expect("rules").contains(&json!({
            "apiGroups":["networking.k8s.io"],"resources":["ingresses"],
            "verbs":["get","list","create","patch","delete"]
        })));
        Ok(())
    }
    const PRE_LOT4_PLAN: &str = include_str!("../testdata/pre-lot4-plan.json");
    /// What the code rendered from `PRE_LOT4_PLAN` with one public route
    /// before PostgreSQL components existed, captured at 2bc397a.
    const PRE_LOT4_MANIFESTS: &str = include_str!("../testdata/pre-lot4-manifests.json");

    #[test]
    fn a_plan_without_postgres_renders_what_it_did_before_lot4() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PRE_LOT4_PLAN)?;
        let serialized = serde_json::to_string(&plan)?;
        assert_eq!(serialized, PRE_LOT4_PLAN.trim_end());
        assert!(!serialized.contains("postgres"));
        let route: crate::applications::routes::ActiveRoute = serde_json::from_value(json!({
            "route": {"id": "5bde05c7-a0bb-40a1-b1b2-beff7f7ec279",
                "endpointId": "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
                "hostname": "reservations.hotel-brumelonde.test", "path": "/"},
            "port": 8080, "service": "endpoint-a1b2c3d4e5f64a7b8c9d0e1f2a3b4c5d"
        }))?;
        let mut expected: Vec<Value> = serde_json::from_str(PRE_LOT4_MANIFESTS)?;
        // The one change: the plain HTTP redirect of the route, its
        // Middleware before the Ingresses and the Role rules that manage it.
        let rendered = objects(&plan, &[route]);
        let role = expected
            .iter_mut()
            .find(|item| item["kind"] == "Role" && item["metadata"]["name"] == MANAGER)
            .expect("manager Role");
        role["rules"]
            .as_array_mut()
            .expect("rules")
            .extend(redirect_rules());
        let ingress = expected
            .iter()
            .position(|item| item["kind"] == "Ingress")
            .expect("route Ingress");
        let added = |kind: &str, name: &str| {
            rendered
                .iter()
                .find(|item| item["kind"] == kind && item["metadata"]["name"] == name)
                .cloned()
                .expect("rendered")
        };
        expected.insert(
            ingress + 1,
            added("Ingress", "route-5bde05c7a0bb40a1b1b2beff7f7ec279-http"),
        );
        expected.insert(ingress, added("Middleware", "k1ss-https"));
        assert_eq!(rendered, expected);
        Ok(())
    }

    /// A PostgreSQL component `db` with its data volume and its password
    /// secret, as saved, in environment `environment`.
    fn postgres_configuration(
        db: uuid::Uuid,
        environment: uuid::Uuid,
        secret: uuid::Uuid,
    ) -> anyhow::Result<crate::applications::Configuration> {
        Ok(serde_json::from_value(json!({
            "name": "Hôtel Vaulnaire", "description": "",
            "components": [{"id": db, "name": "db", "kind": "stateful", "image": null,
                "replicas": 1, "postgres": {"version": 17, "database": "vaulnaire",
                "user": "reservations", "passwordSecretId": secret}}],
            "environments": [{"id": environment, "name": "Production",
                "clusterId": uuid::Uuid::new_v4(), "namespace": "vaulnaire", "overrides": {}}],
            "volumes": [{"id": uuid::Uuid::new_v4(), "name": "data", "sizeMib": 1024,
                "mount": {"componentId": db, "path": "/var/lib/postgresql/data", "readOnly": false}}]
        }))?)
    }

    #[test]
    fn a_postgres_component_renders_a_restricted_statefulset() -> anyhow::Result<()> {
        let db = uuid::Uuid::new_v4();
        let environment = uuid::Uuid::new_v4();
        let secret = uuid::Uuid::new_v4();
        let config = postgres_configuration(db, environment, secret)?;
        let target = &config.environments[0];
        let bindings = crate::applications::postgres::password_bindings(&config)?
            .into_iter()
            .map(|binding| crate::applications::secrets::Resolved {
                component: binding.component_id,
                variable: binding.variable,
                secret: binding.secret_id,
                version: 1,
            })
            .collect::<Vec<_>>();
        let plan: Plan = serde_json::from_value(json!({
            "environment": environment, "namespace": "vaulnaire",
            "workloads": [{"id": db, "kind": "stateful",
                "image": "docker.io/library/postgres@sha256:0000000000000000000000000000000000000000000000000000000000000003",
                "replicas": 1, "cpu_millis": null, "memory_mib": null, "readiness": null,
                "resolved": true,
                "postgres": {"version": 17, "database": "vaulnaire", "user": "reservations"}}],
            "volumes": config.volumes,
            "bindings": bindings,
            "variables": super::super::plan_variables(&config, target, Vec::new()),
        }))?;
        let resource = workload_resource(&plan, &plan.workloads[0]);
        assert_eq!(resource["kind"], "StatefulSet");
        let pod = &resource["spec"]["template"]["spec"];
        assert_eq!(
            pod["securityContext"],
            json!({"runAsNonRoot": true, "runAsUser": 999, "runAsGroup": 999, "fsGroup": 999,
                "seccompProfile": {"type": "RuntimeDefault"}})
        );
        let container = &pod["containers"][0];
        assert_eq!(
            container["readinessProbe"],
            json!({"exec": {"command": ["pg_isready", "-U", "reservations", "-d", "vaulnaire",
                "-h", "127.0.0.1"]}, "timeoutSeconds": 5})
        );
        assert_eq!(
            container["volumeMounts"][0]["mountPath"],
            "/var/lib/postgresql/data"
        );
        assert_eq!(
            container["env"],
            json!([
                {"name": "POSTGRES_PASSWORD", "valueFrom": {"secretKeyRef":
                    {"name": format!("secret-{}", secret.simple()), "key": "value"}}},
                {"name": "POSTGRES_USER", "value": "reservations"},
                {"name": "POSTGRES_DB", "value": "vaulnaire"},
                {"name": "PGDATA", "value": "/var/lib/postgresql/data/pgdata"}
            ])
        );
        // The rendered workload and the stored plan name the secret, never a
        // value.
        for text in [
            serde_json::to_string(&resource)?,
            serde_json::to_string(&plan)?,
        ] {
            assert_eq!(text.matches("POSTGRES_PASSWORD").count(), 1);
            assert!(!text.contains("\"POSTGRES_PASSWORD\",\"value\""));
        }
        Ok(())
    }

    #[test]
    fn a_connected_component_reads_the_password_before_its_url() -> anyhow::Result<()> {
        let db = uuid::Uuid::new_v4();
        let api = uuid::Uuid::new_v4();
        let environment = uuid::Uuid::new_v4();
        let secret = uuid::Uuid::new_v4();
        let endpoint = uuid::Uuid::new_v4();
        let mut config = serde_json::to_value(postgres_configuration(db, environment, secret)?)?;
        if let Some(items) = config["components"].as_array_mut() {
            items.push(json!({"id": api, "name": "api", "kind": "service",
                "image": "docker.io/library/nginx:1.27", "replicas": 1}));
        }
        config["environments"][0]["variables"] =
            json!([{"componentId": api, "name": "MODE", "value": "production"}]);
        config["network"] = json!({
            "endpoints": [{"id": endpoint, "name": "sql", "componentId": db, "port": 5432,
                "protocol": "tcp"}],
            "connections": [{"id": uuid::Uuid::new_v4(), "sourceId": api, "endpointId": endpoint}]
        });
        let config: crate::applications::Configuration = serde_json::from_value(config)?;
        let (variables, passwords) = crate::applications::connection_variables::derive(&config);
        let bindings = passwords
            .into_iter()
            .map(|binding| crate::applications::secrets::Resolved {
                component: binding.component_id,
                variable: binding.variable,
                secret: binding.secret_id,
                version: 1,
            })
            .collect::<Vec<_>>();
        let plan: Plan = serde_json::from_value(json!({
            "environment": environment, "namespace": "vaulnaire",
            "workloads": [{"id": api, "kind": "service",
                "image": "docker.io/library/nginx@sha256:0000000000000000000000000000000000000000000000000000000000000001",
                "replicas": 1, "cpu_millis": null, "memory_mib": null, "readiness": null,
                "resolved": true}],
            "bindings": bindings,
            "variables": super::super::plan_variables(&config, &config.environments[0], variables),
        }))?;
        let resource = workload_resource(&plan, &plan.workloads[0]);
        let host = format!("endpoint-{}", endpoint.simple());
        assert_eq!(
            resource["spec"]["template"]["spec"]["containers"][0]["env"],
            json!([
                {"name": "PGPASSWORD", "valueFrom": {"secretKeyRef":
                    {"name": format!("secret-{}", secret.simple()), "key": "value"}}},
                {"name": "MODE", "value": "production"},
                {"name": "PGHOST", "value": host},
                {"name": "PGPORT", "value": "5432"},
                {"name": "PGUSER", "value": "reservations"},
                {"name": "PGDATABASE", "value": "vaulnaire"},
                {"name": "DATABASE_URL",
                    "value": format!("postgresql://reservations:$(PGPASSWORD)@{host}:5432/vaulnaire")}
            ])
        );
        Ok(())
    }

    #[test]
    fn a_postgres_workload_uses_the_official_image_of_its_version() -> anyhow::Result<()> {
        let db = uuid::Uuid::new_v4();
        let environment = uuid::Uuid::new_v4();
        let config = postgres_configuration(db, environment, uuid::Uuid::new_v4())?;
        let workload = super::super::workload(
            &config.components[0],
            &config.environments[0],
            &Default::default(),
        )?;
        assert_eq!(workload.image, "postgres:17");
        assert!(workload.kind == Kind::Stateful);
        assert!(!workload.resolved);
        assert!(workload.postgres.is_some());
        Ok(())
    }

    const PRE_LOT2_MANIFESTS: &str = include_str!("../testdata/pre-lot2-manifests.json");

    #[test]
    fn pre_lot2_plan_renders_the_same_manifests() -> anyhow::Result<()> {
        let plan: Plan = serde_json::from_str(PRE_LOT2_PLAN)?;
        assert_eq!(serde_json::to_string(&plan)?, PRE_LOT2_PLAN.trim_end());
        let manifests = plan
            .workloads
            .iter()
            .map(|workload| {
                json!({
                    "resource": workload_resource(&plan, workload),
                    "secretVersions": super::super::runtime_secrets::version(&plan, workload.id),
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            serde_json::to_string(&manifests)?,
            PRE_LOT2_MANIFESTS.trim_end()
        );
        Ok(())
    }

    #[test]
    fn runtime_env_contains_plain_values_and_skips_build_only_entries() -> anyhow::Result<()> {
        let component = uuid::Uuid::new_v4();
        let runtime_secret = uuid::Uuid::new_v4();
        let build_secret = uuid::Uuid::new_v4();
        let environment: crate::applications::configuration::Environment = serde_json::from_value(
            json!({
                "id": uuid::Uuid::new_v4(), "name": "Production", "clusterId": uuid::Uuid::new_v4(),
                "namespace": "vaulnaire", "overrides": {},
                "variables": [
                    {"componentId":component,"name":"GREETING","value":"hello","build":true,"runtime":false},
                    {"componentId":component,"name":"MODE","value":"production","build":true,"runtime":true}
                ],
                "secretBindings": [
                    {"componentId":component,"variable":"DATABASE_URL","secretId":runtime_secret},
                    {"componentId":component,"variable":"NPM_TOKEN","secretId":build_secret,"build":true,"runtime":false}
                ]
            }),
        )?;
        let bindings = environment
            .runtime_bindings()
            .map(|binding| crate::applications::secrets::Resolved {
                component: binding.component_id,
                variable: binding.variable.clone(),
                secret: binding.secret_id,
                version: 1,
            })
            .collect::<Vec<_>>();
        let plan: Plan = serde_json::from_value(json!({
            "environment": environment.id, "namespace": "vaulnaire",
            "workloads": [{"id":component,"kind":"service","image":"docker.io/library/nginx@sha256:0000000000000000000000000000000000000000000000000000000000000001",
                "replicas":1,"cpu_millis":null,"memory_mib":null,"readiness":null,"resolved":true}],
            "bindings": bindings,
            "variables": super::super::runtime_variables(&environment),
        }))?;
        let resource = workload_resource(&plan, &plan.workloads[0]);
        let env = resource["spec"]["template"]["spec"]["containers"][0]["env"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(!env.iter().any(|item| item["name"] == "GREETING"));
        assert!(!env.iter().any(|item| item["name"] == "NPM_TOKEN"));
        assert!(env.contains(&json!({"name":"MODE","value":"production"})));
        assert!(env.iter().any(|item| item["name"] == "DATABASE_URL"
            && item["valueFrom"]["secretKeyRef"]["name"]
                == format!("secret-{}", runtime_secret.simple())));
        assert_eq!(env.len(), 2);
        assert_eq!(plan.bindings.len(), 1);
        assert!(
            plan.bindings
                .iter()
                .all(|binding| binding.secret != build_secret)
        );
        let annotations = &resource["spec"]["template"]["metadata"]["annotations"];
        assert_eq!(annotations["k1ss.dev/variables"], "MODE");
        assert_eq!(
            annotations["k1ss.dev/secret-versions"],
            format!("{runtime_secret}:1")
        );
        Ok(())
    }
}
