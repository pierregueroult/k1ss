//! `build-test`: pushes a Dockerfile to a controller repository, lets the
//! controller build it with the cluster's BuildKit and deploy it from the
//! private registry, and checks each step. The controller is reached only
//! through its HTTP API and Git endpoint; the registry and the pods are
//! inspected from the controller VM with the credentials the nodes use.

use std::{
    collections::BTreeSet,
    env, fs,
    path::Path,
    process::Command,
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
    lima::{CONTROLLER, Lima},
    paths::Paths,
};

/// The build secret. It must never be printed: messages name it, not its value.
const SECRET: &str = "lab-build-secret-7f3a";
#[cfg(test)]
/// SHA-256 of [`SECRET`]: the Dockerfile compares against it so that the value
/// never enters the image history, which records each `RUN` command.
const SECRET_SHA256: &str = "0fe0d53c3f737da52c67d8a61667383c63c81580aa05f634ee32fb9bceaea226";
const DOCKERFILE: &str = r#"FROM busybox:1.37
ARG GREETING
RUN --mount=type=secret,id=BUILD_TOKEN test "$(sha256sum < /run/secrets/BUILD_TOKEN | cut -d ' ' -f 1)" = "0fe0d53c3f737da52c67d8a61667383c63c81580aa05f634ee32fb9bceaea226" && echo "greeting=$GREETING"
RUN mkdir /www && echo "$GREETING" > /www/index.html
USER 65534
CMD ["httpd", "-f", "-p", "8080", "-h", "/www"]
"#;
const FAILING_DOCKERFILE: &str = "FROM busybox:1.37\nRUN exit 3\n";

const GREETING: &str = "hello-lab";
const NEW_GREETING: &str = "hello-lab-again";
const MODE: &str = "lab";
const NEW_MODE: &str = "lab-runtime-change";
const REGISTRY: &str = "10.77.0.1:5000/k1ss/";
const BINARY: &str = "/usr/local/libexec/k1ss/k1ss";
const BUILD_LIMIT: Duration = Duration::from_secs(600);
const DEPLOY_LIMIT: Duration = Duration::from_secs(300);
const POD_LIMIT: Duration = Duration::from_secs(180);
const CHECKS: usize = 6;

/// Reads every manifest, config and layer of an image from the registry with
/// the pull credentials and CA of the K3s nodes. Fails when one contains the
/// secret read on the first input line, or when none contains the build
/// argument value of the second line, which would mean the scan read nothing.
const REGISTRY_SCAN: &str = r#"set -euo pipefail
IFS= read -r secret
IFS= read -r canary
reference=$1
registry=10.77.0.1:5000
case "$reference" in
"$registry/k1ss/"*@sha256:*) ;;
*) echo "Unexpected image reference $reference" >&2; exit 1 ;;
esac
name=${reference#"$registry/"}
name=${name%@*}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
jq -r --arg registry "$registry" \
    '.configs[$registry].auth | "user = \"\(.username):\(.password)\""' \
    /etc/k1ss/k3s/registries.yaml > "$work/curl.conf"
fetch() { curl -fsS --cacert /etc/k1ss/k3s/registry-ca.pem -K "$work/curl.conf" "$@"; }
accept='application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json'
pending=("${reference##*@}")
manifests=0 configs=0 layers=0 seen=false
scan() {
    if grep -qaF -- "$secret" "$1"; then
        printf '%s contains the build secret\n' "$2" >&2
        exit 1
    fi
    if grep -qaF -- "$canary" "$1"; then seen=true; fi
}
while [ "${#pending[@]}" -gt 0 ]; do
    digest=${pending[0]}
    pending=("${pending[@]:1}")
    fetch -H "Accept: $accept" -o "$work/manifest" "https://$registry/v2/$name/manifests/$digest"
    manifests=$((manifests + 1))
    scan "$work/manifest" "Manifest $digest"
    if jq -e 'has("manifests")' "$work/manifest" > /dev/null; then
        while IFS= read -r child; do pending+=("$child"); done < <(jq -r '.manifests[].digest' "$work/manifest")
        continue
    fi
    while IFS=' ' read -r kind blob media; do
        fetch -L -o "$work/blob" "https://$registry/v2/$name/blobs/$blob"
        case "$media" in
        *gzip) gzip -dc "$work/blob" > "$work/content" ;;
        *zstd) zstd -qdc "$work/blob" > "$work/content" ;;
        *) cp "$work/blob" "$work/content" ;;
        esac
        scan "$work/content" "The $kind $blob"
        if [ "$kind" = config ]; then configs=$((configs + 1)); else layers=$((layers + 1)); fi
    done < <(jq -r '"config \(.config.digest) \(.config.mediaType)", (.layers[] | "layer \(.digest) \(.mediaType)")' "$work/manifest")
