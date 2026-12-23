//! `stack-test`: pushes an invented monorepo with two Dockerfiles, creates an
//! application from the components the controller proposes plus a
//! PostgreSQL database connected to `api`, and checks the whole stack: the
//! connection variables, the password kept out of every readable place, the
//! network isolation, a rebuild on push and the data across a pod deletion,
//! an agent VM restart and a renamed variable. The controller is reached
//! through its HTTP API and Git endpoint; the cluster is inspected from the
//! controller VM with the admin kubeconfig of the nodes.

use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    api::{Api, Rejected},
    demo::{lab_cluster, wait_for},
    port,
};
use crate::{
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};

/// Every application of this test starts with this name, so a later run
/// finds what an interrupted one left.
const PREFIX: &str = "Auberge de Marnegrise stack test";
const AGENT_NODE: &str = "lima-k1ss-agent";
const VERSION: u8 = 17;
const DATABASE: &str = "marnegrise";
const USER: &str = "marnegrise";
const DATA_PATH: &str = "/var/lib/postgresql/data";
const DATABASE_UID: u32 = 999;
const API_PORT: u16 = 8080;
const WEB_PORT: u16 = 3000;
const REGISTRY: &str = "10.77.0.1:5000/k1ss/";
const BUILD_LIMIT: Duration = Duration::from_secs(900);
const DEPLOY_LIMIT: Duration = Duration::from_secs(420);
const POD_LIMIT: Duration = Duration::from_secs(300);
const AGENT_LIMIT: Duration = Duration::from_secs(600);
/// Seconds `nc` waits for a connection.
const CONNECT_TIMEOUT: u64 = 5;
const CHECKS: usize = 9;

/// The root of the monorepo: `web` copies all of it.
const PACKAGE_JSON: &str = r#"{
  "name": "auberge-marnegrise",
  "private": true,
  "workspaces": ["apps/*"]
}
"#;
/// `api` only needs `psql` from the official image and `nc` from BusyBox.
/// It runs as the image's `postgres` account, by number so that the kubelet
/// can check it is not root, and sleeps: nothing listens on its port.
const API_DOCKERFILE: &str = r#"FROM busybox:1.37 AS tools

FROM postgres:17
COPY --from=tools /bin/busybox /usr/local/bin/busybox
COPY release.txt /srv/release.txt
USER 999:999
EXPOSE 8080
ENTRYPOINT ["/bin/sh", "-c", "trap 'exit 0' TERM; sleep infinity & wait"]
"#;
/// `web` builds from the root like a workspace package: it copies the whole
/// repository and names its own folder, which is the only hint that the
/// context is the root, since no file it copies is missing from its folder.
const WEB_DOCKERFILE: &str = r#"FROM busybox:1.37
WORKDIR /srv
COPY . .
WORKDIR /srv/apps/web
USER 65534
EXPOSE 3000
CMD ["httpd", "-f", "-p", "3000", "-h", "/srv/apps/web"]
"#;

