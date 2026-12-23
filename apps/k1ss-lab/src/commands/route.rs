//! `route-test`: makes the Agent VM a public entry, declares a domain, checks
//! it against the lab DNS server, exposes the demo application over HTTPS with
//! a Pebble certificate, redirects plain HTTP to it and checks each step,
//! isolation included. The
//! controller is driven through its HTTP API; the cluster, the lab DNS server
//! and the HTTPS answers are inspected from the lab VMs.
//!
//! Before the checks it prepares what the exposure needs in the lab, and
//! tolerates what an earlier run left: Pebble and its mock DNS server in the
//! Agent VM, the ACME roots trusted by the controller, the `[exposure]`
//! settings and the CoreDNS forwarding of `k1ss.test` to the mock DNS server.
//! That preparation stays in place; what the checks create is removed.

use std::{
    collections::BTreeSet,
    io::Write,
    net::Ipv4Addr,
    process::{Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    api::{Api, Rejected},
    demo::{self, Seeded, lab_cluster},
    port, tls,
    up::{self, LAB_OWNER_EMAIL, LAB_OWNER_PASSWORD},
};
use crate::{
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};

const DOMAIN: &str = "hotel-vaulnaire.k1ss.test";
const CHECK_NAME: &str = "k1ss-check.hotel-vaulnaire.k1ss.test";
const HOSTNAME: &str = "www.hotel-vaulnaire.k1ss.test";
/// A name of the domain that no route serves.
const UNROUTED: &str = "spa.hotel-vaulnaire.k1ss.test";
/// TEST-NET-2: no lab machine has this address.
const FOREIGN: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 7);
const CONTROLLER_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
const SECOND_PREFIX: &str = "Auberge de Marnegrise route test";
const NAMESPACE_PREFIX: &str = "k1ss-route-test-";
/// The ACME directory CA and the Pebble issuer root, trusted by the
/// controller's probe and by cert-manager.
const BUNDLE: &str = "/etc/k1ss/lab-acme-bundle.pem";
const AGENT_NODE: &str = "lima-k1ss-agent";
const CONTROLLER_NODE: &str = "lima-k1ss-lab";
/// The demo components serve the nginx welcome page on this port.
const DEMO_PORT: u16 = 8080;
const PAGE: &str = "Welcome to nginx";
const ISSUER_LIMIT: Duration = Duration::from_secs(300);
const ROLE_LIMIT: Duration = Duration::from_secs(300);
const ROUTE_LIMIT: Duration = Duration::from_secs(300);
const SERVE_LIMIT: Duration = Duration::from_secs(90);
/// The controller probes the routes when it starts, then every 10 minutes:
/// the test restarts it, so the first probe comes within this limit.
const PROBE_LIMIT: Duration = Duration::from_secs(90);
const CHECKS: usize = 10;
/// A path and query that the plain HTTP redirect must keep.
const REDIRECTED: &str = "/reservations/suite?nuits=2&chambre=12";
/// The Ingress that stands in for a cert-manager HTTP-01 solver.
const SOLVER: &str = "k1ss-lab-acme-solver";
/// The lab owner's sign-in through the passthrough waits out `Retry-After`
/// at most this many times.
const SIGN_IN_WAITS: usize = 2;
const WRONG_PASSWORD: &str = "k1ss-lab-wrong-password";
/// No account has this address: its failed sign-ins meet the limit of the
/// address alone, as an attacker who never signed in from it would.
const INTRUDER_EMAIL: &str = "intrus@brumelonde.test";
/// Ten failures from one address are allowed, the eleventh is refused.
const MAX_FAILURES: usize = 11;
/// After ten failures the address gets one attempt back every 60 seconds.
const LONGEST_WAIT: u64 = 60;
const LIMIT_MESSAGE: &str = "Too many failed attempts. Try again in 1 minute.";
const PLAIN_BASE: &str = "http://127.0.0.1:5477";

/// Runs `kubectl` as the cluster admin from the controller VM.
pub(super) const KUBE: &str = r#"set -euo pipefail
binary=$(/usr/local/libexec/k1ss/k1ss stage-k3s)
kube() { "$binary" kubectl --kubeconfig /etc/k1ss/k3s/admin.yaml --server https://10.77.0.1:6443 "$@"; }
"#;

/// Requests `http://<host><target>` through `address` with `method` and
/// prints the HTTP status and the redirect target, then the start of the
/// body. curl does not follow the redirect.
const PLAIN: &str = r#"host=$1 address=$2 method=$3 target=$4
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -sS --max-time 10 -X "$method" --resolve "$host:80:$address" \
    -o "$work/body" -w '%{http_code} %{redirect_url}\n' "http://$host$target"
head -c 4096 "$work/body" 2> /dev/null || true
"#;

/// Fetches `https://<host>/` through `address` and prints the curl exit code
/// and HTTP status, curl's error, then the start of the body. `trusted` checks
/// the certificate against the lab ACME roots, `any` accepts any certificate.
const FETCH: &str = r#"host=$1 address=$2 trust=$3 bundle=$4
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [ "$trust" = trusted ]; then tls=(--cacert "$bundle"); else tls=(-k); fi
set +e
code=$(curl -sS --max-time 10 "${tls[@]}" --resolve "$host:443:$address" \
    -o "$work/body" -w '%{http_code}' "https://$host/" 2> "$work/error")
status=$?
set -e
printf '%s %s\n' "$status" "$code"
tr '\n' ' ' < "$work/error"
printf '\n'
head -c 4096 "$work/body" 2> /dev/null || true
"#;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Revision {
    application_id: Uuid,
    number: i32,
    configuration: Value,
}

#[derive(Deserialize)]
struct Created {
    id: Uuid,
}

#[derive(Deserialize)]
struct Node {
    id: Uuid,
    name: String,
    hostname: String,
    address: Option<Ipv4Addr>,
    roles: Vec<String>,
}

#[derive(Deserialize)]
struct Domain {
    id: Uuid,
    name: String,
    status: String,
    message: Option<String>,
    instructions: Vec<Record>,
}

#[derive(Debug, Deserialize)]
struct Record {
    name: String,
    kind: String,
    value: String,
    optional: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvironmentRoutes {
    environment_id: Uuid,
    routes: Vec<RouteStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RouteStatus {
    id: Uuid,
    status: String,
    dns_status: String,
    message: Option<String>,
    certificate: Option<String>,
    certificate_message: Option<String>,
    reachable: Option<bool>,
    reachable_message: Option<String>,
}

impl RouteStatus {
    fn summary(&self) -> String {
        let mut text = format!("{}, DNS {}", self.status, self.dns_status);
        for (label, value) in [
            ("", self.message.as_deref()),
            ("certificate ", self.certificate.as_deref()),
            ("", self.certificate_message.as_deref()),
        ] {
            if let Some(value) = value {
                text.push_str(&format!(", {label}{value}"));
            }
        }
        if let Some(reachable) = self.reachable {
            text.push_str(&format!(", reachable {reachable}"));
        }
        if let Some(message) = &self.reachable_message {
            text.push_str(&format!(" ({message})"));
        }
        text
    }
}

/// An HTTPS answer seen through a public entry.
struct Fetched {
    exit: i32,
    status: String,
    error: String,
    body: String,
}

/// The lab this run works on.
struct Lab {
    controller: Ipv4Addr,
    agent: Ipv4Addr,
    cluster: Uuid,
    namespace: String,
    controller_node: Node,
    agent_node: Node,
    run: String,
}

/// What the run created, removed on every exit path unless `keep` is set.
struct Resources<'run> {
    lima: &'run Lima<'run>,
    paths: &'run Paths,
    api: &'run Api,
    demo: &'run Seeded,
    keep: bool,
    route: Option<Uuid>,
    second: Option<Uuid>,
    domain: Option<Uuid>,
    roles: Vec<(Uuid, String)>,
    records: BTreeSet<&'static str>,
    namespace: Option<String>,
    /// The namespace of the stand-in HTTP-01 solver Ingress.
    solver: Option<String>,
}

impl Drop for Resources<'_> {
    fn drop(&mut self) {
        if self.keep {
            self.report_kept();
            return;
        }
        if let Some(route) = self.route.take() {
            outcome(
                &format!("removed the route of {HOSTNAME}"),
                edit_routes(self.api, self.demo, |routes| {
                    routes.retain(|item| item["id"] != json!(route));
                })
                .map(drop),
            );
        }
        if let Some(application) = self.second.take() {
            outcome(
                "deleted the second application",
                delete_application(self.api, application),
            );
        }
        if let Some(domain) = self.domain.take() {
            outcome(
                &format!("deleted the domain {DOMAIN}"),
                self.api
                    .delete::<Value>(&format!("/domains/{domain}"), None)
                    .map(drop),
            );
        }
        for (node, name) in self.roles.drain(..) {
            outcome(
                &format!("{name} is no longer a public entry"),
                self.api
                    .delete::<Value>(&format!("/fleet/nodes/{node}/roles/gateway"), None)
                    .map(drop),
            );
        }
        for record in std::mem::take(&mut self.records) {
            outcome(
                &format!("removed the DNS record of {record}"),
                tls::set_address(self.lima, self.paths, record, &[]),
            );
        }
        if let Some(namespace) = self.solver.take() {
            outcome(
                &format!("deleted the Ingress {SOLVER}"),
                remove_solver(self.lima, self.paths, &namespace),
            );
        }
        if let Some(namespace) = self.namespace.take() {
            outcome(
                &format!("deleted namespace {namespace}"),
                kube(
                    self.lima,
                    self.paths,
                    r#"kube delete namespace "$1" --ignore-not-found --wait=false > /dev/null"#,
                    &[&namespace],
                )
                .map(drop),
            );
        }
    }
}