done
if [ "$configs" -eq 0 ] || [ "$layers" -eq 0 ]; then
    echo "The image has no config or no layer to scan" >&2
    exit 1
fi
if ! "$seen"; then
    echo "No blob contains the build argument value: the scan did not read the image content" >&2
    exit 1
fi
printf 'scanned %s manifest(s), %s config(s) and %s layer(s)\n' "$manifests" "$configs" "$layers"
"#;

/// Lists the live pods of a component with their readiness, image and
/// environment variable names and plain values.
const POD_LIST: &str = r#"set -euo pipefail
binary=$("$1" stage-k3s)
"$binary" kubectl --kubeconfig /etc/k1ss/k3s/admin.yaml --server https://10.77.0.1:6443 \
    --request-timeout=10s -n "$2" get pods -l "k1ss.dev/component=$3" -o json |
    jq -c '[.items[] | select(.metadata.deletionTimestamp == null) | {
        ready: ([.status.conditions[]? | select(.type == "Ready" and .status == "True")] | length > 0),
        image: .spec.containers[0].image,
        imageId: (.status.containerStatuses[0].imageID // ""),
        env: [.spec.containers[0].env[]? | {name, value}]
    }]'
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
struct Token {
    id: Uuid,
    token: String,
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
struct LogPage {
    text: String,
    next_offset: u64,
    complete: bool,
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
struct Pod {
    ready: bool,
    image: String,
    image_id: String,
    env: Vec<Variable>,
}

#[derive(Deserialize)]
struct Variable {
    name: String,
    value: Option<String>,
}

impl Pod {
    fn variable(&self, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|variable| variable.name == name)
            .map(|variable| variable.value.as_deref().unwrap_or_default())
    }
}

/// The invented identities of one run.
struct Fixture {
    name: String,
    repository: String,
    cluster: Uuid,
    environment: Uuid,
    web: Uuid,
    failing: Uuid,
}

impl Fixture {
    fn new(cluster: Uuid) -> Self {
        let run = Uuid::new_v4().simple().to_string()[..8].to_owned();
        Self {
            name: format!("Hotel Vaulnaire build test {run}"),
            repository: format!("hotel-vaulnaire-build-test-{run}"),
            cluster,
            environment: Uuid::new_v4(),
            web: Uuid::new_v4(),
            failing: Uuid::new_v4(),
        }
    }

    fn component(&self, id: Uuid, name: &str, dockerfile: &str) -> Value {
        json!({
            "id":id,"name":name,"kind":"service","image":null,"replicas":1,
            "cpuMillis":100,"memoryMib":64,"readiness":{"port":8080,"path":"/"},
            "git":{
                "repository":self.repository,"branch":"main","context":".","dockerfile":dockerfile
            }
        })
    }

    /// The application with the Web component and, once `secret` exists, the
    /// environment with its build and runtime inputs.
    fn configuration(&self, secret: Option<Uuid>) -> Value {
        let environments = secret.map_or_else(Vec::new, |secret| {
            vec![json!({
                "id":self.environment,"name":"Build test","clusterId":self.cluster,
                "namespace":"","overrides":{},
                "variables":[
                    {"componentId":self.web,"name":"GREETING","value":GREETING,"build":true,"runtime":false},
                    {"componentId":self.web,"name":"MODE","value":MODE,"build":false,"runtime":true}
                ],
                "secretBindings":[{
                    "componentId":self.web,"variable":"BUILD_TOKEN","secretId":secret,
                    "build":true,"runtime":false,"buildMode":"secret"
                }]
            })]
        });
        json!({
            "name":self.name,
            "description":"Invented application of the lab build test.",
            "components":[self.component(self.web, "Web", "Dockerfile")],
            "environments":environments
        })
    }
}

/// What the run created, removed on every exit path unless `keep` is set.
struct Resources<'run> {
    api: &'run Api,
    fixture: &'run Fixture,
    keep: bool,
    token: Option<Uuid>,
    application: Option<Uuid>,
}