/// Runs `kubectl` as the cluster admin from the controller VM.
const KUBE: &str = r#"set -euo pipefail
binary=$(/usr/local/libexec/k1ss/k1ss stage-k3s)
kube() { "$binary" kubectl --kubeconfig /etc/k1ss/k3s/admin.yaml --server https://10.77.0.1:6443 --request-timeout=20s "$@"; }
"#;

/// The live pods of a component: readiness, node, image, user and
/// environment, with secret references but never secret values.
const PODS: &str = r#"kube -n "$1" get pods -l "k1ss.dev/component=$2" -o json |
    jq -c '[.items[] | select(.metadata.deletionTimestamp == null) | {
        name: .metadata.name,
        uid: .metadata.uid,
        node: (.spec.nodeName // ""),
        ready: ([.status.conditions[]? | select(.type == "Ready" and .status == "True")] | length > 0),
        image: .spec.containers[0].image,
        runAsUser: .spec.securityContext.runAsUser,
        env: [.spec.containers[0].env[]? | {
            name, value, secret: (.valueFrom.secretKeyRef // null)
        }]
    }]'"#;

/// Counts the controller database files, those holding the secret value or
/// its base64 form, read on the first two input lines, and those holding the
/// control text of the third line, which must be found for a zero to mean
/// anything. The patterns reach `grep` through a pipe from the `printf`
/// builtin, never through an argument list. Prints counts only. `grep` exits
/// with 1 when no file matches, a zero; any other failure, such as a file
/// that vanishes or cannot be read, fails the scan instead of counting less.
const DATABASE_SCAN: &str = r#"set -euo pipefail
IFS= read -r secret
IFS= read -r encoded
IFS= read -r control
test -n "$secret" && test -n "$encoded" && test -n "$control"
files=()
for file in "$@"; do
    if [ -f "$file" ]; then files+=("$file"); fi
done
count() {
    local listed status=0
    listed=$(grep -laF -f - "${files[@]}") || status=$?
    if [ "$status" -gt 1 ]; then
        echo "grep failed with status $status" >&2
        exit 2
    fi
    if [ -z "$listed" ]; then echo 0; else printf '%s\n' "$listed" | wc -l; fi
}
if [ "${#files[@]}" -eq 0 ]; then
    echo "0 0 0"
else
    found=$(printf '%s\n%s\n' "$secret" "$encoded" | count)
    controls=$(printf '%s\n' "$control" | count)
    printf '%s %s %s\n' "${#files[@]}" "$found" "$controls"
fi
"#;
/// The controller database and its write-ahead log, which hold the
/// configurations, the encrypted secrets and the stored release plans.
const DATABASE_FILES: [&str; 2] = ["/var/lib/k1ss/k1ss.db", "/var/lib/k1ss/k1ss.db-wal"];

/// The password while the run lasts, hidden in every printed text.
static PASSWORD: OnceLock<(String, String)> = OnceLock::new();

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Revision {
    application_id: Uuid,
    number: i32,
    configuration: Value,
}

#[derive(Deserialize)]
struct Token {
    id: Uuid,
    token: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Proposal {
    name: String,
    context: String,
    dockerfile: String,
    port: Option<u16>,
}

#[derive(Clone, Deserialize)]
struct Build {
    id: String,
    component: Option<Uuid>,
    phase: String,
    image: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    id: Uuid,
    environment_id: Uuid,
    images: Vec<String>,
    phase: String,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvironmentState {
    environment_id: Uuid,
    suspended: bool,
    phase: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pod {
    name: String,
    uid: String,
    node: String,
    ready: bool,
    image: String,
    run_as_user: Option<u32>,
    env: Vec<Variable>,
}

#[derive(Deserialize)]
struct Variable {
    name: String,
    value: Option<String>,
    secret: Option<SecretReference>,
}

#[derive(Deserialize)]
struct SecretReference {
    name: String,
    key: String,
}

impl Pod {
    fn variable(&self, name: &str) -> Option<&Variable> {
        self.env.iter().find(|variable| variable.name == name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.variable(name)
            .and_then(|variable| variable.value.as_deref())
    }
}

/// The invented identities of one run.
struct Fixture {
    run: String,
    name: String,
    repository: String,
    cluster: Uuid,
    environment: Uuid,
    api: Uuid,
    web: Uuid,
    database: Uuid,
    volume: Uuid,
    endpoint: Uuid,
    connection: Uuid,
}

impl Fixture {
    fn new(cluster: Uuid) -> Self {
        let run = Uuid::new_v4().simple().to_string()[..8].to_owned();
        Self {
            name: format!("{PREFIX} {run}"),
            repository: format!("auberge-marnegrise-stack-test-{run}"),
            run,
            cluster,
            environment: Uuid::new_v4(),
            api: Uuid::new_v4(),
            web: Uuid::new_v4(),
            database: Uuid::new_v4(),
            volume: Uuid::new_v4(),
            endpoint: Uuid::new_v4(),
            connection: Uuid::new_v4(),
        }
    }

    /// The row `api` writes: invented, and safe inside SQL quotes.
    fn guest(&self) -> String {
        format!("Auberge de Marnegrise guest {}", self.run)
    }

    fn service(&self) -> String {
        format!("endpoint-{}", self.endpoint.simple())
    }

    /// A Git component from a proposal, as the dashboard fills it. No CPU
    /// request: the lab worker has one CPU, mostly requested already, and a
    /// rolling update needs room for a second pod.
    fn component(&self, id: Uuid, proposal: &Proposal) -> Value {
        let mut component = json!({
            "id":id,"name":proposal.name,"kind":"service","image":null,"replicas":1,
            "memoryMib":128,
            "git":{
                "repository":self.repository,"branch":"main",
                "context":proposal.context,"dockerfile":proposal.dockerfile
            }
        });
        if id == self.web {
            component["readiness"] = json!({"port":WEB_PORT,"path":"/"});
        }
        component
    }

    /// The application from the two proposals, a PostgreSQL database with
    /// its volume and endpoint, and a connection from `api` only.
    fn configuration(&self, api: &Proposal, web: &Proposal) -> Value {
        json!({
            "name":self.name,
            "description":"Invented monorepo of the lab stack test.",
            "components":[
                self.component(self.api, api),
                self.component(self.web, web),
                {
                    "id":self.database,"name":"db","kind":"stateful","image":null,"replicas":1,
                    "memoryMib":256,
                    "postgres":{"version":VERSION,"database":DATABASE,"user":USER}
                }
            ],
            "environments":[{
                "id":self.environment,"name":"Stack test","clusterId":self.cluster,
                "namespace":"","overrides":{}
            }],
            "network":{
                "endpoints":[{
                    "id":self.endpoint,"name":"sql","componentId":self.database,
                    "port":5432,"protocol":"tcp"
                }],
                "connections":[{"id":self.connection,"sourceId":self.api,"endpointId":self.endpoint}]
            },
            "volumes":[{
                "id":self.volume,"name":"data","sizeMib":1024,
                "mount":{"componentId":self.database,"path":DATA_PATH,"readOnly":false}
            }]
        })
    }
}

/// The counts of a controller database scan.
struct Scan {
    files: u32,
    found: u32,
    controls: u32,
}

/// The names of the documents holding any of `needles`.
fn leaking<'a>(documents: &'a [(String, String)], needles: &[&str]) -> Vec<&'a str> {
    documents
        .iter()
        .filter(|(_, text)| {
            needles
                .iter()
                .any(|needle| !needle.is_empty() && text.contains(needle))
        })
        .map(|(name, _)| name.as_str())
        .collect()
}

/// The first 16 characters of a build ID, for messages.
fn short(id: &str) -> &str {
    id.get(..16).unwrap_or(id)
}

/// What the run created, removed on every exit path unless `keep` is set.
struct Resources<'run> {
    lima: &'run Lima<'run>,
    paths: &'run Paths,
    api: &'run Api,
    fixture: &'run Fixture,
    keep: bool,
    work: Option<PathBuf>,
    token: Option<Uuid>,
    application: Option<Uuid>,
    agent_stopped: bool,
}

impl Drop for Resources<'_> {
    fn drop(&mut self) {
        if self.agent_stopped {
            match start_agent(self.lima, self.paths) {
                Ok(()) => println!("Cleanup: started the agent VM again"),
                Err(error) => eprintln!("Cleanup: failed to start the agent VM: {error:#}"),
            }
        }
        if let Some(work) = &self.work
            && let Err(error) = fs::remove_dir_all(work)
        {
            eprintln!("Cleanup: failed to remove {}: {error}", work.display());
        }
        if self.keep {
            if let Some(application) = self.application {
                println!(
                    "Kept \"{}\" ({application}) and repository {} for a manual check",
                    self.fixture.name, self.fixture.repository
                );
            }
            return;
        }
        if let Some(application) = self.application {
            match retire(self.api, application) {
                Ok(outcome) => println!("Cleanup: \"{}\" {outcome}", self.fixture.name),
                Err(error) => eprintln!(
                    "Cleanup: \"{}\" ({application}) is left in place: {}",
                    self.fixture.name,
                    scrub(&format!("{error:#}"))
                ),
            }
        }
        if let Some(token) = self.token {
            match self
                .api
                .delete::<Value>(&format!("/repositories/tokens/{token}"), None)
            {
                Ok(_) => println!("Cleanup: revoked the push token"),
                Err(error) => eprintln!("Cleanup: failed to revoke the push token: {error:#}"),
            }
            println!(
                "Cleanup: repository {} stays on the controller, which has no repository deletion",
                self.fixture.repository
            );
        }
    }
}

/// Deletes an application that was never deployed. A deployed one needs a
/// controlled cleanup the API does not offer yet, so its environments are
/// suspended instead, which scales the workloads to zero and stops builds.
/// The database volume and its data stay, like every retained volume.
fn retire(api: &Api, application: Uuid) -> Result<&'static str> {
    let path = format!("/applications/{application}");
    let current: Revision = api.get(&path)?;
    match api.delete::<Value>(&path, Some(json!({"generation":current.number}))) {
        Ok(_) => return Ok("deleted"),
        Err(error) if status(&error) != Some(409) => return Err(error),
        Err(_) => {}
    }
    let states: Vec<EnvironmentState> = api.get(&format!("{path}/environments"))?;
    for state in states.iter().filter(|state| !state.suspended) {
        // The controller suspends only after a succeeded operation.
        ensure!(
            state.phase.as_deref() != Some("failed"),
            "its last deployment failed, which blocks the suspension until a deployment succeeds"
        );
        let url = format!("{path}/environments/{}/state", state.environment_id);
        wait_for("the environment suspension", DEPLOY_LIMIT, || {
            match api.post::<Value>(&url, json!({"suspended":true})) {
                Ok(_) => Ok(Some(())),
                Err(error) if status(&error) == Some(409) => Ok(None),
                Err(error) => Err(error),
            }
        })?;
    }
    Ok("suspended: the API cannot delete a deployed application yet")
}