impl Resources<'_> {
    fn report_kept(&self) {
        if let Some(route) = self.route {
            println!("Kept the route {route} of {HOSTNAME} in the demo environment");
        }
        if let Some(application) = self.second {
            println!("Kept the second application {application}");
        }
        if let Some(domain) = self.domain {
            println!("Kept the domain {DOMAIN} ({domain}) for a manual check");
        }
        for (_, name) in &self.roles {
            println!("Kept {name} as a public entry");
        }
        for record in &self.records {
            println!("Kept the DNS record of {record} in the lab DNS server");
        }
        if let Some(namespace) = &self.namespace {
            println!("Kept namespace {namespace} and its probe pod");
        }
        if let Some(namespace) = &self.solver {
            println!("Kept the Ingress {SOLVER} in {namespace}");
        }
    }

    /// Makes `node` a public entry. The sweep removed the role from both lab
    /// VMs, so the role and the Traefik pod that follows come from this run.
    fn grant(&mut self, node: &Node) -> Result<()> {
        ensure!(
            !node.roles.iter().any(|role| role == "gateway"),
            "{} is already a public entry",
            node.name
        );
        self.api
            .put::<Value>(&format!("/fleet/nodes/{}/roles/gateway", node.id))?;
        self.roles.push((node.id, node.name.clone()));
        Ok(())
    }

    fn set_record(&mut self, name: &'static str, addresses: &[Ipv4Addr]) -> Result<()> {
        self.records.insert(name);
        tls::set_address(self.lima, self.paths, name, addresses)
    }
}

fn outcome(action: &str, result: Result<()>) {
    match result {
        Ok(()) => println!("Cleanup: {action}"),
        Err(error) => eprintln!("Cleanup: failed, not {action}: {error:#}"),
    }
}

pub(super) fn run(lima: &Lima<'_>, paths: &Paths, keep: bool) -> Result<()> {
    port::check()?;
    let demo = demo::seeded(lima, paths)?.context(
        "The lab has no demo application. Run `cargo run -p k1ss-lab -- up --demo` first",
    )?;
    let controller = up::controller_address(lima, paths)?;
    let agent = up::agent_address(lima, paths)?;
    prepare(lima, paths, agent)?;
    let api = Api::login()?;
    let cluster = lab_cluster(&api)?.context(
        "The controller manages no lab K3s cluster. Run `cargo run -p k1ss-lab -- up --demo` first",
    )?;
    sweep(lima, paths, &api, &demo)?;
    let lab = Lab::read(&api, &demo, controller, agent, cluster)?;
    println!(
        "Route test {} on {HOSTNAME}, demo namespace {}",
        lab.run, lab.namespace
    );
    let mut resources = Resources {
        lima,
        paths,
        api: &api,
        demo: &demo,
        keep,
        route: None,
        second: None,
        domain: None,
        roles: Vec::new(),
        records: BTreeSet::new(),
        namespace: None,
        solver: None,
    };
    let outcome = checks(&lab, &mut resources);
    drop(resources);
    outcome?;
    println!("All {CHECKS} route checks passed");
    Ok(())
}

impl Lab {
    fn read(
        api: &Api,
        demo: &Seeded,
        controller: Ipv4Addr,
        agent: Ipv4Addr,
        cluster: Uuid,
    ) -> Result<Self> {
        let nodes: Vec<Node> = api.get("/fleet/nodes")?;
        let mut controller_node = None;
        let mut agent_node = None;
        for node in nodes {
            if node.address == Some(CONTROLLER_ADDRESS) {
                controller_node = Some(node);
            } else if node.hostname == AGENT {
                agent_node = Some(node);
            }
        }
        let application: Revision = api.get(&format!("/applications/{}", demo.application))?;
        let namespace = environment(&application.configuration, demo.environment)?["namespace"]
            .as_str()
            .context("The demo environment has no namespace")?
            .to_owned();
        Ok(Self {
            controller,
            agent,
            cluster,
            namespace,
            controller_node: controller_node.context("The lab controller is not enrolled")?,
            agent_node: agent_node.context("The lab agent is not enrolled")?,
            run: Uuid::new_v4().simple().to_string()[..8].to_owned(),
        })
    }
}