impl Drop for Resources<'_> {
    fn drop(&mut self) {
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
            match self.remove_application(application) {
                Ok(outcome) => println!("Cleanup: {outcome}"),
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

impl Resources<'_> {
    /// Deletes an application that was never deployed. A deployed one needs a
    /// controlled cleanup the API does not offer yet, so its environment is
    /// suspended instead, which scales its workloads to zero and stops builds.
    fn remove_application(&self, application: Uuid) -> Result<String> {
        let path = format!("/applications/{application}");
        let current: Revision = self.api.get(&path)?;
        match self
            .api
            .delete::<Value>(&path, Some(json!({"generation":current.number})))
        {
            Ok(_) => return Ok(format!("deleted \"{}\"", self.fixture.name)),
            Err(error) if status(&error) != Some(409) => return Err(error),
            Err(_) => {}
        }
        let state = format!("{path}/environments/{}/state", self.fixture.environment);
        wait_for("the environment suspension", DEPLOY_LIMIT, || {
            match self.api.post::<Created>(&state, json!({"suspended":true})) {
                Ok(_) => Ok(Some(())),
                Err(error) if status(&error) == Some(409) => Ok(None),
                Err(error) => Err(error),
            }
        })?;
        Ok(format!(
            "suspended \"{}\" ({application}): the API cannot delete a deployed application yet",
            self.fixture.name
        ))
    }
}

pub(super) fn run(lima: &Lima<'_>, paths: &Paths, keep: bool) -> Result<()> {
    port::check()?;
    let api = Api::login()?;
    let cluster = lab_cluster(&api)?.context(
        "The controller manages no lab K3s cluster. Run `cargo run -p k1ss-lab -- up --demo` \
         first: k3s-up provisions K3s outside the controller",
    )?;
    let fixture = Fixture::new(cluster);
    println!(
        "Build test \"{}\" with repository {}",
        fixture.name, fixture.repository
    );
    let mut resources = Resources {
        api: &api,
        fixture: &fixture,
        keep,
        token: None,
        application: None,
    };
    let outcome = checks(lima, paths, &mut resources);
    drop(resources);
    outcome.map_err(|error| anyhow::Error::msg(scrub(&format!("{error:#}"))))?;
    println!("All {CHECKS} build checks passed");
    Ok(())
}

fn checks(lima: &Lima<'_>, paths: &Paths, resources: &mut Resources<'_>) -> Result<()> {
    let (api, fixture) = (resources.api, resources.fixture);
    let token: Token = api.post(
        "/repositories/tokens",
        json!({"repository":fixture.repository,"canPush":true}),
    )?;
    resources.token = Some(token.id);
    push(&fixture.repository, &token.token)?;
    let created: Revision = api.post("/applications", fixture.configuration(None))?;
    resources.application = Some(created.application_id);
    let app = format!("/applications/{}", created.application_id);
    let secret: Created = api.post(
        &format!("{app}/secrets"),
        json!({"name":"Build token","environmentId":null,"value":SECRET}),
    )?;
    let mut current: Revision = api.patch(
        &app,
        json!({"generation":created.number,"configuration":fixture.configuration(Some(secret.id))}),
    )?;
    let namespace = current.configuration["environments"][0]["namespace"]
        .as_str()
        .context("The saved environment has no namespace")?
        .to_owned();
    let started = Instant::now();
    let context = Run {
        lima,
        paths,
        api,
        app: &app,
        fixture,
        namespace: &namespace,
    };

    let first = check(1, "build ready in 10 minutes, log masked", || {
        let build = context.wait_build(fixture.web, &BTreeSet::new(), BUILD_LIMIT)?;
        let log = context.read_log(&build.id)?;
        ensure!(
            log.contains(&format!("greeting={GREETING}")),
            "the build log does not contain greeting={GREETING}"
        );
        ensure!(!log.contains(SECRET), "the build log contains the secret");
        let image = image(&build)?;
        Ok((
            format!(
                "{} in {} s, {image}",
                &build.id[..16],
                started.elapsed().as_secs()
            ),
            build,
        ))
    })?;
    let first_image = image(&first)?;

    check(2, "no secret in the registry image", || {
        let summary = context.scan(&first_image)?;
        Ok((summary, ()))
    })?;

    let mut operations = BTreeSet::new();
    check(3, "pod runs the image pulled by digest", || {
        let operation = context.wait_deployment(&operations, &first_image)?;
        operations.insert(operation);
        let pods = context.wait_pods(&first_image, |pod| pod.variable("MODE") == Some(MODE))?;
        for pod in &pods {
            ensure!(
                pod.image.starts_with(REGISTRY) && pod.image.contains("@sha256:"),
                "the pod image {} is not a digest of {REGISTRY}",
                pod.image
            );
            ensure!(
                !pod.image_id.is_empty(),
                "the kubelet reports no pulled image"
            );
            ensure!(
                pod.variable("GREETING").is_none() && pod.variable("BUILD_TOKEN").is_none(),
                "a build-only input reached the pod environment"
            );
        }
        Ok((
            format!("{} ready pod(s), {}", pods.len(), pods[0].image),
            (),
        ))
    })?;

    check(4, "runtime change redeploys without a build", || {
        let builds = context.build_ids()?;
        operations.extend(context.operation_ids()?);
        current = context.update(&current, |environment| {
            set_variable(environment, "MODE", NEW_MODE)
        })?;
        let operation = context.wait_deployment(&operations, &first_image)?;
        operations.insert(operation);
        context.wait_pods(&first_image, |pod| pod.variable("MODE") == Some(NEW_MODE))?;
        let after = context.build_ids()?;
        ensure!(
            after == builds,
            "the runtime change created build(s) {:?}",
            after.difference(&builds).collect::<Vec<_>>()
        );
        Ok((
            format!("operation {operation}, same digest, no new build"),
            (),
        ))
    })?;

    check(5, "build change rebuilds and deploys a new digest", || {
        let builds = context.build_ids()?;
        operations.extend(context.operation_ids()?);
        current = context.update(&current, |environment| {
            set_variable(environment, "GREETING", NEW_GREETING)
        })?;
        let build = context.wait_build(fixture.web, &builds, BUILD_LIMIT)?;
        let image = image(&build)?;
        ensure!(
            digest(&image) != digest(&first_image),
            "the rebuilt image kept digest {}",
            digest(&image)
        );
        ensure!(
            context
                .read_log(&build.id)?
                .contains(&format!("greeting={NEW_GREETING}")),
            "the new build log does not contain greeting={NEW_GREETING}"
        );
        context.wait_deployment(&operations, &image)?;
        context.wait_pods(&image, |pod| pod.variable("MODE") == Some(NEW_MODE))?;
        Ok((format!("build {}, {image}", &build.id[..16]), ()))
    })?;

    check(6, "failing step reports a failed build", || {
        let builds = context.build_ids()?;
        let failing = fixture.component(fixture.failing, "Failing step", "failing/Dockerfile");
        let mut configuration = current.configuration.clone();
        configuration["components"]
            .as_array_mut()
            .context("The configuration has no components")?
            .push(failing);
        current = api.patch(
            &app,
            json!({"generation":current.number,"configuration":configuration}),
        )?;
        let build = context.wait_any_build(fixture.failing, &builds, BUILD_LIMIT)?;
        ensure!(
            build.phase == "failed",
            "the build of RUN exit 3 ended {}",
            build.phase
        );
        let error = build.error.clone().unwrap_or_default();
        ensure!(!error.trim().is_empty(), "the failed build has no error");
        let log = context.read_log(&build.id)?;
        ensure!(
            log.contains("exit code: 3"),
            "the failed build log does not report exit code 3"
        );
        Ok((last_line(&error).to_owned(), ()))
    })?;
    Ok(())
}

struct Run<'run> {
    lima: &'run Lima<'run>,
    paths: &'run Paths,
    api: &'run Api,
    app: &'run str,
    fixture: &'run Fixture,
    namespace: &'run str,
}