pub(super) fn run(lima: &Lima<'_>, paths: &Paths, keep: bool) -> Result<()> {
    port::check()?;
    sweep_agent(lima, paths)?;
    let api = Api::login()?;
    let cluster = lab_cluster(&api)?.context(
        "The controller manages no lab K3s cluster. Run `cargo run -p k1ss-lab -- up --demo` \
         first: k3s-up provisions K3s outside the controller",
    )?;
    sweep(&api)?;
    let fixture = Fixture::new(cluster);
    println!(
        "Stack test \"{}\" with repository {}",
        fixture.name, fixture.repository
    );
    let mut resources = Resources {
        lima,
        paths,
        api: &api,
        fixture: &fixture,
        keep,
        work: None,
        token: None,
        application: None,
        agent_stopped: false,
    };
    let outcome = checks(&mut resources);
    drop(resources);
    outcome.map_err(|error| anyhow::Error::msg(scrub(&format!("{error:#}"))))?;
    println!("All {CHECKS} stack checks passed");
    Ok(())
}

/// Starts the agent VM when an interrupted run left it stopped.
fn sweep_agent(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let output = Command::new("limactl")
        .env("LIMA_HOME", &paths.lima_home)
        .args(["list", "--format", "{{.Status}}", AGENT])
        .output()
        .context("Failed to list the agent VM")?;
    ensure!(output.status.success(), "Failed to list the agent VM");
    if String::from_utf8_lossy(&output.stdout).trim() == "Stopped" {
        println!("Starting the agent VM an earlier run left stopped");
        start_agent(lima, paths)?;
    }
    Ok(())
}

/// Suspends what an interrupted run left running: the applications whose
/// name starts with [`PREFIX`] are deleted when never deployed, otherwise
/// their environments are suspended. They stay listed, like the ones a
/// finished run suspends.
fn sweep(api: &Api) -> Result<()> {
    for application in api.get::<Vec<Revision>>("/applications")? {
        let name = application.configuration["name"]
            .as_str()
            .unwrap_or_default();
        if !name.starts_with(PREFIX) {
            continue;
        }
        let states: Vec<EnvironmentState> = api.get(&format!(
            "/applications/{}/environments",
            application.application_id
        ))?;
        if states.iter().all(|state| state.suspended) && !states.is_empty() {
            continue;
        }
        match retire(api, application.application_id) {
            Ok(outcome) => println!("\"{name}\" left by an earlier run {outcome}"),
            Err(error) => eprintln!("\"{name}\" left by an earlier run stays: {error:#}"),
        }
    }
    Ok(())
}