fn checks(lab: &Lab, resources: &mut Resources<'_>) -> Result<()> {
    let (lima, paths, api, demo) = (
        resources.lima,
        resources.paths,
        resources.api,
        resources.demo,
    );
    let agent = lab.agent;

    check(1, "public entry on the agent VM", || {
        resources.grant(&lab.agent_node)?;
        let pod = poll("Traefik on the agent VM", ROLE_LIMIT, || {
            traefik_ready(lima, paths, AGENT_NODE)
        })?;
        let status = poll("port 80 of the agent VM", SERVE_LIMIT, || {
            let status = capture(
                lima,
                paths,
                CONTROLLER,
                r#"curl -s -o /dev/null -w '%{http_code}' --max-time 5 "http://$1/" || true"#,
                &[&agent.to_string()],
            )?;
            Ok((status == "404").then_some(status))
        })?;
        Ok((
            format!("{pod} ready on {AGENT_NODE}, http://{agent}/ answered {status}"),
            (),
        ))
    })?;

    let domain = check(2, "domain checked against the DNS", || {
        let created: Created =
            api.post("/domains", json!({"name":DOMAIN,"clusterId":lab.cluster}))?;
        resources.domain = Some(created.id);
        let listed = api
            .get::<Vec<Domain>>("/domains")?
            .into_iter()
            .find(|domain| domain.id == created.id)
            .context("The new domain is not listed")?;
        let wildcard = format!("*.{}", listed.name);
        ensure!(
            listed
                .instructions
                .iter()
                .any(|record| record.name == wildcard
                    && record.kind == "A"
                    && record.value == agent.to_string()
                    && !record.optional),
            "the instructions do not ask for {wildcard} A {agent}: {:?}",
            listed.instructions
        );
        resources.set_record(CHECK_NAME, &[])?;
        let missing = check_domain(api, created.id)?;
        ensure!(
            missing.status == "error",
            "without a DNS record the domain is {}",
            missing.status
        );
        resources.set_record(CHECK_NAME, &[agent])?;
        let verified = check_domain(api, created.id)?;
        ensure!(
            verified.status == "verified",
            "with {CHECK_NAME} A {agent} the domain is {}: {}",
            verified.status,
            verified.message.unwrap_or_default()
        );
        Ok((
            format!(
                "asks for {wildcard} A {agent}; no record: error \"{}\"; record added: verified",
                missing.message.unwrap_or_default()
            ),
            created.id,
        ))
    })?;

    check(3, "foreign address reported by name", || {
        resources.set_record(CHECK_NAME, &[agent, FOREIGN])?;
        let foreign = check_domain(api, domain)?;
        let message = foreign.message.unwrap_or_default();
        ensure!(
            foreign.status == "error" && message.contains(&FOREIGN.to_string()),
            "with {CHECK_NAME} A {agent}, {FOREIGN} the domain is {} \"{message}\"",
            foreign.status
        );
        resources.set_record(CHECK_NAME, &[agent])?;
        let back = check_domain(api, domain)?;
        ensure!(
            back.status == "verified",
            "the domain is {} once {FOREIGN} is removed",
            back.status
        );
        Ok((
            format!("error \"{message}\", verified again without it"),
            (),
        ))
    })?;

    let (route, backend) = check(
        4,
        "route served over HTTPS with a Pebble certificate",
        || {
            resources.set_record(HOSTNAME, &[agent])?;
            let route = Uuid::new_v4();
            edit_routes(api, demo, |routes| {
                routes.push(json!({
                    "id":route,"endpointId":demo.endpoint,"hostname":HOSTNAME,"path":"/"
                }));
            })?;
            resources.route = Some(route);
            let started = Instant::now();
            watch_route(
                api,
                demo,
                route,
                ROUTE_LIMIT,
                "active with an issued certificate",
                |status| {
                    status.status == "active" && status.certificate.as_deref() == Some("issued")
                },
            )?;
            let name = format!("route-{}", route.simple());
            let objects = kube(
                lima,
                paths,
                INGRESS_CHECK,
                &[&lab.namespace, &name, HOSTNAME],
            )?;
            let (issuer, backend) = objects
                .split_once('|')
                .context("Unexpected Ingress inspection output")?;
            ensure!(
                issuer.starts_with("Pebble Intermediate CA"),
                "the certificate of {HOSTNAME} was issued by {issuer}, not by Pebble"
            );
            let page = poll("the page over HTTPS", SERVE_LIMIT, || {
                let fetched = fetch(lima, paths, HOSTNAME, agent, true)?;
                Ok(
                    (fetched.exit == 0 && fetched.status == "200" && fetched.body.contains(PAGE))
                        .then_some(fetched),
                )
            })?;
            println!(
                "The route is served over HTTPS after {} s; restarting the Controller so that it probes the route now ...",
                started.elapsed().as_secs()
            );
            let restarted = Instant::now();
            restart_controller(lima, paths)?;
            watch_route(api, demo, route, PROBE_LIMIT, "reachable", |status| {
                status.reachable == Some(true)
            })?;
            Ok((
                format!(
                    "Ingress {name} -> {backend}, certificate from {issuer}, HTTPS {} \"{PAGE}\", reachable {} s after restarting the Controller",
                    page.status,
                    restarted.elapsed().as_secs()
                ),
                (route, backend.to_owned()),
            ))
        },
    )?;

    check(
        5,
        "plain HTTP redirected, HTTP-01 challenges excepted",
        || {
            let redirect = plain_redirect(lima, paths, agent)?;
            let challenge =
                solver_reached(lima, paths, resources, agent, &lab.namespace, &backend)?;
            Ok((format!("{redirect}; {challenge}"), ()))
        },
    )?;

    check(6, "only the exposed component is reachable", || {
        let namespace = format!("{NAMESPACE_PREFIX}{}", lab.run);
        resources.namespace = Some(namespace.clone());
        let isolated = isolation_from_namespace(lima, paths, &namespace, &lab.namespace, &backend)?;
        let traefik = isolation_from_traefik(lima, paths, lab, demo)?;
        let unrouted = fetch(lima, paths, UNROUTED, agent, false)?;
        ensure!(
            unrouted.status == "404" && !unrouted.body.contains(PAGE),
            "https://{UNROUTED}/ answered {} {}",
            unrouted.status,
            unrouted.body.trim()
        );
        Ok((
            format!(
                "{isolated}; {traefik}; https://{UNROUTED}/ answered 404 \"{}\"",
                unrouted.body.trim()
            ),
            (),
        ))
    })?;

    check(7, "hostname taken by a second application", || {
        let second = second_application(lab.cluster, &lab.run);
        match api.post::<Revision>("/applications", second) {
            Ok(created) => {
                resources.second = Some(created.application_id);
                bail!("a second application was saved with {HOSTNAME}")
            }
            Err(error) => match error.downcast_ref::<Rejected>() {
                Some(rejected)
                    if rejected.status == 409
                        && rejected.to_string().contains("Hostname is already used") =>
                {
                    Ok((rejected.to_string(), ()))
                }
                _ => Err(error),
            },
        }
    })?;

    let mut limit = None;
    check(8, "controller domain passed through Traefik", || {
        resources.grant(&lab.controller_node)?;
        let pod = poll("Traefik on the controller VM", ROLE_LIMIT, || {
            traefik_ready(lima, paths, CONTROLLER_NODE)
        })?;
        let relayed = tls::run_shared(lima, paths, |controller| {
            let relayed = relayed_sign_in(lima, paths, lab, controller)?;
            // Check 9 needs the Controller to serve HTTPS too; it is reported
            // after check 8.
            limit = Some(sign_in_limit(lima, paths, controller));
            Ok(relayed)
        })?;
        Ok((
            format!("{pod} on {CONTROLLER_NODE}, {relayed}, tls-test checks passed"),
            (),
        ))
    })?;

    check(9, "sign-in limit behind the passthrough", || {
        let detail = limit.context("the check did not run")??;
        Ok((detail, ()))
    })?;

    check(10, "route removal takes it down", || {
        edit_routes(api, demo, |routes| {
            routes.retain(|item| item["id"] != json!(route));
        })?;
        resources.route = None;
        let name = format!("route-{}", route.simple());
        poll(
            "the Ingresses and the TLS Secret to be removed",
            ROUTE_LIMIT,
            || {
                let left = kube(
                    lima,
                    paths,
                    r#"kube -n "$1" get "ingress/$2" "ingress/$2-http" "secret/$2-tls" --ignore-not-found -o name"#,
                    &[&lab.namespace, &name],
                )?;
                Ok(left.is_empty().then_some(()))
            },
        )?;
        let middleware = kube(
            lima,
            paths,
            r#"routes=$(kube -n "$1" get ingresses -l k1ss.dev/resource=public-route -o name)
middleware=$(kube -n "$1" get middlewares.traefik.io k1ss-https --ignore-not-found -o name)
printf '%s|%s\n' "$([ -n "$routes" ] && echo routes)" "$middleware""#,
            &[&lab.namespace],
        )?;
        let middleware = match middleware.split_once('|') {
            Some(("", "")) => "Middleware k1ss-https deleted with the last route",
            Some(("routes", kept)) if !kept.is_empty() => {
                "Middleware k1ss-https kept for the other routes"
            }
            _ => bail!("Middleware k1ss-https outlived the last route: {middleware}"),
        };
        let plain = poll("plain HTTP to stop redirecting", SERVE_LIMIT, || {
            let answer = plain(lima, paths, agent, "GET", "/")?;
            Ok((answer.status == "404").then_some(answer))
        })?;
        let refused = poll("the certificate to be withdrawn", SERVE_LIMIT, || {
            let fetched = fetch(lima, paths, HOSTNAME, agent, true)?;
            match fetched.exit {
                60 => Ok(Some(fetched)),
                0 => Ok(None),
                exit => bail!(
                    "trusted HTTPS failed with curl {exit}, not 60: {}",
                    fetched.error
                ),
            }
        })?;
        let served = fetch(lima, paths, HOSTNAME, agent, false)?;
        ensure!(
            served.status == "404" && !served.body.contains(PAGE),
            "https://{HOSTNAME}/ still answers {} without the route",
            served.status
        );
        let listed = route_status(api, demo, route)?;
        ensure!(listed.is_none(), "the API still lists the removed route");
        Ok((
            format!(
                "{name}, {name}-http and {name}-tls deleted, {middleware}, http://{HOSTNAME}/ gets {}, trusted HTTPS fails (curl {}: {}), any certificate gets 404",
                plain.status,
                refused.exit,
                refused
                    .error
                    .split(" More details")
                    .next()
                    .unwrap_or_default()
                    .trim()
            ),
            (),
        ))
    })?;
    Ok(())
}

/// Checks the Ingress of a route and its certificate, and prints the issuer
/// of the certificate and the backend Service and port, separated by `|`.
const INGRESS_CHECK: &str = r#"namespace=$1 name=$2 host=$3
ingress=$(kube -n "$namespace" get ingress "$name" -o json)
if ! jq -e --arg host "$host" --arg secret "$name-tls" '
    .spec.ingressClassName == "traefik"
    and .spec.rules[0].host == $host
    and .spec.tls[0].secretName == $secret
    and .spec.tls[0].hosts == [$host]
    and .metadata.annotations["cert-manager.io/cluster-issuer"] == "k1ss-acme"
    and .metadata.annotations["traefik.ingress.kubernetes.io/router.entrypoints"] == "websecure"' \
    <<< "$ingress" > /dev/null; then
    echo "Ingress $name does not have the expected shape" >&2
    exit 1
fi
ready=$(kube -n "$namespace" get certificate "$name-tls" \
    -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}')
if [ "$ready" != True ]; then
    echo "Certificate $name-tls is not ready" >&2
    exit 1
fi
issuer=$(kube -n "$namespace" get secret "$name-tls" -o jsonpath='{.data.tls\.crt}' |
    base64 -d | openssl x509 -noout -issuer -nameopt multiline | sed -n 's/^ *commonName *= *//p')
backend=$(jq -r '.spec.rules[0].http.paths[0].backend.service | "\(.name):\(.port.number)"' <<< "$ingress")
printf '%s|%s\n' "$issuer" "$backend"
"#;

/// Starts Pebble if needed, trusts its roots, points the controller's
/// exposure settings at it and makes CoreDNS forward `k1ss.test` to the lab
/// DNS server. The controller restarts only when its settings changed.
fn prepare(lima: &Lima<'_>, paths: &Paths, agent: Ipv4Addr) -> Result<()> {
    if tls::ensure_pebble(lima, paths, agent)? {
        println!("Started Pebble in the Agent VM: new ACME roots");
    } else {
        println!("Pebble already runs in the Agent VM");
    }
    let bundle = capture(
        lima,
        paths,
        AGENT,
        r#"cat "$1/ca.pem"
curl -fsS --cacert "$1/ca.pem" https://127.0.0.1:15000/roots/0"#,
        &[tls::PEBBLE_STATE],
    )?;
    ensure!(
        bundle.matches("BEGIN CERTIFICATE").count() == 2,
        "The lab ACME roots are incomplete"
    );
    let trusted = capture(
        lima,
        paths,
        CONTROLLER,
        r#"if [ -f "$1" ]; then cat "$1"; fi"#,
        &[BUNDLE],
    )?;
    let renewed = trusted != bundle;
    if renewed {
        Lima::send(
            lima.shell(CONTROLLER, &paths.root).args([
                "sudo",
                "-n",
                "sh",
                "-ec",
                r#"umask 022
cat > "$1""#,
                "k1ss-lab",
                BUNDLE,
            ]),
            format!("{bundle}\n").as_bytes(),
            "install the lab ACME roots",
        )?;
        println!("Installed the current Pebble roots at {BUNDLE}");
    }
    let source = up::read_config(lima, paths)?;
    let (without_tls, interrupted) = tls::without_lab_tls(&source)?;
    let configured = exposure_config(&without_tls, agent)?;
    let reconfigured = configured != source;
    if reconfigured {
        up::write_config(lima, paths, &configured)?;
        println!("Pointed the Controller [exposure] settings at the lab ACME and DNS servers");
    }
    forward_test_zone(lima, paths, agent)?;
    if renewed || reconfigured {
        println!("Restarting the Controller to load them ...");
        tls::restart_controller(lima, paths, interrupted)?;
        port::check()?;
    }
    wait_issuer(lima, paths, "")?;
    register_issuer_account(lima, paths)
}