impl Run<'_> {
    fn update(
        &self,
        current: &Revision,
        change: impl FnOnce(&mut Value) -> Result<()>,
    ) -> Result<Revision> {
        let mut configuration = current.configuration.clone();
        change(&mut configuration["environments"][0])?;
        self.api.patch(
            self.app,
            json!({"generation":current.number,"configuration":configuration}),
        )
    }

    fn builds(&self) -> Result<Vec<Build>> {
        self.api.get(&format!("{}/builds", self.app))
    }

    fn build_ids(&self) -> Result<BTreeSet<String>> {
        Ok(self.builds()?.into_iter().map(|build| build.id).collect())
    }

    fn operation_ids(&self) -> Result<Vec<Uuid>> {
        Ok(self.operations()?.into_iter().map(|op| op.id).collect())
    }

    fn operations(&self) -> Result<Vec<Operation>> {
        self.api.get(&format!("{}/deployments", self.app))
    }

    /// Waits for a finished build of `component` outside `known`.
    fn wait_any_build(
        &self,
        component: Uuid,
        known: &BTreeSet<String>,
        limit: Duration,
    ) -> Result<Build> {
        wait_for("the build", limit, || {
            Ok(self.builds()?.into_iter().find(|build| {
                build.component == Some(component)
                    && !known.contains(&build.id)
                    && matches!(build.phase.as_str(), "ready" | "failed")
            }))
        })
    }

    /// Waits for a ready build of `component` outside `known`.
    fn wait_build(
        &self,
        component: Uuid,
        known: &BTreeSet<String>,
        limit: Duration,
    ) -> Result<Build> {
        let build = self.wait_any_build(component, known, limit)?;
        if build.phase != "ready" {
            bail!(
                "build {} failed: {}",
                &build.id[..16],
                last_line(build.error.as_deref().unwrap_or("no error recorded"))
            );
        }
        Ok(build)
    }

    fn read_log(&self, build: &str) -> Result<String> {
        let mut log = String::new();
        let mut offset = 0;
        for _ in 0..64 {
            let page: LogPage = self
                .api
                .get(&format!("{}/builds/{build}/log?offset={offset}", self.app))?;
            log.push_str(&page.text);
            if page.complete {
                ensure!(!log.is_empty(), "the build log is empty");
                return Ok(log);
            }
            ensure!(
                page.next_offset > offset,
                "the build log did not advance at byte {offset}"
            );
            offset = page.next_offset;
        }
        bail!("the build log has more pages than its cap allows")
    }

    /// Waits for a succeeded deployment outside `known` that deploys `image`.
    fn wait_deployment(&self, known: &BTreeSet<Uuid>, image: &str) -> Result<Uuid> {
        wait_for("the deployment", DEPLOY_LIMIT, || {
            let Some(operation) = self.operations()?.into_iter().find(|op| {
                op.environment_id == self.fixture.environment
                    && !known.contains(&op.id)
                    && op.images.iter().any(|item| item == image)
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

    /// Waits until every live pod of the Web component is ready, runs `image`
    /// and satisfies `expected`.
    fn wait_pods(&self, image: &str, expected: impl Fn(&Pod) -> bool) -> Result<Vec<Pod>> {
        let mut seen = String::from("no pod");
        wait_for("the Web pods", POD_LIMIT, || {
            let pods = self.pods()?;
            if let Some(pod) = pods.first() {
                seen = format!("{} pod(s), first runs {}", pods.len(), pod.image);
            }
            Ok((!pods.is_empty()
                && pods
                    .iter()
                    .all(|pod| pod.ready && pod.image == image && expected(pod)))
            .then_some(pods))
        })
        .with_context(|| format!("expected ready pods running {image}, found {seen}"))
    }

    fn pods(&self) -> Result<Vec<Pod>> {
        let output = self
            .lima
            .shell(CONTROLLER, &self.paths.root)
            .args([
                "sudo",
                "-n",
                "bash",
                "-ec",
                POD_LIST,
                "k1ss-lab",
                BINARY,
                self.namespace,
                &self.fixture.web.to_string(),
            ])
            .output()
            .context("Failed to launch limactl to list the pods")?;
        ensure!(
            output.status.success(),
            "listing the pods failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        serde_json::from_slice(&output.stdout).context("Invalid pod listing")
    }

    fn scan(&self, image: &str) -> Result<String> {
        let output = Lima::input(
            self.lima.shell(CONTROLLER, &self.paths.root).args([
                "sudo",
                "-n",
                "bash",
                "-ec",
                REGISTRY_SCAN,
                "k1ss-lab",
                image,
            ]),
            format!("{SECRET}\n{GREETING}\n").as_bytes(),
            "scan the registry image",
        )?;
        Ok(output)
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
            let message = scrub(&format!("{error:#}"));
            println!("FAIL {number}/{CHECKS} {title}: {message}");
            bail!("Build check {number} failed: {message}")
        }
    }
}

fn set_variable(environment: &mut Value, name: &str, value: &str) -> Result<()> {
    let variable = environment["variables"]
        .as_array_mut()
        .and_then(|variables| variables.iter_mut().find(|item| item["name"] == name))
        .with_context(|| format!("The environment has no {name} variable"))?;
    variable["value"] = json!(value);
    Ok(())
}

fn image(build: &Build) -> Result<String> {
    build
        .image
        .clone()
        .filter(|image| image.starts_with(REGISTRY) && image.contains("@sha256:"))
        .with_context(|| format!("build {} has no registry image by digest", &build.id[..16]))
}

fn digest(image: &str) -> &str {
    image.rsplit_once('@').map_or(image, |(_, digest)| digest)
}

fn last_line(text: &str) -> &str {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(text)
        .trim()
}

/// Hides the secret in any text the command prints.
fn scrub(text: &str) -> String {
    text.replace(SECRET, "****")
}

fn status(error: &anyhow::Error) -> Option<u16> {
    error
        .downcast_ref::<Rejected>()
        .map(|rejected| rejected.status)
}

/// Commits both Dockerfiles in a temporary clone and pushes them over the
/// controller's Git endpoint. The token reaches Git through a credential
/// helper that reads it from the environment, never from the command line.
fn push(repository: &str, token: &str) -> Result<()> {
    let work = env::temp_dir().join(format!("k1ss-lab-{repository}"));
    fs::create_dir(&work).with_context(|| format!("Failed to create {}", work.display()))?;
    let pushed = commit_and_push(&work, repository, token);
    let removed = fs::remove_dir_all(&work);
    pushed?;
    removed.with_context(|| format!("Failed to remove {}", work.display()))?;
    println!("Pushed the Dockerfiles to {repository}");
    Ok(())
}

fn commit_and_push(work: &Path, repository: &str, token: &str) -> Result<()> {
    fs::create_dir(work.join("failing"))?;
    fs::write(work.join("Dockerfile"), DOCKERFILE)?;
    fs::write(work.join("failing/Dockerfile"), FAILING_DOCKERFILE)?;
    git(work, None, &["init", "-q", "-b", "main"])?;
    git(work, None, &["add", "."])?;
    git(
        work,
        None,
        &["commit", "-q", "-m", "Add the build test images"],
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
    )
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
            "user.name=Hotel Vaulnaire",
            "-c",
            "user.email=build-test@vaulnaire.test",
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
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        arguments[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lab_dockerfile_uses_a_secret_mount_and_a_build_arg() {
        assert!(DOCKERFILE.lines().any(|line| line == "ARG GREETING"));
        let step = DOCKERFILE
            .lines()
            .find(|line| line.starts_with("RUN --mount=type=secret,id=BUILD_TOKEN "))
            .expect("a RUN step that mounts BUILD_TOKEN");
        assert!(step.contains("/run/secrets/BUILD_TOKEN"));
        assert!(step.contains(SECRET_SHA256));
        assert!(step.contains("echo \"greeting=$GREETING\""));
        assert!(!DOCKERFILE.contains(SECRET));
        assert!(FAILING_DOCKERFILE.lines().any(|line| line == "RUN exit 3"));
    }

    #[test]
    fn printed_text_never_shows_the_secret() {
        let message = format!("RUN test {SECRET} failed, {SECRET}");
        let printed = scrub(&message);
        assert!(!printed.contains(SECRET));
        assert_eq!(printed, "RUN test **** failed, ****");
    }

    #[test]
    fn digest_is_the_part_after_the_at_sign() {
        assert_eq!(digest("10.77.0.1:5000/k1ss/a/b@sha256:0123"), "sha256:0123");
    }
}