fn checks(resources: &mut Resources<'_>) -> Result<()> {
    let (api, fixture, lima, paths) = (
        resources.api,
        resources.fixture,
        resources.lima,
        resources.paths,
    );
    let token: Token = api.post(
        "/repositories/tokens",
        json!({"repository":fixture.repository,"canPush":true}),
    )?;
    resources.token = Some(token.id);
    let work = env::temp_dir().join(format!("k1ss-lab-{}", fixture.repository));
    fs::create_dir(&work).with_context(|| format!("Failed to create {}", work.display()))?;
    resources.work = Some(work.clone());
    push(&work, &fixture.repository, &token.token, "first")?;

    let (api_proposal, web_proposal) =
        check(1, "Dockerfiles detected with their contexts", || {
            let proposals: Vec<Proposal> = api.get(&format!(
                "/repositories/{}/dockerfiles?branch=main",
                fixture.repository
            ))?;
            let find = |name: &str| {
                proposals
                    .iter()
                    .find(|proposal| proposal.name == name)
                    .cloned()
                    .with_context(|| format!("no {name} proposal in {proposals:?}"))
            };
            let (api_proposal, web_proposal) = (find("api")?, find("web")?);
            ensure!(
                proposals.len() == 2,
                "expected 2 proposals, got {proposals:?}"
            );
            let expected_api = Proposal {
                name: "api".to_owned(),
                context: "apps/api".to_owned(),
                dockerfile: "apps/api/Dockerfile".to_owned(),
                port: Some(API_PORT),
            };
            let expected_web = Proposal {
                name: "web".to_owned(),
                context: ".".to_owned(),
                dockerfile: "apps/web/Dockerfile".to_owned(),
                port: Some(WEB_PORT),
            };
            ensure!(
                api_proposal == expected_api,
                "api proposal {api_proposal:?}"
            );
            ensure!(
                web_proposal == expected_web,
                "web proposal {web_proposal:?}"
            );
            Ok((
                format!("api from apps/api on {API_PORT}, web from the root (.) on {WEB_PORT}"),
                (api_proposal, web_proposal),
            ))
        })?;

    let created: Revision = api.post(
        "/applications",
        fixture.configuration(&api_proposal, &web_proposal),
    )?;
    resources.application = Some(created.application_id);
    let app = format!("/applications/{}", created.application_id);
    let current: Revision = api.get(&app)?;
    let environment = &current.configuration["environments"][0];
    let namespace = environment["namespace"]
        .as_str()
        .context("The saved environment has no namespace")?
        .to_owned();
    let password_secret = current.configuration["components"]
        .as_array()
        .and_then(|components| {
            components
                .iter()
                .find(|component| component["id"] == json!(fixture.database))
        })
        .and_then(|component| component["postgres"]["passwordSecretId"].as_str())
        .and_then(|id| Uuid::parse_str(id).ok())
        .context("The saved database has no password secret")?;
    let context = Run {
        lima,
        paths,
        api,
        app: &app,
        fixture,
        namespace: &namespace,
        secret: format!("secret-{}", password_secret.simple()),
    };
    let started = Instant::now();

    let mut operations = BTreeSet::new();
    let (mut images, database_pod) = check(
        2,
        "built, deployed, database on the worker as uid 999",
        || {
            let api_build = context.wait_build(fixture.api, &BTreeSet::new())?;
            let web_build = context.wait_build(fixture.web, &BTreeSet::new())?;
            let images = (image(&api_build)?, image(&web_build)?);
            let operation = context.wait_deployment(&operations, &[&images.0, &images.1])?;
            operations.insert(operation);
            context.wait_pods(fixture.api, |pod| pod.image == images.0)?;
            context.wait_pods(fixture.web, |pod| pod.image == images.1)?;
            let database = context.wait_pods(fixture.database, |_| true)?;
            let pod = database.into_iter().next().context("no database pod")?;
            ensure!(
                pod.node == AGENT_NODE,
                "the database runs on {}, not on the worker {AGENT_NODE}",
                pod.node
            );
            // A release pins the official image by digest.
            ensure!(
                pod.image.starts_with("docker.io/library/postgres@sha256:"),
                "the database runs {}",
                pod.image
            );
            let version = context.exec(&pod.name, "postgres --version")?;
            ensure!(
                version.starts_with(&format!("postgres (PostgreSQL) {VERSION}.")),
                "the database image reports {version:?}"
            );
            ensure!(
                pod.run_as_user == Some(DATABASE_UID),
                "the database pod runs as {:?}",
                pod.run_as_user
            );
            let owner = context.exec(
                &pod.name,
                &format!("id -u; stat -c '%u %a' {DATA_PATH}/pgdata"),
            )?;
            ensure!(
                owner.split_whitespace().collect::<Vec<_>>()
                    == [
                        &*DATABASE_UID.to_string(),
                        &*DATABASE_UID.to_string(),
                        "700"
                    ],
                "the database process and its pgdata are {owner:?}, expected uid {DATABASE_UID} and mode 700"
            );
            Ok((
                format!(
                    "builds {} and {} in {} s, database {} ({version}) on {AGENT_NODE} as {DATABASE_UID}",
                    short(&api_build.id),
                    short(&web_build.id),
                    started.elapsed().as_secs(),
                    pod.name
                ),
                (images, pod),
            ))
        },
    )?;

    check(3, "connection variables without the password value", || {
        let password = context.password()?;
        let pods = context.wait_pods(fixture.api, |pod| pod.image == images.0)?;
        let host = fixture.service();
        let url = format!("postgresql://{USER}:$(PGPASSWORD)@{host}:5432/{DATABASE}");
        for pod in &pods {
            for (name, value) in [
                ("PGHOST", host.as_str()),
                ("PGPORT", "5432"),
                ("PGUSER", USER),
                ("PGDATABASE", DATABASE),
                ("DATABASE_URL", url.as_str()),
            ] {
                ensure!(
                    pod.value(name) == Some(value),
                    "{} has {name}={:?}, expected {value}",
                    pod.name,
                    pod.value(name)
                );
            }
            let reference = pod
                .variable("PGPASSWORD")
                .and_then(|variable| variable.secret.as_ref())
                .context("PGPASSWORD is not a secretKeyRef")?;
            ensure!(
                reference.name == context.secret && reference.key == "value",
                "PGPASSWORD refers to {}/{}, expected {}/value",
                reference.name,
                reference.key,
                context.secret
            );
            ensure!(
                pod.variable("PGPASSWORD")
                    .is_some_and(|variable| variable.value.is_none()),
                "PGPASSWORD has a plain value"
            );
        }
        // The value searched for is the one the container receives.
        let same = context.exec_input(
            &pods[0].name,
            r#"IFS= read -r expected; test "$PGPASSWORD" = "$expected" && echo same"#,
            &format!("{}\n", password.0),
        )?;
        ensure!(
            same == "same",
            "the container password differs from the Kubernetes Secret"
        );
        let needles = [password.0.as_str(), password.1.as_str()];
        // Control: the same search finds the value in its own Secret.
        let control = context.secret_document()?;
        ensure!(
            leaking(std::slice::from_ref(&control), &needles).len() == 1,
            "the search does not find the password in its own Secret {}",
            context.secret
        );
        let mut documents = context.cluster_documents()?;
        documents.extend(context.api_documents()?);
        let leaks = leaking(&documents, &needles);
        ensure!(
            leaks.is_empty(),
            "the password appears in {}",
            leaks.join(", ")
        );
        let scan = context.scan_database(password, &fixture.name)?;
        ensure!(scan.files > 0, "no controller database file to scan");
        ensure!(
            scan.controls > 0,
            "the scan finds the application name in none of the {} controller database file(s)",
            scan.files
        );
        ensure!(
            scan.found == 0,
            "{} of {} controller database file(s) hold the password",
            scan.found,
            scan.files
        );
        Ok((
            format!(
                "6 variables on {} pod(s), PGPASSWORD from {}; value found in its Secret (control), in 0 of {} documents; application name in {} and value in 0 of {} database file(s)",
                pods.len(),
                context.secret,
                documents.len(),
                scan.controls,
                scan.files
            ),
            (),
        ))
    })?;

    let guest = fixture.guest();
    check(4, "psql \"$DATABASE_URL\" writes a row", || {
        let api_pod = context.first_pod(fixture.api)?;
        context.exec(
            &api_pod,
            &format!(
                r#"psql -X -q -v ON_ERROR_STOP=1 "$DATABASE_URL" -c "CREATE TABLE IF NOT EXISTS stays (guest text NOT NULL); INSERT INTO stays (guest) VALUES ('{guest}')""#
            ),
        )?;
        let rows = context.rows(&guest)?;
        ensure!(rows == 1, "found {rows} row(s) after the insert");
        Ok((format!("table stays holds 1 row from {api_pod}"), ()))
    })?;

    check(
        5,
        "the network policy rejects web's connection to the database",
        || {
            let address = context.kube(
                r#"kube -n "$1" get service "$2" -o jsonpath='{.spec.clusterIP}'"#,
                &[&namespace, &fixture.service()],
            )?;
            ensure!(!address.is_empty(), "the database Service has no address");
            let probe = |pod: &str, host: &str, port: u16| -> Result<(i32, u64)> {
                let output = context.exec(
                pod,
                &format!(
                    "start=$(date +%s); busybox nc -z -w {CONNECT_TIMEOUT} {host} {port}; code=$?; echo \"$code $(( $(date +%s) - start ))\""
                ),
            )?;
                let mut parts = output.split_whitespace();
                let code = parts.next().and_then(|code| code.parse().ok());
                let elapsed = parts.next().and_then(|elapsed| elapsed.parse().ok());
                code.zip(elapsed)
                    .with_context(|| format!("unexpected nc output {output:?}"))
            };
            let api_pod = context.first_pod(fixture.api)?;
            let web = context.wait_pods(fixture.web, |_| true)?;
            let web_pod = web[0].name.clone();
            ensure!(
                web[0].node == AGENT_NODE,
                "web runs on {}, not on {AGENT_NODE} whose firewall is read",
                web[0].node
            );
            let database = context.first_pod(fixture.database)?;
            let rejected = || -> Result<u64> {
                Ok(context.rejected(&web_pod)? + context.rejected(&database)?)
            };
            let (api_code, _) = probe(&api_pod, &address, 5432)?;
            ensure!(
                api_code == 0,
                "api could not connect to {address}:5432 (nc exit {api_code})"
            );
            let (control, _) = probe(&web_pod, "127.0.0.1", WEB_PORT)?;
            ensure!(
                control == 0,
                "nc in web cannot connect to its own port {WEB_PORT} (exit {control})"
            );
            // K3s's policy controller ends the firewall chain of each pod
            // with a REJECT, so a blocked connection is refused at once
            // rather than timing out. The default isolation denies web's
            // egress and the database's ingress, so either chain may refuse
            // it: the packet counters of both rules, on the agent where both
            // pods run, prove the refusal is the policy's and not a missing
            // listener.
            let before = rejected()?;
            let (web_code, elapsed) = probe(&web_pod, &address, 5432)?;
            let after = rejected()?;
            ensure!(
                web_code != 0,
                "web connected to the database at {address}:5432"
            );
            ensure!(
                after > before,
                "web could not connect, but the reject rules of the web and database pods did not count it ({before} then {after} packets)"
            );
            Ok((
                format!(
                    "api connects to {address}:5432; web fails after {elapsed} s, rejected by the pod firewalls ({before} then {after} packets); web reaches its own port"
                ),
                (),
            ))
        },
    )?;

    check(
        6,
        "a new push rebuilds and redeploys, the row stays",
        || {
            let builds = context.build_ids()?;
            operations.extend(context.operation_ids()?);
            push(&work, &fixture.repository, &token.token, "second")?;
            let api_build = context.wait_build(fixture.api, &builds)?;
            let web_build = context.wait_build(fixture.web, &builds)?;
            let rebuilt = (image(&api_build)?, image(&web_build)?);
            ensure!(
                rebuilt.0 != images.0 && rebuilt.1 != images.1,
                "the new commit kept an image"
            );
            let operation = context.wait_deployment(&operations, &[&rebuilt.0, &rebuilt.1])?;
            operations.insert(operation);
            context.wait_pods(fixture.api, |pod| pod.image == rebuilt.0)?;
            context.wait_pods(fixture.web, |pod| pod.image == rebuilt.1)?;
            let rows = context.rows(&guest)?;
            ensure!(rows == 1, "found {rows} row(s) after the redeployment");
            images = rebuilt;
            Ok((
                format!(
                    "builds {} and {}, operation {operation}, 1 row",
                    short(&api_build.id),
                    short(&web_build.id)
                ),
                (),
            ))
        },
    )?;

    check(7, "a deleted database pod comes back with its data", || {
        context.kube(
            r#"kube -n "$1" delete pod "$2" --wait=false > /dev/null"#,
            &[&namespace, &database_pod.name],
        )?;
        let pods = context.wait_pods(fixture.database, |pod| pod.uid != database_pod.uid)?;
        let pod = &pods[0];
        ensure!(
            pod.node == database_pod.node,
            "the database moved from {} to {}",
            database_pod.node,
            pod.node
        );
        let rows = context.wait_rows(&guest)?;
        ensure!(rows == 1, "found {rows} row(s) after the pod deletion");
        Ok((format!("new pod {} on {}, 1 row", pod.uid, pod.node), ()))
    })?;

    check(
        8,
        "after an agent VM restart the database serves the row",
        || {
            let boot = context.boot_id()?;
            println!("Stopping the agent VM {AGENT} ...");
            resources.agent_stopped = true;
            lima.instance("stop", AGENT)?;
            start_agent(lima, paths)?;
            resources.agent_stopped = false;
            let restarted = Instant::now();
            wait_for(
                "the agent node to be ready after its restart",
                AGENT_LIMIT,
                || {
                    Ok(context
                        .node_ready_boot()
                        .ok()
                        .filter(|(ready, id)| *ready && *id != boot)
                        .map(|_| ()))
                },
            )?;
            context.wait_pods(fixture.database, |_| true)?;
            context.wait_pods(fixture.api, |pod| pod.image == images.0)?;
            let rows = context.wait_rows(&guest)?;
            ensure!(rows == 1, "found {rows} row(s) after the agent restart");
            Ok((
                format!(
                    "new boot of {AGENT_NODE}, database ready and 1 row {} s after the start",
                    restarted.elapsed().as_secs()
                ),
                (),
            ))
        },
    )?;

    check(
        9,
        "PGPASSWORD renamed DB_PASSWORD redeploys without a build",
        || {
            let builds = context.build_ids()?;
            operations.extend(context.operation_ids()?);
            let mut configuration = current.configuration.clone();
            let connection = configuration["network"]["connections"]
                .as_array_mut()
                .and_then(|connections| {
                    connections
                        .iter_mut()
                        .find(|item| item["id"] == json!(fixture.connection))
                })
                .context("The configuration lost the api connection")?;
            connection["variables"] =
                json!([{"key":"password","name":"DB_PASSWORD","enabled":true,"build":false}]);
            let _saved: Revision = api.patch(
                &app,
                json!({"generation":current.number,"configuration":configuration}),
            )?;
            let operation = context.wait_deployment(&operations, &[&images.0, &images.1])?;
            let url = format!(
                "postgresql://{USER}:$(DB_PASSWORD)@{}:5432/{DATABASE}",
                fixture.service()
            );
            let pods = context.wait_pods(fixture.api, |pod| {
                pod.image == images.0
                    && pod.variable("PGPASSWORD").is_none()
                    && pod.value("DATABASE_URL") == Some(url.as_str())
                    && pod
                        .variable("DB_PASSWORD")
                        .and_then(|variable| variable.secret.as_ref())
                        .is_some_and(|reference| reference.name == context.secret)
            })?;
            let unset = context.exec(
                &pods[0].name,
                r#"test -z "${PGPASSWORD+set}" && echo unset"#,
            )?;
            ensure!(unset == "unset", "PGPASSWORD is still set in the container");
            let rows = context.wait_rows(&guest)?;
            ensure!(
                rows == 1,
                "found {rows} row(s) through the renamed variable"
            );
            let after = context.build_ids()?;
            ensure!(
                after == builds,
                "the rename created build(s) {:?}",
                after.difference(&builds).collect::<Vec<_>>()
            );
            Ok((
                format!("operation {operation}, same digests, no new build, 1 row"),
                (),
            ))
        },
    )?;
    Ok(())
}