/// Pebble keeps its ACME accounts in memory, and cert-manager does not check
/// again an account it registered with the same server, key and e-mail. Each
/// time Pebble starts, the issuer must register a new account, or Pebble
/// rejects its orders. The account registered with the current Pebble is
/// recorded next to Pebble's state, so an interrupted run is caught too.
fn register_issuer_account(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let invocation = capture(
        lima,
        paths,
        AGENT,
        "systemctl show -p InvocationID --value k1ss-lab-pebble.service",
        &[],
    )?;
    ensure!(
        !invocation.is_empty(),
        "Pebble does not run in the Agent VM"
    );
    let marker = format!("{}/issuer-account", tls::PEBBLE_STATE);
    let recorded = capture(
        lima,
        paths,
        AGENT,
        r#"if [ -f "$1" ]; then cat "$1"; fi"#,
        &[&marker],
    )?;
    let account = kube(
        lima,
        paths,
        "kube get clusterissuer k1ss-acme -o jsonpath='{.status.acme.uri}'",
        &[],
    )?;
    if !account.is_empty() && recorded == format!("{invocation} {account}") {
        return Ok(());
    }
    println!("ClusterIssuer k1ss-acme: registering a new account with this Pebble instance");
    kube(
        lima,
        paths,
        r#"secret=$(kube get clusterissuer k1ss-acme -o jsonpath='{.spec.acme.privateKeySecretRef.name}')
kube -n cert-manager delete secret "$secret" --ignore-not-found > /dev/null"#,
        &[],
    )?;
    wait_issuer(lima, paths, &account)?;
    let account = kube(
        lima,
        paths,
        "kube get clusterissuer k1ss-acme -o jsonpath='{.status.acme.uri}'",
        &[],
    )?;
    capture(
        lima,
        paths,
        AGENT,
        r#"printf '%s %s' "$2" "$3" > "$1""#,
        &[&marker, &invocation, &account],
    )?;
    println!("ClusterIssuer k1ss-acme: registered {account}");
    Ok(())
}

fn exposure_config(source: &str, agent: Ipv4Addr) -> Result<String> {
    let mut config: toml_edit::DocumentMut = source.parse().context("Invalid Controller TOML")?;
    if !config
        .get("exposure")
        .is_some_and(toml_edit::Item::is_table)
    {
        config["exposure"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    let exposure = &mut config["exposure"];
    exposure["acme_directory"] = toml_edit::value(format!("https://{agent}:14000/dir"));
    exposure["acme_root_certificate"] = toml_edit::value(BUNDLE);
    exposure["nameserver"] = toml_edit::value(format!("{agent}:{}", tls::DNS_PORT));
    exposure["private_addresses"] = toml_edit::value(true);
    Ok(config.to_string())
}

/// cert-manager checks an HTTP-01 challenge itself before asking Pebble, so
/// the cluster must resolve the lab names like Pebble does.
fn forward_test_zone(lima: &Lima<'_>, paths: &Paths, agent: Ipv4Addr) -> Result<()> {
    let applied = kube(
        lima,
        paths,
        r#"sed "s|@NAMESERVER@|$1|" <<'YAML' | kube apply -f -
apiVersion: v1
kind: ConfigMap
metadata:
  name: coredns-custom
  namespace: kube-system
data:
  k1ss-lab.server: |
    k1ss.test:53 {
        forward . @NAMESERVER@
    }
YAML"#,
        &[&format!("{agent}:{}", tls::DNS_PORT)],
    )?;
    if applied.ends_with("unchanged") {
        return Ok(());
    }
    println!(
        "CoreDNS forwards k1ss.test to the lab DNS server ({applied}); restarting CoreDNS ..."
    );
    // CoreDNS reads the custom files through an import glob when it starts.
    kube(
        lima,
        paths,
        r#"kube -n kube-system rollout restart deployment/coredns > /dev/null
kube -n kube-system rollout status deployment/coredns --timeout=180s > /dev/null"#,
        &[],
    )?;
    Ok(())
}

/// Waits until the ACME issuer trusts the current Pebble roots and has a
/// registered account other than `stale`.
fn wait_issuer(lima: &Lima<'_>, paths: &Paths, stale: &str) -> Result<()> {
    let mut last = String::new();
    poll("the k1ss-acme ClusterIssuer", ISSUER_LIMIT, || {
        let state = kube(
            lima,
            paths,
            r#"want=$(base64 -w0 "$1")
kube get clusterissuer k1ss-acme -o json | jq -r --arg want "$want" --arg stale "$2" '
    .metadata.generation as $generation
    | ([.status.conditions[]? | select(.type == "Ready")] | first) as $ready
    | (.status.acme.uri // "") as $account
    | if .spec.acme.caBundle != $want then "waiting for the current roots"
      elif $account == "" or $account == $stale then "waiting for a new account"
      elif $ready.status == "True" and $ready.observedGeneration == $generation then "ready"
      else "waiting: \($ready.message // "no status yet")" end'"#,
            &[BUNDLE, stale],
        )?;
        if state != last && state != "ready" {
            println!("ClusterIssuer k1ss-acme: {state}");
        }
        last.clone_from(&state);
        Ok((state == "ready").then_some(()))
    })
}

/// Removes what an interrupted run left: the test route, the second
/// application, the domain, the DNS records, the probe namespaces and the
/// `gateway` role of both lab VMs, which have no role besides `controller`
/// after `up`.
fn sweep(lima: &Lima<'_>, paths: &Paths, api: &Api, demo: &Seeded) -> Result<()> {
    let application: Revision = api.get(&format!("/applications/{}", demo.application))?;
    let stale = environment(&application.configuration, demo.environment)?["routes"]
        .as_array()
        .is_some_and(|routes| routes.iter().any(within_domain));
    if stale {
        edit_routes(api, demo, |routes| {
            routes.retain(|item| !within_domain(item))
        })?;
        println!("Removed a route of {DOMAIN} left by an earlier run");
    }
    for application in api.get::<Vec<Revision>>("/applications")? {
        let name = application.configuration["name"]
            .as_str()
            .unwrap_or_default();
        if name.starts_with(SECOND_PREFIX) {
            delete_application(api, application.application_id)?;
            println!("Deleted \"{name}\" left by an earlier run");
        }
    }
    for domain in api.get::<Vec<Domain>>("/domains")? {
        if domain.name == DOMAIN {
            api.delete::<Value>(&format!("/domains/{}", domain.id), None)?;
            println!("Deleted the domain {DOMAIN} left by an earlier run");
        }
    }
    for name in [CHECK_NAME, HOSTNAME] {
        tls::set_address(lima, paths, name, &[])?;
    }
    let namespace = environment(&application.configuration, demo.environment)?["namespace"]
        .as_str()
        .context("The demo environment has no namespace")?;
    let solver = kube(
        lima,
        paths,
        r#"kube -n "$1" get "ingress/$2" --ignore-not-found -o name"#,
        &[namespace, SOLVER],
    )?;
    if !solver.is_empty() {
        remove_solver(lima, paths, namespace)?;
        println!("Deleted the Ingress {SOLVER} left by an earlier run");
    }
    let namespaces = kube(
        lima,
        paths,
        r#"kube get namespaces -o name | sed -n "s|^namespace/\($1\)|\1|p" | while read -r namespace; do
    kube delete namespace "$namespace" --wait=false > /dev/null
    echo "$namespace"
done"#,
        &[&format!("{NAMESPACE_PREFIX}.*")],
    )?;
    for namespace in namespaces.lines() {
        println!("Deleted namespace {namespace} left by an earlier run");
    }
    remove_gateways(lima, paths, api)
}

/// Removes the `gateway` role from both lab VMs and waits until no node
/// carries the label nor runs Traefik, so checks 1 and 8 start from scratch.
fn remove_gateways(lima: &Lima<'_>, paths: &Paths, api: &Api) -> Result<()> {
    for node in api.get::<Vec<Node>>("/fleet/nodes")? {
        let lab_vm = node.address == Some(CONTROLLER_ADDRESS) || node.hostname == AGENT;
        if lab_vm && node.roles.iter().any(|role| role == "gateway") {
            api.delete::<Value>(&format!("/fleet/nodes/{}/roles/gateway", node.id), None)?;
            println!(
                "Removed the gateway role of {} left by an earlier run",
                node.name
            );
        }
    }
    // The label and the Traefik pods go away shortly after the role, also
    // when the previous run removed the role itself.
    poll("the public entries to be withdrawn", ROLE_LIMIT, || {
        let left = kube(
            lima,
            paths,
            r#"kube get nodes -l node-restriction.kubernetes.io/k1ss-gateway=true -o name
kube -n kube-system get pods -l app.kubernetes.io/name=traefik -o name"#,
            &[],
        )?;
        Ok(left.is_empty().then_some(()))
    })
}

/// Restarts the Controller, which probes the routes as it starts, and waits
/// until it and the K3s API it restarts with answer again.
fn restart_controller(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    tls::restart_controller(lima, paths, false)?;
    port::check()?;
    // `kubectl exec` and logs reach the kubelets through the tunnel of each
    // node, which comes back after the API itself.
    poll(
        "the K3s API and the kubelets after the Controller restart",
        ROLE_LIMIT,
        || {
            kube(
                lima,
                paths,
                r#"for path in /readyz "/api/v1/nodes/$1/proxy/healthz" "/api/v1/nodes/$2/proxy/healthz"; do
    if [ "$(kube get --request-timeout=10s --raw "$path" 2> /dev/null)" != ok ]; then
        echo "$path is not ready" >&2
        exit 1
    fi
done"#,
                &[CONTROLLER_NODE, AGENT_NODE],
            )?;
            Ok(Some(()))
        },
    )
}

fn within_domain(route: &Value) -> bool {
    route["hostname"]
        .as_str()
        .is_some_and(|hostname| hostname.ends_with(&format!(".{DOMAIN}")))
}

fn environment(configuration: &Value, id: Uuid) -> Result<&Value> {
    configuration["environments"]
        .as_array()
        .and_then(|environments| environments.iter().find(|entry| entry["id"] == json!(id)))
        .context("The demo environment is missing")
}

/// Saves the demo application with its environment's routes changed.
fn edit_routes(api: &Api, demo: &Seeded, change: impl FnOnce(&mut Vec<Value>)) -> Result<Revision> {
    let path = format!("/applications/{}", demo.application);
    let current: Revision = api.get(&path)?;
    let mut configuration = current.configuration;
    let environment = configuration["environments"]
        .as_array_mut()
        .and_then(|environments| {
            environments
                .iter_mut()
                .find(|entry| entry["id"] == json!(demo.environment))
        })
        .context("The demo environment is missing")?;
    let mut routes = environment["routes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    change(&mut routes);
    environment["routes"] = Value::Array(routes);
    api.patch(
        &path,
        json!({"generation":current.number,"configuration":configuration}),
    )
}

/// Deletes an application that was never deployed.
fn delete_application(api: &Api, application: Uuid) -> Result<()> {
    let path = format!("/applications/{application}");
    let current: Revision = api.get(&path)?;
    api.delete::<Value>(&path, Some(json!({"generation":current.number})))?;
    Ok(())
}

/// An application of the same cluster whose environment asks for the
/// hostname the demo already serves.
fn second_application(cluster: Uuid, run: &str) -> Value {
    let (component, endpoint) = (Uuid::new_v4(), Uuid::new_v4());
    json!({
        "name":format!("{SECOND_PREFIX} {run}"),
        "description":"Invented application that asks for a hostname already in use.",
        "components":[{
            "id":component,"name":"Web","kind":"service","image":"nginxinc/nginx-unprivileged:alpine",
            "replicas":1,"cpuMillis":100,"memoryMib":64,"readiness":{"port":DEMO_PORT,"path":"/"}
        }],
        "environments":[{
            "id":Uuid::new_v4(),"name":"Production","clusterId":cluster,"namespace":"","overrides":{},
            "routes":[{"id":Uuid::new_v4(),"endpointId":endpoint,"hostname":HOSTNAME,"path":"/"}]
        }],
        "network":{
            "endpoints":[{
                "id":endpoint,"name":"HTTP","componentId":component,"port":DEMO_PORT,"protocol":"tcp"
            }],
            "connections":[]
        }
    })
}

fn check_domain(api: &Api, domain: Uuid) -> Result<Domain> {
    api.post(&format!("/domains/{domain}/check"), json!({}))
}

fn route_status(api: &Api, demo: &Seeded, route: Uuid) -> Result<Option<RouteStatus>> {
    Ok(api
        .get::<Vec<EnvironmentRoutes>>(&format!("/applications/{}/routes", demo.application))?
        .into_iter()
        .filter(|entry| entry.environment_id == demo.environment)
        .flat_map(|entry| entry.routes)
        .find(|status| status.id == route))
}

/// Waits until the API shows the route in the `expected` state, printing each
/// state it goes through.
fn watch_route(
    api: &Api,
    demo: &Seeded,
    route: Uuid,
    limit: Duration,
    expected: &str,
    done: impl Fn(&RouteStatus) -> bool,
) -> Result<()> {
    let mut last = String::new();
    poll(&format!("the route to be {expected}"), limit, || {
        let status = route_status(api, demo, route)?.context("the API does not list the route")?;
        let summary = status.summary();
        if summary != last {
            println!("Route {HOSTNAME}: {summary}");
            last = summary;
        }
        Ok(done(&status).then_some(()))
    })
}

/// The name of the ready Traefik pod on `node`, once the node carries the
/// public entry label.
fn traefik_ready(lima: &Lima<'_>, paths: &Paths, node: &str) -> Result<Option<String>> {
    let pod = kube(
        lima,
        paths,
        r#"node=$1
if [ "$(kube get node "$node" -o jsonpath='{.metadata.labels.node-restriction\.kubernetes\.io/k1ss-gateway}')" != true ]; then
    exit 0
fi
kube -n kube-system get pods -l app.kubernetes.io/name=traefik --field-selector "spec.nodeName=$node" -o json |
    jq -r '[.items[] | select(.metadata.deletionTimestamp == null)
        | select(any(.status.conditions[]?; .type == "Ready" and .status == "True"))
        | .metadata.name] | first // empty'"#,
        &[node],
    )?;
    Ok((!pod.is_empty()).then_some(pod))
}

/// From a pod of another namespace, the cluster answers (Traefik's Service
/// replies) but the Service of the exposed component does not.
fn isolation_from_namespace(
    lima: &Lima<'_>,
    paths: &Paths,
    namespace: &str,
    target_namespace: &str,
    backend: &str,
) -> Result<String> {
    let (service, port) = backend
        .split_once(':')
        .context("The Ingress backend has no port")?;
    let output = kube(
        lima,
        paths,
        r#"namespace=$1 target=$2 service=$3 port=$4
address=$(kube -n "$target" get service "$service" -o jsonpath='{.spec.clusterIP}')
endpoints=$(kube -n "$target" get endpointslices -l "kubernetes.io/service-name=$service" \
    -o jsonpath='{.items[*].endpoints[*].addresses[*]}')
if [ -z "$address" ] || [ -z "$endpoints" ]; then
    echo "Service $service has no address or no endpoint" >&2
    exit 1
fi
kube create namespace "$namespace" > /dev/null
kube -n "$namespace" run probe --image=docker.io/library/busybox:1.37.0 --restart=Never \
    --command -- sh -c 'trap "exit 0" TERM; sleep 3600 & wait' > /dev/null
kube -n "$namespace" wait --for=condition=Ready pod/probe --timeout=150s > /dev/null
fetch() {
    kube -n "$namespace" exec probe -- sh -c 'wget -T 5 -q -O /dev/null "$1" 2>&1; echo "exit=$?"' -- "$1" 2>&1 |
        tr '\n' ' '
}
printf '%s|%s|%s\n' "$address:$port" "$(fetch http://traefik.kube-system.svc.cluster.local/)" \
    "$(fetch "http://$address:$port/")""#,
        &[namespace, target_namespace, service, port],
    )?;
    let mut parts = output.splitn(3, '|');
    let (address, control, target) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default().trim(),
        parts.next().unwrap_or_default().trim(),
    );
    ensure!(
        control.contains("404"),
        "the probe pod cannot reach Traefik's Service: {control}"
    );
    ensure!(
        blocked(target),
        "a pod of {namespace} reached {service} at {address}, or the fetch did not run: {target}"
    );
    let answer = target
        .rsplit_once(" exit=")
        .map_or(target, |(answer, _)| answer);
    Ok(format!(
        "from {namespace} Traefik's Service answered 404 and {service} {address} gave \"{}\"",
        answer.trim()
    ))
}

/// From Traefik's network namespace on the agent VM, the exposed component
/// answers and the other component of the demo does not.
fn isolation_from_traefik(
    lima: &Lima<'_>,
    paths: &Paths,
    lab: &Lab,
    demo: &Seeded,
) -> Result<String> {
    let addresses = kube(
        lima,
        paths,
        r#"namespace=$1
shift
for component in "$@"; do
    kube -n "$namespace" get pods -l "k1ss.dev/component=$component" -o json |
        jq -r '[.items[] | select(.metadata.deletionTimestamp == null and .status.podIP != null)
            | .status.podIP] | first // "none"'
done"#,
        &[
            &lab.namespace,
            &demo.stateful.to_string(),
            &demo.web.to_string(),
        ],
    )?;
    let (exposed, hidden) = addresses
        .split_once('\n')
        .context("Unexpected pod address listing")?;
    ensure!(
        exposed != "none" && hidden != "none",
        "the demo pods have no address (Stateful web {exposed}, Web {hidden})"
    );
    let codes = capture(
        lima,
        paths,
        AGENT,
        r#"exposed=$1 hidden=$2 port=$3
pid=$(pgrep -xn traefik)
code() { nsenter -t "$pid" -n curl -s -o /dev/null -w '%{http_code}' --max-time 5 "http://$1:$port/" || true; }
printf '%s %s\n' "$(code "$exposed")" "$(code "$hidden")""#,
        &[exposed, hidden, &DEMO_PORT.to_string()],
    )?;
    let (exposed_code, hidden_code) = codes
        .split_once(' ')
        .context("Unexpected Traefik probe output")?;
    ensure!(
        exposed_code == "200",
        "Traefik cannot reach the exposed Stateful web pod {exposed}: HTTP {exposed_code}"
    );
    ensure!(
        hidden_code == "000",
        "Traefik reached the Web pod {hidden}, which no route exposes: HTTP {hidden_code}"
    );
    Ok(format!(
        "from Traefik the Stateful web pod {exposed} answered 200 and the Web pod {hidden} did not answer"
    ))
}

/// Signs in to the Controller API at `$2` with the JSON body read from the
/// standard input; the arguments after `$3` go to curl. `owner` signs in
/// once and prints the HTTP status and `Retry-After`, then the response
/// body; after a success it also prints the session list and signs out.
/// `failures` signs in again while the answer is 401, at most `$3` times,
/// prints the status and `Retry-After` of each attempt, then the last body.
const SIGN_IN: &str = r#"action=$1 base=$2 count=$3
shift 3
options=("$@")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
: > "$work/cookies"
cat > "$work/request"
call() {
    path=$1
    shift
    curl -sS --max-time 10 "${options[@]}" -b "$work/cookies" -c "$work/cookies" \
        -D "$work/headers" -o "$work/body" -w '%{http_code}' "$@" "$base/api/auth/$path"
}
sign_in() {
    code=$(call sign-in/email -H 'Content-Type: application/json' --data-binary "@$work/request")
    retry=$(grep -i '^retry-after:' "$work/headers" | tr -dc '0-9')
    printf '%s %s\n' "$code" "${retry:--}"
}
body() {
    tr -d '\r\n' < "$work/body"
    printf '\n'
}
case $action in
owner)
    sign_in
    body
    if [ "$code" = 200 ]; then
        if [ "$(call list-sessions)" != 200 ]; then
            echo "Listing the sessions failed" >&2
            exit 1
        fi
        body
        if [ "$(call sign-out -X POST)" != 200 ]; then
            echo "Signing out failed" >&2
            exit 1
        fi
    fi
    ;;