struct Run<'run> {
    lima: &'run Lima<'run>,
    paths: &'run Paths,
    api: &'run Api,
    app: &'run str,
    fixture: &'run Fixture,
    namespace: &'run str,
    /// The Kubernetes Secret holding the database password.
    secret: String,
}

impl Run<'_> {
    fn builds(&self) -> Result<Vec<Build>> {
        self.api.get(&format!("{}/builds", self.app))
    }

    fn build_ids(&self) -> Result<BTreeSet<String>> {
        Ok(self.builds()?.into_iter().map(|build| build.id).collect())
    }

    fn operations(&self) -> Result<Vec<Operation>> {
        self.api.get(&format!("{}/deployments", self.app))
    }

    fn operation_ids(&self) -> Result<Vec<Uuid>> {
        Ok(self.operations()?.into_iter().map(|op| op.id).collect())
    }

    /// Waits for a ready build of `component` outside `known`.
    fn wait_build(&self, component: Uuid, known: &BTreeSet<String>) -> Result<Build> {
        let build = wait_for("the build", BUILD_LIMIT, || {
            Ok(self.builds()?.into_iter().find(|build| {
                build.component == Some(component)
                    && !known.contains(&build.id)
                    && matches!(build.phase.as_str(), "ready" | "failed")
            }))
        })?;
        if build.phase != "ready" {
            bail!(
                "build {} failed: {}",
                short(&build.id),
                build.error.as_deref().unwrap_or("no error recorded")
            );
        }
        Ok(build)
    }

    /// Waits for a succeeded deployment outside `known` that deploys every
    /// image of `images`.
    fn wait_deployment(&self, known: &BTreeSet<Uuid>, images: &[&String]) -> Result<Uuid> {
        wait_for("the deployment", DEPLOY_LIMIT, || {
            let Some(operation) = self.operations()?.into_iter().find(|op| {
                op.environment_id == self.fixture.environment
                    && !known.contains(&op.id)
                    && images.iter().all(|image| op.images.contains(image))
            }) else {
                return Ok(None);
            };
            match operation.phase.as_str() {
                "succeeded" => Ok(Some(operation.id)),
                "failed" => bail!(
                    "deployment {} failed: {}",
                    operation.id,
                    operation.error.as_deref().unwrap_or("no error recorded")
                ),
                _ => Ok(None),
            }
        })
    }

    fn pods(&self, component: Uuid) -> Result<Vec<Pod>> {
        let output = self.kube(PODS, &[self.namespace, &component.to_string()])?;
        serde_json::from_str(&output).context("Invalid pod listing")
    }

    /// Waits until every live pod of `component` is ready and satisfies
    /// `expected`.
    fn wait_pods(&self, component: Uuid, expected: impl Fn(&Pod) -> bool) -> Result<Vec<Pod>> {
        let mut seen = String::from("no pod");
        let deadline = Instant::now() + POD_LIMIT;
        loop {
            match self.pods(component) {
                Ok(pods) => {
                    if let Some(pod) = pods.first() {
                        seen = format!(
                            "{} pod(s), first {} ready={} on {} runs {}",
                            pods.len(),
                            pod.name,
                            pod.ready,
                            pod.node,
                            pod.image
                        );
                    }
                    if !pods.is_empty() && pods.iter().all(|pod| pod.ready && expected(pod)) {
                        return Ok(pods);
                    }
                }
                Err(error) => seen = format!("{error:#}"),
            }
            if Instant::now() >= deadline {
                bail!("Timed out waiting for the pods of {component}, found {seen}");
            }
            thread::sleep(Duration::from_secs(3));
        }
    }

    fn first_pod(&self, component: Uuid) -> Result<String> {
        Ok(self.wait_pods(component, |_| true)?[0].name.clone())
    }

    fn kube(&self, script: &str, args: &[&str]) -> Result<String> {
        capture(self.lima, self.paths, &format!("{KUBE}{script}"), args)
    }

    /// Runs `script` with `sh` in the container of `pod`.
    fn exec(&self, pod: &str, script: &str) -> Result<String> {
        self.kube(
            r#"kube -n "$1" exec "$2" -c application -- sh -c "$3""#,
            &[self.namespace, pod, script],
        )
    }

    /// Like [`Run::exec`], with `input` on the standard input of the
    /// container, so that a value never appears on a command line.
    fn exec_input(&self, pod: &str, script: &str, input: &str) -> Result<String> {
        Lima::input(
            self.lima.shell(CONTROLLER, &self.paths.root).args([
                "sudo",
                "-n",
                "bash",
                "-ec",
                &format!(r#"{KUBE}kube -n "$1" exec -i "$2" -c application -- sh -c "$3""#),
                "k1ss-lab",
                self.namespace,
                pod,
                script,
            ]),
            input.as_bytes(),
            "run a command in a pod",
        )
    }

    /// The packets the reject rule of `pod`'s firewall chain counted on the
    /// agent VM: kube-router comments the rule `<namespace>/<pod> reject`.
    fn rejected(&self, pod: &str) -> Result<u64> {
        let output = run_as_root(
            self.lima,
            self.paths,
            AGENT,
            r#"iptables-save -c | grep -F -- "--comment \"$1/$2 reject\"" | sed -n 's/^\[\([0-9]*\):.*/\1/p'"#,
            &[self.namespace, pod],
        )?;
        let counts: Vec<u64> = output
            .lines()
            .map(|line| line.trim().parse::<u64>())
            .collect::<Result<_, _>>()
            .with_context(|| format!("unexpected iptables counters {output:?}"))?;
        ensure!(
            !counts.is_empty(),
            "the agent VM has no reject rule for pod {pod}"
        );
        Ok(counts.iter().sum())
    }

    /// The rows of `guest`, read by `api` through `DATABASE_URL`.
    fn rows(&self, guest: &str) -> Result<u32> {
        let api = self.first_pod(self.fixture.api)?;
        let count = self.exec(
            &api,
            &format!(
                r#"psql -X -A -t -v ON_ERROR_STOP=1 "$DATABASE_URL" -c "SELECT count(*) FROM stays WHERE guest = '{guest}'""#
            ),
        )?;
        count
            .trim()
            .parse()
            .with_context(|| format!("unexpected count {count:?}"))
    }

    /// Reads the rows until the database answers, for at most
    /// [`POD_LIMIT`]: a restarted server or tunnel takes a moment.
    fn wait_rows(&self, guest: &str) -> Result<u32> {
        let deadline = Instant::now() + POD_LIMIT;
        loop {
            match self.rows(guest) {
                Ok(rows) => return Ok(rows),
                Err(error) if Instant::now() >= deadline => return Err(error),
                Err(_) => thread::sleep(Duration::from_secs(3)),
            }
        }
    }

    /// The database password and its base64 form, read from the Kubernetes
    /// Secret the controller provisioned. Never printed: [`scrub`] hides it.
    fn password(&self) -> Result<&'static (String, String)> {
        if let Some(password) = PASSWORD.get() {
            return Ok(password);
        }
        let encoded = self.kube(
            r#"kube -n "$1" get secret "$2" -o jsonpath='{.data.value}'"#,
            &[self.namespace, &self.secret],
        )?;
        let plain = self.kube(
            r#"kube -n "$1" get secret "$2" -o jsonpath='{.data.value}' | base64 -d"#,
            &[self.namespace, &self.secret],
        )?;
        // 32 letters and digits: `PASSWORD_LENGTH` and `generate` in
        // apps/k1ss/src/applications/postgres.rs.
        ensure!(
            plain.len() == 32 && plain.chars().all(|c| c.is_ascii_alphanumeric()),
            "the Secret {} does not hold a generated password",
            self.secret
        );
        Ok(PASSWORD.get_or_init(|| (plain, encoded)))
    }

    /// The password Secret as a JSON document, the control of the search.
    fn secret_document(&self) -> Result<(String, String)> {
        let text = self.kube(
            r#"kube -n "$1" get secret "$2" -o json | jq -c ."#,
            &[self.namespace, &self.secret],
        )?;
        Ok((format!("Secret/{}", self.secret), text))
    }

    /// Every object of the namespace but Secrets, as JSON documents: pod
    /// specs with their annotations, workloads, Services, policies.
    fn cluster_documents(&self) -> Result<Vec<(String, String)>> {
        let kinds = "pods,deployments,statefulsets,replicasets,services,networkpolicies,configmaps,persistentvolumeclaims,events";
        let listing = self.kube(
            r#"kube -n "$1" get "$2" -o json | jq -c '.items[]'"#,
            &[self.namespace, kinds],
        )?;
        let documents: Vec<(String, String)> = listing
            .lines()
            .map(|line| {
                let value: Value = serde_json::from_str(line).unwrap_or_default();
                let name = format!(
                    "{}/{}",
                    value["kind"].as_str().unwrap_or("Object"),
                    value["metadata"]["name"].as_str().unwrap_or("?")
                );
                (name, line.to_owned())
            })
            .collect();
        ensure!(
            documents.iter().any(|(name, _)| name.starts_with("Pod/"))
                && documents
                    .iter()
                    .any(|(name, _)| name.starts_with("StatefulSet/")),
            "the namespace listing has no pod or StatefulSet"
        );
        Ok(documents)
    }

    /// The API responses about the application, its environment, its
    /// releases (the plans the controller stored) and its deployments.
    fn api_documents(&self) -> Result<Vec<(String, String)>> {
        let environment = self.fixture.environment;
        let mut documents = Vec::new();
        for suffix in [
            String::new(),
            "/revisions".to_owned(),
            "/secrets".to_owned(),
            "/builds".to_owned(),
            "/releases".to_owned(),
            "/deployments".to_owned(),
            "/environments".to_owned(),
            "/routes".to_owned(),
            format!("/environments/{environment}/pods"),
        ] {
            let path = format!("{}{suffix}", self.app);
            let value: Value = self.api.get(&path)?;
            documents.push((format!("GET {path}"), value.to_string()));
        }
        let list: Value = self.api.get("/applications")?;
        documents.push(("GET /applications".to_owned(), list.to_string()));
        Ok(documents)
    }

    /// Searches the controller database files for the password, and for
    /// `control`, a text they must hold.
    fn scan_database(&self, password: &(String, String), control: &str) -> Result<Scan> {
        let output = Lima::input(
            self.lima
                .shell(CONTROLLER, &self.paths.root)
                .args(["sudo", "-n", "bash", "-ec", DATABASE_SCAN, "k1ss-lab"])
                .args(DATABASE_FILES),
            format!("{}\n{}\n{control}\n", password.0, password.1).as_bytes(),
            "scan the controller database",
        )?;
        let counts: Vec<u32> = output
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .with_context(|| format!("unexpected scan output {output:?}"))?;
        match counts[..] {
            [files, found, controls] => Ok(Scan {
                files,
                found,
                controls,
            }),
            _ => bail!("unexpected scan output {output:?}"),
        }
    }

    /// The boot ID the kubelet of the agent reports.
    fn boot_id(&self) -> Result<String> {
        Ok(self.node_ready_boot()?.1)
    }

    fn node_ready_boot(&self) -> Result<(bool, String)> {
        let output = self.kube(
            r#"kube get node "$1" -o json | jq -r '[
    ([.status.conditions[]? | select(.type == "Ready" and .status == "True")] | length > 0),
    .status.nodeInfo.bootID] | @tsv'"#,
            &[AGENT_NODE],
        )?;
        let (ready, boot) = output
            .split_once('\t')
            .with_context(|| format!("unexpected node output {output:?}"))?;
        ensure!(!boot.is_empty(), "the agent node reports no boot ID");
        Ok((ready == "true", boot.to_owned()))
    }
}