failures)
    for _ in $(seq "$count"); do
        sign_in
        if [ "$code" != 401 ]; then
            break
        fi
    done
    body
    ;;
*)
    echo "Unknown action $action" >&2
    exit 1
    ;;
esac
"#;

/// The first line printed by [`SIGN_IN`] for one attempt.
struct Answer {
    status: String,
    retry_after: Option<u64>,
}

impl Answer {
    fn parse(line: &str) -> Result<Self> {
        let (status, retry_after) = line
            .split_once(' ')
            .with_context(|| format!("Unexpected sign-in output: {line}"))?;
        Ok(Self {
            status: status.to_owned(),
            retry_after: match retry_after {
                "-" => None,
                seconds => Some(seconds.parse().context("Unexpected Retry-After")?),
            },
        })
    }
}

/// The `message` of an API error body, never the body itself: a successful
/// sign-in body holds the session token.
fn message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|body| body["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "no message".to_owned())
}

/// Who signs in through [`SIGN_IN`].
#[derive(Clone, Copy)]
enum Signer {
    /// The lab owner with the right password, once.
    Owner,
    /// An unknown account with a wrong password, until the limit.
    Intruder,
}

impl Signer {
    fn action(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Intruder => "failures",
        }
    }

    fn body(self) -> Value {
        let (email, password) = match self {
            Self::Owner => (LAB_OWNER_EMAIL, LAB_OWNER_PASSWORD),
            Self::Intruder => (INTRUDER_EMAIL, WRONG_PASSWORD),
        };
        json!({"email":email,"password":password,"rememberMe":false})
    }
}

/// Runs [`SIGN_IN`] in `machine` for `signer`.
fn sign_in(
    lima: &Lima<'_>,
    paths: &Paths,
    machine: &str,
    signer: Signer,
    base: &str,
    options: &[&str],
) -> Result<String> {
    let body = signer.body();
    let count = MAX_FAILURES.to_string();
    let mut args = vec![signer.action(), base, &count];
    args.extend_from_slice(options);
    capture_input(
        lima,
        paths,
        machine,
        SIGN_IN,
        &args,
        body.to_string().as_bytes(),
    )
}

/// The curl options that reach the Controller domain through `controller`,
/// the controller VM's public address, as a browser would.
fn through_passthrough(controller: Ipv4Addr) -> [String; 6] {
    [
        "--cacert".to_owned(),
        format!("{}/issuer-root.pem", tls::PEBBLE_STATE),
        "--resolve".to_owned(),
        format!("{}:443:{controller}", tls::DOMAIN),
        "-H".to_owned(),
        format!("Origin: https://{}", tls::DOMAIN),
    ]
}

/// While the controller serves its certificate: the passthrough route
/// exists, and the lab owner signs in from the agent VM through the
/// controller VM's public address. Traefik passes the connection to the
/// relay listener with a PROXY header, so the new session records the agent
/// VM's address; without the passthrough and the header it would be a pod,
/// WireGuard or loopback address, or the request would fail.
fn relayed_sign_in(
    lima: &Lima<'_>,
    paths: &Paths,
    lab: &Lab,
    controller: Ipv4Addr,
) -> Result<String> {
    let expected = format!("HostSNI(`{}`)", tls::DOMAIN);
    let rule = poll(
        "the passthrough route of the Controller",
        ROLE_LIMIT,
        || {
            let rule = kube(
                lima,
                paths,
                r#"kube -n k1ss-system get ingressroutetcp k1ss-controller -o jsonpath='{.spec.routes[0].match}'"#,
                &[],
            )?;
            ensure!(rule == expected, "the passthrough route matches {rule}");
            Ok(Some(rule))
        },
    )?;
    let options = through_passthrough(controller);
    let options: Vec<&str> = options.iter().map(String::as_str).collect();
    let base = format!("https://{}", tls::DOMAIN);
    let mut waits = 0;
    let output = loop {
        let output = sign_in(lima, paths, AGENT, Signer::Owner, &base, &options)?;
        let mut lines = output.lines();
        let answer = Answer::parse(lines.next().unwrap_or_default())?;
        match (answer.status.as_str(), answer.retry_after) {
            ("200", _) => break output,
            ("429", Some(seconds)) if waits < SIGN_IN_WAITS => {
                waits += 1;
                let wait = retry_wait(seconds)?;
                println!(
                    "The owner's sign-in from the agent VM is limited, retrying in {seconds} s ..."
                );
                thread::sleep(wait);
            }
            (status, _) => bail!(
                "the owner's sign-in through {} answered {status}: {}",
                lab.controller,
                message(lines.next().unwrap_or_default())
            ),
        }
    };
    let mut lines = output.lines().skip(1);
    let recorded = session_address(
        lines.next().unwrap_or_default(),
        lines.next().unwrap_or_default(),
    )?;
    recorded_by_agent(&recorded, lab.agent)?;
    Ok(format!(
        "{rule} passthrough, the owner signed in to https://{} via {} and the session records {recorded}, the agent VM",
        tls::DOMAIN,
        lab.controller
    ))
}

/// How long to wait before signing in again after a 429 with `Retry-After`
/// `seconds`: one second more, and never more than [`LONGEST_WAIT`] plus one
/// second. A longer `Retry-After` is an error, not a longer wait.
fn retry_wait(seconds: u64) -> Result<Duration> {
    ensure!(
        seconds <= LONGEST_WAIT,
        "the owner's sign-in asks to retry after {seconds} s, more than {LONGEST_WAIT} s"
    );
    Ok(Duration::from_secs(seconds + 1))
}

/// The address recorded for the session of a sign-in body, read from the
/// session list.
fn session_address(signed_in: &str, sessions: &str) -> Result<String> {
    let signed_in: Value = serde_json::from_str(signed_in).context("Invalid sign-in response")?;
    let id = signed_in["session"]["id"]
        .as_str()
        .context("The sign-in response has no session")?;
    let sessions: Vec<Value> = serde_json::from_str(sessions).context("Invalid session list")?;
    let session = sessions
        .iter()
        .find(|session| session["id"] == id)
        .context("The new session is not listed")?;
    Ok(session["ipAddress"]
        .as_str()
        .unwrap_or("no address")
        .to_owned())
}

/// Fails unless the session records the agent VM's address, and names what
/// another address means.
fn recorded_by_agent(recorded: &str, agent: Ipv4Addr) -> Result<()> {
    if recorded == agent.to_string() {
        return Ok(());
    }
    let reason = match recorded.parse::<Ipv4Addr>() {
        Ok(address) if address.octets()[0] == 172 => {
            ": a pod address, the relay used Traefik's address and not the PROXY source"
        }
        Ok(address) if address.octets()[..2] == [10, 77] => {
            ": a WireGuard address, the request did not come from the agent VM"
        }
        Ok(address) if address.is_loopback() => {
            ": loopback, the request did not go through Traefik"
        }
        _ => "",
    };
    bail!("the session records {recorded}, not the agent VM {agent}{reason}")
}

/// From the agent VM through the passthrough, wrong passwords for an unknown
/// account are refused with 429 within the failures the address is allowed,
/// while the owner still signs in from the controller VM's loopback address.
fn sign_in_limit(lima: &Lima<'_>, paths: &Paths, controller: Ipv4Addr) -> Result<String> {
    let options = through_passthrough(controller);
    let options: Vec<&str> = options.iter().map(String::as_str).collect();
    let output = sign_in(
        lima,
        paths,
        AGENT,
        Signer::Intruder,
        &format!("https://{}", tls::DOMAIN),
        &options,
    )?;
    let limited = limited(&output)?;
    let local = sign_in(lima, paths, CONTROLLER, Signer::Owner, PLAIN_BASE, &[])?;
    let mut lines = local.lines();
    let answer = Answer::parse(lines.next().unwrap_or_default())?;
    ensure!(
        answer.status == "200",
        "after the limit, the owner's sign-in at {PLAIN_BASE} from the controller VM answered {}: {}",
        answer.status,
        message(lines.next().unwrap_or_default())
    );
    Ok(format!(
        "{limited}; the owner still signs in at {PLAIN_BASE} from the controller VM"
    ))
}

/// Checks the attempts printed by [`SIGN_IN`] `failures`: 401 at least once,
/// then 429 within [`MAX_FAILURES`] attempts with a `Retry-After` of at most
/// [`LONGEST_WAIT`] seconds and the limit message.
fn limited(output: &str) -> Result<String> {
    let lines: Vec<&str> = output.lines().collect();
    let (body, attempts) = lines
        .split_last()
        .context("The failed sign-ins printed nothing")?;
    let answers = attempts
        .iter()
        .map(|line| Answer::parse(line))
        .collect::<Result<Vec<_>>>()?;
    let (last, failures) = answers
        .split_last()
        .context("No failed sign-in was attempted")?;
    ensure!(
        failures.iter().all(|answer| answer.status == "401"),
        "a wrong password was not refused with 401 before the limit"
    );
    ensure!(
        last.status == "429",
        "{} wrong passwords in a row were not limited, the last answered {}: {}",
        answers.len(),
        last.status,
        message(body)
    );
    ensure!(
        !failures.is_empty(),
        "the first wrong password was already limited"
    );
    let seconds = last
        .retry_after
        .context("the 429 answer has no Retry-After")?;
    ensure!(
        (1..=LONGEST_WAIT).contains(&seconds),
        "the 429 answer asks to retry after {seconds} s"
    );
    let text = message(body);
    ensure!(text == LIMIT_MESSAGE, "the 429 answer says \"{text}\"");
    Ok(format!(
        "{} wrong passwords answered 401, the next 429 with Retry-After {seconds} and \"{text}\"",
        failures.len()
    ))
}

/// A plain HTTP answer seen through a public entry.
struct Plain {
    status: String,
    location: String,
    body: String,
}

/// Requests `http://<HOSTNAME><target>` through the public entry `address`.
fn plain(
    lima: &Lima<'_>,
    paths: &Paths,
    address: Ipv4Addr,
    method: &str,
    target: &str,
) -> Result<Plain> {
    let output = capture(
        lima,
        paths,
        CONTROLLER,
        PLAIN,
        &[HOSTNAME, &address.to_string(), method, target],
    )?;
    let (head, body) = output.split_once('\n').unwrap_or((&output, ""));
    let (status, location) = head.split_once(' ').unwrap_or((head, ""));
    Ok(Plain {
        status: status.to_owned(),
        location: location.to_owned(),
        body: body.to_owned(),
    })
}

/// Checks that plain HTTP answers a `GET` with `301` and a `POST` with `308`,
/// both to the same URL over HTTPS: Traefik's permanent redirect.
fn plain_redirect(lima: &Lima<'_>, paths: &Paths, agent: Ipv4Addr) -> Result<String> {
    let expected = format!("https://{HOSTNAME}{REDIRECTED}");
    let get = poll("the plain HTTP redirect", SERVE_LIMIT, || {
        let answer = plain(lima, paths, agent, "GET", REDIRECTED)?;
        Ok((answer.status == "301").then_some(answer))
    })
    .with_context(|| format!("http://{HOSTNAME}{REDIRECTED} does not redirect"))?;
    ensure!(
        get.location == expected,
        "GET redirected to {}, not {expected}",
        get.location
    );
    let post = plain(lima, paths, agent, "POST", REDIRECTED)?;
    ensure!(
        post.status == "308" && post.location == expected,
        "POST answered {} {}, not 308 {expected}",
        post.status,
        post.location
    );
    Ok(format!(
        "http://{HOSTNAME}{REDIRECTED} answers GET {} and POST {} to {expected}",
        get.status, post.status
    ))
}

/// Stands in for a cert-manager v1.22 HTTP-01 solver: an Ingress of the same
/// shape (no Traefik annotation, class `traefik`, the hostname, the path
/// `/.well-known/acme-challenge/<token>` of type `ImplementationSpecific`),
/// <https://github.com/cert-manager/cert-manager/blob/v1.22.0/pkg/issuer/acme/http/ingress.go>,
/// pointing at the demo backend. Its path must reach the backend over plain
/// HTTP while any other challenge path is redirected.
fn solver_reached(
    lima: &Lima<'_>,
    paths: &Paths,
    resources: &mut Resources<'_>,
    agent: Ipv4Addr,
    namespace: &str,
    backend: &str,
) -> Result<String> {
    let (service, port) = backend
        .split_once(':')
        .context("Unexpected backend Service")?;
    let port: u16 = port.parse().context("Unexpected backend port")?;
    let token = Uuid::new_v4().simple().to_string();
    let path = format!("/.well-known/acme-challenge/{token}");
    let solver = json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "Ingress",
        "metadata": {
            "name": SOLVER,
            "namespace": namespace,
            "annotations": {"nginx.ingress.kubernetes.io/whitelist-source-range": "0.0.0.0/0,::/0"}
        },
        "spec": {
            "ingressClassName": "traefik",
            "rules": [{"host": HOSTNAME, "http": {"paths": [{
                "path": path,
                "pathType": "ImplementationSpecific",
                "backend": {"service": {"name": service, "port": {"number": port}}}
            }]}}]
        }
    });
    resources.solver = Some(namespace.to_owned());
    capture_input(
        lima,
        paths,
        CONTROLLER,
        &format!("{KUBE}kube apply -f - > /dev/null"),
        &[],
        solver.to_string().as_bytes(),
    )?;
    let reached = poll("the stand-in solver over plain HTTP", SERVE_LIMIT, || {
        let answer = plain(lima, paths, agent, "GET", &path)?;
        Ok((answer.status == "404" && answer.body.contains("nginx")).then_some(answer))
    })
    .context("the challenge path does not reach the solver backend")?;
    let other = plain(
        lima,
        paths,
        agent,
        "GET",
        "/.well-known/acme-challenge/unknown",
    )?;
    ensure!(
        other.status == "301",
        "a challenge path without solver answered {}, not the redirect",
        other.status
    );
    remove_solver(lima, paths, namespace)?;
    resources.solver = None;
    Ok(format!(
        "the solver path reached the backend ({} from nginx, no redirect), another challenge path got {}",
        reached.status, other.status
    ))
}

fn remove_solver(lima: &Lima<'_>, paths: &Paths, namespace: &str) -> Result<()> {
    kube(
        lima,
        paths,
        r#"kube -n "$1" delete "ingress/$2" --ignore-not-found > /dev/null"#,
        &[namespace, SOLVER],
    )
    .map(drop)
}

/// Fetches `https://<host>/` through the public entry `address`.
fn fetch(
    lima: &Lima<'_>,
    paths: &Paths,
    host: &str,
    address: Ipv4Addr,
    trusted: bool,
) -> Result<Fetched> {
    let output = capture(
        lima,
        paths,
        CONTROLLER,
        FETCH,
        &[
            host,
            &address.to_string(),
            if trusted { "trusted" } else { "any" },
            BUNDLE,
        ],
    )?;
    let mut lines = output.splitn(3, '\n');
    let (exit, status) = lines
        .next()
        .and_then(|line| line.split_once(' '))
        .context("Unexpected fetch output")?;
    Ok(Fetched {
        exit: exit.parse().context("Unexpected curl exit code")?,
        status: status.to_owned(),
        error: lines.next().unwrap_or_default().to_owned(),
        body: lines.next().unwrap_or_default().to_owned(),
    })
}

fn kube(lima: &Lima<'_>, paths: &Paths, script: &str, args: &[&str]) -> Result<String> {
    capture(lima, paths, CONTROLLER, &format!("{KUBE}{script}"), args)
}

/// Runs `script` as root in `machine` and returns its standard output.
fn capture(
    lima: &Lima<'_>,
    paths: &Paths,
    machine: &str,
    script: &str,
    args: &[&str],
) -> Result<String> {
    let output = lima
        .shell(machine, &paths.root)
        .args(["sudo", "-n", "bash", "-ec", script, "k1ss-lab"])
        .args(args)
        .output()
        .context("Failed to launch limactl")?;
    stdout(&output)
}