/// Starts the stopped agent VM, which restarts K3s and the k1ss agent with
/// their enabled units.
fn start_agent(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    lima.start(AGENT, &paths.root, &paths.agent_template)
}

/// Runs `script` as root in the controller VM and returns its standard
/// output; on failure, the last line of its error output.
fn capture(lima: &Lima<'_>, paths: &Paths, script: &str, args: &[&str]) -> Result<String> {
    run_as_root(lima, paths, CONTROLLER, script, args)
}

/// Runs `script` as root in `machine`, like [`capture`].
fn run_as_root(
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

/// Runs check `number`, prints its result and names it in the error.
fn check<T>(number: usize, title: &str, run: impl FnOnce() -> Result<(String, T)>) -> Result<T> {
    match run() {
        Ok((detail, value)) => {
            println!("PASS {number}/{CHECKS} {title}: {}", scrub(&detail));
            Ok(value)
        }
        Err(error) => {
            let message = scrub(&format!("{error:#}"));
            println!("FAIL {number}/{CHECKS} {title}: {message}");
            bail!("Stack check {number} failed: {message}")
        }
    }
}

fn image(build: &Build) -> Result<String> {
    build
        .image
        .clone()
        .filter(|image| image.starts_with(REGISTRY) && image.contains("@sha256:"))
        .with_context(|| format!("build {} has no registry image by digest", short(&build.id)))
}

/// Hides the database password, plain or base64, in any printed text.
fn scrub(text: &str) -> String {
    match PASSWORD.get() {
        Some((plain, encoded)) => hide(text, plain, encoded),
        None => text.to_owned(),
    }
}

fn hide(text: &str, plain: &str, encoded: &str) -> String {
    text.replace(plain, "****").replace(encoded, "****")
}

fn status(error: &anyhow::Error) -> Option<u16> {
    error
        .downcast_ref::<Rejected>()
        .map(|rejected| rejected.status)
}

/// Writes the monorepo in `work` and pushes it as a new commit over the
/// controller's Git endpoint. `release` changes a file of each app, so the
/// second push changes both images. The token reaches Git through a
/// credential helper that reads it from the environment.
fn push(work: &Path, repository: &str, token: &str, release: &str) -> Result<()> {
    let first = !work.join(".git").exists();
    for folder in ["apps/api", "apps/web"] {
        fs::create_dir_all(work.join(folder))?;
    }
    fs::write(work.join("package.json"), PACKAGE_JSON)?;
    fs::write(work.join("apps/api/Dockerfile"), API_DOCKERFILE)?;
    fs::write(work.join("apps/api/release.txt"), format!("{release}\n"))?;
    fs::write(work.join("apps/web/Dockerfile"), WEB_DOCKERFILE)?;
    fs::write(
        work.join("apps/web/index.html"),
        format!("<p>Auberge de Marnegrise, {release} release</p>\n"),
    )?;
    if first {
        git(work, None, &["init", "-q", "-b", "main"])?;
    }
    git(work, None, &["add", "."])?;
    git(
        work,
        None,
        &[
            "commit",
            "-q",
            "-m",
            &format!("Publish the {release} release"),
        ],
    )?;
    git(
        work,
        Some(token),
        &[
            "push",
            "-q",
            &format!("http://127.0.0.1:5477/git/{repository}.git"),
            "main",
        ],
    )?;
    println!("Pushed the {release} release of the monorepo to {repository}");
    Ok(())
}

fn git(work: &Path, token: Option<&str>, arguments: &[&str]) -> Result<()> {
    let mut command = Command::new("git");
    command
        .current_dir(work)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .args([
            "-c",
            "user.name=Auberge de Marnegrise",
            "-c",
            "user.email=stack-test@marnegrise.test",
            "-c",
            "commit.gpgsign=false",
        ]);
    if let Some(token) = token {
        command
            .env("K1SS_LAB_GIT_TOKEN", token)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "credential.helper")
            .env(
                "GIT_CONFIG_VALUE_0",
                r#"!f() { test "$1" = get && printf 'username=k1ss\npassword=%s\n' "$K1SS_LAB_GIT_TOKEN"; }; f"#,
            );
    }
    let output = command
        .args(arguments)
        .output()
        .context("Failed to launch git")?;
    let mut error = scrub(String::from_utf8_lossy(&output.stderr).trim());
    if let Some(token) = token {
        error = error.replace(token, "****");
    }
    ensure!(
        output.status.success(),
        "git {} failed: {error}",
        arguments[0]
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_names_its_folder_and_copies_nothing_from_the_root_by_name() {
        let copies: Vec<&str> = WEB_DOCKERFILE
            .lines()
            .filter(|line| line.starts_with("COPY "))
            .collect();
        assert_eq!(copies, ["COPY . ."]);
        assert!(
            WEB_DOCKERFILE
                .lines()
                .any(|line| line == "WORKDIR /srv/apps/web")
        );
        assert!(WEB_DOCKERFILE.contains("EXPOSE 3000"));
    }

    #[test]
    fn api_uses_postgres_17_as_a_numeric_non_root_user() {
        assert!(
            API_DOCKERFILE
                .lines()
                .any(|line| line == format!("FROM postgres:{VERSION}"))
        );
        assert!(API_DOCKERFILE.lines().any(|line| line == "USER 999:999"));
        assert!(API_DOCKERFILE.contains("EXPOSE 8080"));
        assert!(!API_DOCKERFILE.contains("apps/api"));
        // Its only local source sits next to it, so its context stays.
        assert!(
            API_DOCKERFILE
                .lines()
                .any(|line| line == "COPY release.txt /srv/release.txt")
        );
    }

    #[test]
    fn printed_text_never_shows_the_password() {
        let printed = hide("url p4ss and cDRzcw== end", "p4ss", "cDRzcw==");
        assert_eq!(printed, "url **** and **** end");
    }

    #[test]
    fn the_leak_search_finds_the_value_and_its_base64_form_only() {
        let password = "Vaulnaire2026abcdefghijklmnopqrs";
        let encoded = "VmF1bG5haXJlMjAyNmFiY2RlZmdoaWprbG1ub3BxcnM=";
        let documents = [
            ("Pod/raw".to_owned(), format!(r#"{{"value":"{password}"}}"#)),
            (
                "Secret/encoded".to_owned(),
                format!(r#"{{"data":{{"value":"{encoded}"}}}}"#),
            ),
            // A near miss: one character short, and another password.
            ("Pod/prefix".to_owned(), password[..31].to_owned()),
            (
                "Pod/other".to_owned(),
                "Vaulnaire2026abcdefghijklmnopqrS".to_owned(),
            ),
            ("Pod/clean".to_owned(), "$(PGPASSWORD)".to_owned()),
        ];
        assert_eq!(
            leaking(&documents, &[password, encoded]),
            ["Pod/raw", "Secret/encoded"]
        );
        assert!(leaking(&documents, &["", ""]).is_empty());
    }

    #[test]
    fn build_ids_are_shortened_safely() {
        assert_eq!(short("0123456789abcdef0123"), "0123456789abcdef");
        assert_eq!(short("abc"), "abc");
        assert_eq!(short("é"), "é");
    }

    #[test]
    fn the_guest_row_is_safe_inside_sql_quotes() {
        let fixture = Fixture::new(Uuid::new_v4());
        assert!(fixture.name.starts_with(PREFIX));
        assert!(
            fixture
                .guest()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == ' ')
        );
        assert_eq!(fixture.service().len(), "endpoint-".len() + 32);
    }

    /// Runs [`DATABASE_SCAN`] on `files` with its three input lines.
    fn scan(files: &[&Path]) -> Result<(bool, String)> {
        use std::{io::Write, process::Stdio};

        let mut child = Command::new("bash")
            .args(["-ec", DATABASE_SCAN, "k1ss-lab"])
            .args(files)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        child
            .stdin
            .take()
            .context("scan input")?
            .write_all(b"Vaulnaire-secret\nVmF1bG5haXJl\nMarnegrise-control\n")?;
        let output = child.wait_with_output()?;
        Ok((
            output.status.success(),
            String::from_utf8(output.stdout)?.trim().to_owned(),
        ))
    }

    #[test]
    fn the_database_scan_fails_when_a_file_cannot_be_read() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let directory = env::temp_dir().join(format!("k1ss-lab-scan-{}", Uuid::new_v4()));
        fs::create_dir(&directory)?;
        let database = directory.join("k1ss.db");
        let log = directory.join("k1ss.db-wal");
        fs::write(&database, "row Vaulnaire-secret row Marnegrise-control")?;
        fs::write(&log, "nothing to see")?;
        let missing = directory.join("k1ss.db-shm");
        let readable = scan(&[&database, &log, &missing]);
        let clean = scan(&[&log]);
        fs::set_permissions(&log, fs::Permissions::from_mode(0o000))?;
        // As root every file stays readable: the second case means nothing.
        let unreadable = fs::read(&log).is_err().then(|| scan(&[&database, &log]));
        fs::remove_dir_all(&directory)?;
        assert_eq!(readable?, (true, "2 1 1".to_owned()));
        assert_eq!(clean?, (true, "1 0 0".to_owned()));
        if let Some(unreadable) = unreadable {
            assert!(!unreadable?.0, "a read error must not count as zero");
        }
        Ok(())
    }
}