/// Runs `script` as root in `machine` with `input` on its standard input and
/// returns its standard output.
fn capture_input(
    lima: &Lima<'_>,
    paths: &Paths,
    machine: &str,
    script: &str,
    args: &[&str],
    input: &[u8],
) -> Result<String> {
    let mut child = lima
        .shell(machine, &paths.root)
        .args(["sudo", "-n", "bash", "-ec", script, "k1ss-lab"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to launch limactl")?;
    let sent = child
        .stdin
        .take()
        .context("Missing Lima input pipe")?
        .write_all(input);
    let output = child.wait_with_output()?;
    sent?;
    stdout(&output)
}

/// The standard output of a script that succeeded, or the last line of its
/// error output.
fn stdout(output: &Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("the command failed")
            .trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Calls `probe` every 3 seconds until it returns a value, for at most
/// `limit`. An error counts as a pending answer: it is reported if the last
/// attempt failed.
fn poll<T>(
    description: &str,
    limit: Duration,
    mut probe: impl FnMut() -> Result<Option<T>>,
) -> Result<T> {
    let deadline = Instant::now() + limit;
    loop {
        let failed = match probe() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => None,
            Err(error) => Some(format!("{error:#}")),
        };
        if Instant::now() >= deadline {
            match failed {
                Some(error) => bail!("Timed out waiting for {description}, last error: {error}"),
                None => bail!("Timed out waiting for {description}"),
            }
        }
        thread::sleep(Duration::from_secs(3));
    }
}

/// Runs check `number`, prints its result and names it in the error.
fn check<T>(number: usize, title: &str, run: impl FnOnce() -> Result<(String, T)>) -> Result<T> {
    match run() {
        Ok((detail, value)) => {
            println!("PASS {number}/{CHECKS} {title}: {detail}");
            Ok(value)
        }
        Err(error) => {
            println!("FAIL {number}/{CHECKS} {title}: {error:#}");
            bail!("Route check {number} failed: {error:#}")
        }
    }
}

/// Whether a fetch shows the target unreachable: `wget` ran, got no HTTP
/// answer and exited with an error. A failed `kubectl exec` proves nothing.
fn blocked(target: &str) -> bool {
    !target.contains("HTTP/")
        && target
            .rsplit_once("exit=")
            .map_or(target.strip_prefix("exit="), |(_, code)| Some(code))
            .and_then(|code| code.trim().parse::<u32>().ok())
            .is_some_and(|code| code != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposure_config_points_at_the_lab_servers_and_keeps_other_settings() -> Result<()> {
        let original = "# keep this comment\n[server]\nport = 5477\n\n[wireguard]\nendpoint = \"192.168.104.1:51820\"\n";
        let agent = Ipv4Addr::new(192, 168, 104, 3);
        let result = exposure_config(original, agent)?;
        let parsed: toml_edit::DocumentMut = result.parse()?;
        assert_eq!(
            parsed["exposure"]["acme_directory"].as_str(),
            Some("https://192.168.104.3:14000/dir")
        );
        assert_eq!(
            parsed["exposure"]["acme_root_certificate"].as_str(),
            Some(BUNDLE)
        );
        assert_eq!(
            parsed["exposure"]["nameserver"].as_str(),
            Some("192.168.104.3:8053")
        );
        assert_eq!(
            parsed["exposure"]["private_addresses"].as_bool(),
            Some(true)
        );
        assert!(result.contains("# keep this comment"));
        assert!(result.contains("192.168.104.1:51820"));
        assert_eq!(exposure_config(&result, agent)?, result);

        let moved = exposure_config(&result, Ipv4Addr::new(192, 168, 104, 9))?;
        assert!(moved.contains("https://192.168.104.9:14000/dir"));
        assert!(!moved.contains("192.168.104.3"));
        Ok(())
    }

    #[test]
    fn exposure_config_keeps_an_existing_contact() -> Result<()> {
        let original =
            "[exposure]\nacme_contact = \"mailto:ops@vaulnaire.test\"\nprivate_addresses = false\n";
        let result = exposure_config(original, Ipv4Addr::new(192, 168, 104, 3))?;
        let parsed: toml_edit::DocumentMut = result.parse()?;
        assert_eq!(
            parsed["exposure"]["acme_contact"].as_str(),
            Some("mailto:ops@vaulnaire.test")
        );
        assert_eq!(
            parsed["exposure"]["private_addresses"].as_bool(),
            Some(true)
        );
        Ok(())
    }

    #[test]
    fn only_a_failed_fetch_proves_the_isolation() {
        assert!(blocked("wget: download timed out exit=1"));
        assert!(blocked("exit=143"));
        assert!(!blocked("exit=0"));
        assert!(!blocked("HTTP/1.1 200 OK exit=1"));
        // The exec itself failed: wget never ran, nothing is proven.
        assert!(!blocked(
            "error: unable to upgrade connection: pod not found"
        ));
        assert!(!blocked(""));
    }

    #[test]
    fn only_routes_of_the_test_domain_are_swept() {
        assert!(within_domain(&json!({"hostname":HOSTNAME})));
        assert!(within_domain(&json!({"hostname":UNROUTED})));
        assert!(!within_domain(&json!({"hostname":DOMAIN})));
        assert!(!within_domain(
            &json!({"hostname":"www.auberge-de-marnegrise.test"})
        ));
        assert!(!within_domain(
            &json!({"hostname":"www.not-hotel-vaulnaire.k1ss.test"})
        ));
    }

    const LIMITED: &str = r#"{"message":"Too many failed attempts. Try again in 1 minute."}"#;

    #[test]
    fn the_wrong_passwords_go_to_an_unknown_account() {
        let owner = Signer::Owner.body();
        assert_eq!(owner["email"], LAB_OWNER_EMAIL);
        assert_eq!(owner["password"], LAB_OWNER_PASSWORD);
        let intruder = Signer::Intruder.body();
        assert_eq!(intruder["email"], INTRUDER_EMAIL);
        assert_ne!(intruder["email"], LAB_OWNER_EMAIL);
        assert_eq!(intruder["password"], WRONG_PASSWORD);
        assert_eq!(Signer::Owner.action(), "owner");
        assert_eq!(Signer::Intruder.action(), "failures");
    }

    #[test]
    fn the_owner_waits_out_at_most_the_longest_wait() -> Result<()> {
        assert_eq!(retry_wait(1)?, Duration::from_secs(2));
        assert_eq!(
            retry_wait(LONGEST_WAIT)?,
            Duration::from_secs(LONGEST_WAIT + 1)
        );
        let refused = retry_wait(LONGEST_WAIT + 1).unwrap_err().to_string();
        assert!(refused.contains("61 s"), "{refused}");
        assert!(retry_wait(u64::MAX).is_err());
        Ok(())
    }

    #[test]
    fn the_limit_needs_401s_then_a_429_with_its_wait_and_message() -> Result<()> {
        let tenth = format!("{}429 60\n{LIMITED}", "401 -\n".repeat(10));
        assert_eq!(
            limited(&tenth)?,
            format!(
                "10 wrong passwords answered 401, the next 429 with Retry-After 60 and \"{LIMIT_MESSAGE}\""
            )
        );
        limited(&format!("401 -\n429 1\n{LIMITED}"))?;

        let unlimited = format!(
            "{}{{\"message\":\"Invalid credentials or expired session\"}}",
            "401 -\n".repeat(MAX_FAILURES)
        );
        let missing = limited(&unlimited).unwrap_err().to_string();
        assert!(missing.contains("were not limited"), "{missing}");
        for refused in [
            format!("429 30\n{LIMITED}"),
            format!("401 -\n429 -\n{LIMITED}"),
            format!("401 -\n429 0\n{LIMITED}"),
            format!("401 -\n429 61\n{LIMITED}"),
            "401 -\n429 30\n{\"message\":\"Invalid credentials or expired session\"}".to_owned(),
            format!("401 -\n403 -\n429 30\n{LIMITED}"),
            "401 -\n429 30".to_owned(),
        ] {
            assert!(limited(&refused).is_err(), "{refused}");
        }
        Ok(())
    }

    #[test]
    fn the_session_of_the_sign_in_must_record_the_agent_vm() -> Result<()> {
        let signed_in = r#"{"user":{"id":"u1"},"session":{"id":"s2","token":"s2"}}"#;
        let sessions =
            r#"[{"id":"s1","ipAddress":"127.0.0.1"},{"id":"s2","ipAddress":"192.168.104.3"}]"#;
        let recorded = session_address(signed_in, sessions)?;
        assert_eq!(recorded, "192.168.104.3");
        let agent = Ipv4Addr::new(192, 168, 104, 3);
        recorded_by_agent(&recorded, agent)?;

        for (recorded, reason) in [
            ("172.16.0.53", "pod address"),
            ("10.77.0.1", "WireGuard"),
            ("127.0.0.1", "loopback"),
            ("192.168.104.1", "not the agent VM"),
            ("no address", "not the agent VM"),
        ] {
            let error = recorded_by_agent(recorded, agent).unwrap_err().to_string();
            assert!(error.contains(reason), "{recorded}: {error}");
        }
        assert!(
            session_address(signed_in, r#"[{"id":"s1","ipAddress":"192.168.104.3"}]"#).is_err()
        );
        assert_eq!(
            session_address(signed_in, r#"[{"id":"s2","ipAddress":null}]"#)?,
            "no address"
        );
        Ok(())
    }

    #[test]
    fn errors_show_the_api_message_and_never_the_body() {
        assert_eq!(message(LIMITED), LIMIT_MESSAGE);
        assert_eq!(
            message(r#"{"user":{"id":"u1"},"session":{"token":"secret"}}"#),
            "no message"
        );
        assert_eq!(message("<html>"), "no message");
    }

    #[test]
    fn the_second_application_asks_for_the_demo_hostname() {
        let second = second_application(Uuid::new_v4(), "0a1b2c3d");
        let route = &second["environments"][0]["routes"][0];
        assert_eq!(route["hostname"], HOSTNAME);
        assert_eq!(route["endpointId"], second["network"]["endpoints"][0]["id"]);
        assert!(
            second["name"]
                .as_str()
                .is_some_and(|name| name.starts_with(SECOND_PREFIX))
        );
    }
}
