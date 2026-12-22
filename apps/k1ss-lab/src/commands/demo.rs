use std::{
    fs::OpenOptions,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    api::{Api, Rejected},
    port,
};
use crate::{
    lima::{AGENT, CONTROLLER, Lima},
    paths::Paths,
};

const NAME: &str = "Lab demo";
const WAIT_LIMIT: Duration = Duration::from_secs(300);
const SECRET: &str = "Demo message";

#[derive(Deserialize, Serialize)]
struct Demo {
    environment: Uuid,
    web: Uuid,
    stateful: Uuid,
    volume: Uuid,
    endpoint: Uuid,
    connection: Uuid,
    application: Option<Uuid>,
    #[serde(default)]
    initialized: bool,
}

impl Demo {
    fn new() -> Self {
        Self {
            environment: Uuid::new_v4(),
            web: Uuid::new_v4(),
            stateful: Uuid::new_v4(),
            volume: Uuid::new_v4(),
            endpoint: Uuid::new_v4(),
            connection: Uuid::new_v4(),
            application: None,
            initialized: false,
        }
    }

    fn configuration(&self, cluster: Uuid) -> Value {
        let components = [
            (self.web, "Web", "service"),
            (self.stateful, "Stateful web", "stateful"),
        ]
        .map(|(id, name, kind)| {
            json!({
                "id":id,"name":name,"kind":kind,"image":"nginxinc/nginx-unprivileged:alpine",
                "replicas":1,"cpuMillis":100,"memoryMib":64,"readiness":{"port":8080,"path":"/"}
            })
        });
        json!({
            "name":NAME,
            "description":"Two HTTP workloads with a private connection, persistent data and a lab secret.",
            "components":components,
            "environments":[{
                "id":self.environment,"name":"Development","clusterId":cluster,"namespace":"","overrides":{}
            }],
            "network":{
                "endpoints":[{
                    "id":self.endpoint,"name":"Stateful HTTP","componentId":self.stateful,"port":8080,"protocol":"tcp"
                }],
                "connections":[{"id":self.connection,"sourceId":self.web,"endpointId":self.endpoint}]
            },
            "volumes":[{
                "id":self.volume,"name":"Demo data","sizeMib":1024,
                "mount":{"componentId":self.stateful,"path":"/data","readOnly":false}
            }]
        })
    }

    fn load(lima: &Lima<'_>, paths: &Paths) -> Result<Option<Self>> {
        let output = lima
            .shell(CONTROLLER, &paths.root)
            .args([
                "sh",
                "-ec",
                r#"state="$HOME/.local/state/k1ss-lab/demo.json"
if [ -f "$state" ]; then cat "$state"; fi"#,
            ])
            .output()?;
        ensure!(output.status.success(), "Failed to read the lab demo state");
        if output.stdout.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            serde_json::from_slice(&output.stdout).context("Invalid lab demo state")?,
        ))
    }

    fn save(&self, lima: &Lima<'_>, paths: &Paths) -> Result<()> {
        Lima::send(
            lima.shell(CONTROLLER, &paths.root).args([
                "sh",
                "-ec",
                r#"umask 077
directory="$HOME/.local/state/k1ss-lab"
mkdir -p "$directory"
staged=$(mktemp "$directory/.demo.XXXXXXXX")
trap 'rm -f "$staged"' EXIT
cat > "$staged"
sync "$staged"
mv "$staged" "$directory/demo.json"
sync "$directory""#,
            ]),
            &serde_json::to_vec(self)?,
            "persist the lab demo state",
        )
    }
}

/// The identities of the seeded demo that other lab checks work on.
pub(super) struct Seeded {
    pub(super) application: Uuid,
    pub(super) environment: Uuid,
    pub(super) web: Uuid,
    pub(super) stateful: Uuid,
    pub(super) endpoint: Uuid,
}

/// The demo seeded by `up --demo`, once its first deployment succeeded.
pub(super) fn seeded(lima: &Lima<'_>, paths: &Paths) -> Result<Option<Seeded>> {
    Ok(Demo::load(lima, paths)?
        .filter(|demo| demo.initialized)
        .and_then(|demo| {
            Some(Seeded {
                application: demo.application?,
                environment: demo.environment,
                web: demo.web,
                stateful: demo.stateful,
                endpoint: demo.endpoint,
            })
        }))
}

#[derive(Deserialize)]
struct Fleet {
    nodes: Vec<FleetNode>,
}

#[derive(Deserialize)]
struct FleetNode {
    id: Uuid,
    address: Option<std::net::Ipv4Addr>,
    hostname: String,
}

#[derive(Deserialize)]
struct Clusters {
    clusters: Vec<Cluster>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cluster {
    id: Uuid,
    nodes: Vec<Node>,
    inventory_fresh: bool,
    inventory: Option<Inventory>,
    deletion_mode: Option<String>,
}

#[derive(Deserialize)]
struct Node {
    id: Uuid,
    name: String,
    role: String,
    phase: String,
    ready: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Inventory {
    api_ready: bool,
}

#[derive(Deserialize)]
struct Created {
    id: Uuid,
}

fn cluster_for(api: &Api, controller: Uuid) -> Result<Option<Cluster>> {
    Ok(api
        .get::<Clusters>("/clusters")?
        .clusters
        .into_iter()
        .find(|cluster| {
            cluster
                .nodes
                .iter()
                .any(|node| node.id == controller && node.role == "server")
        }))
}

/// The ready cluster whose K3s server is the lab controller, if the controller
/// manages one.
pub(super) fn lab_cluster(api: &Api) -> Result<Option<Uuid>> {
    let fleet: Fleet = api.get("/fleet")?;
    let Some(controller) = fleet
        .nodes
        .iter()
        .find(|node| node.address == Some([10, 77, 0, 1].into()))
    else {
        return Ok(None);
    };
    let Some(cluster) = cluster_for(api, controller.id)? else {
        return Ok(None);
    };
    ensure!(
        cluster.deletion_mode.is_none(),
        "The lab K3s cluster is being deleted"
    );
    ensure!(
        cluster.inventory_fresh
            && cluster.inventory.is_some_and(|snapshot| snapshot.api_ready)
            && cluster.nodes.iter().all(|node| node.ready),
        "The lab K3s cluster is not ready: check Infrastructure > Clusters"
    );
    Ok(Some(cluster.id))
}

fn ready_cluster(api: &Api) -> Result<Uuid> {
    let fleet: Fleet = api.get("/fleet")?;
    let controller = fleet
        .nodes
        .iter()
        .find(|node| node.address == Some([10, 77, 0, 1].into()))
        .context("The lab controller must be enrolled before creating the demo")?;
    let expected = if let Some(cluster) = cluster_for(api, controller.id)? {
        cluster.id
    } else {
        let worker = fleet
            .nodes
            .iter()
            .find(|node| node.hostname == AGENT && node.address.is_some())
            .context("The lab agent must be enrolled before creating the demo cluster")?;
        println!("Provisioning the lab K3s cluster …");
        api.post::<Created>(
            "/clusters",
            json!({
                "name":"Lab Standard","serverId":controller.id,"workerId":worker.id
            }),
        )?
        .id
    };
    wait_for("the lab K3s cluster", WAIT_LIMIT, || {
        let Some(cluster) = cluster_for(api, controller.id)? else {
            return Ok(None);
        };
        ensure!(
            cluster.id == expected && cluster.deletion_mode.is_none(),
            "The lab cluster changed or is being deleted"
        );
        if let Some(failed) = cluster.nodes.iter().find(|node| node.phase == "failed") {
            bail!("K3s provisioning failed on {}", failed.name);
        }
        Ok((cluster.inventory_fresh
            && cluster.inventory.is_some_and(|snapshot| snapshot.api_ready)
            && cluster.nodes.iter().all(|node| node.ready))
        .then_some(cluster.id))
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Application {
    application_id: Uuid,
    number: i32,
    configuration: Value,
}

impl Application {
    fn target(&self, environment: Uuid) -> Option<usize> {
        self.configuration["environments"]
            .as_array()?
            .iter()
            .position(|entry| entry["id"] == json!(environment))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Secret {
    id: Uuid,
    name: String,
    environment_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    id: Uuid,
    environment_id: Uuid,
    phase: String,
    error: Option<String>,
}

pub(super) fn run(lima: &Lima<'_>, paths: &Paths) -> Result<()> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.lima_home.join(CONTROLLER).join("k1ss-demo.lock"))?;
    lock.lock()?;
    port::check()?;
    let api = Api::login()?;
    let mut demo = match Demo::load(lima, paths)? {
        Some(demo) => demo,
        None => {
            let demo = Demo::new();
            demo.save(lima, paths)?;
            demo
        }
    };

    let mut current = if let Some(id) = demo.application {
        match api.get::<Application>(&format!("/applications/{id}")) {
            Ok(app) if demo.initialized => {
                println!(
                    "Existing demo preserved: {}",
                    app.configuration["name"].as_str().unwrap_or(NAME)
                );
                return Ok(());
            }
            Err(error)
                if demo.initialized
                    && error
                        .downcast_ref::<Rejected>()
                        .is_some_and(|e| e.status == 404) =>
            {
                println!("The previously seeded demo was removed.");
                return Ok(());
            }
            response => response?,
        }
    } else {
        let existing = api
            .get::<Vec<Application>>("/applications")?
            .into_iter()
            .find(|app| app.target(demo.environment).is_some());
        let app = if let Some(app) = existing {
            app
        } else {
            api.post("/applications", demo.configuration(ready_cluster(&api)?))?
        };
        demo.application = Some(app.application_id);
        demo.save(lima, paths)?;
        app
    };

    let path = format!("/applications/{}", current.application_id);
    let environment = current
        .target(demo.environment)
        .context("The demo environment was removed during initialization")?;
    if current.number == 1 {
        let secret = api
            .get::<Vec<Secret>>(&format!("{path}/secrets"))?
            .into_iter()
            .find(|secret| {
                secret.name == SECRET && secret.environment_id == Some(demo.environment)
            });
        let secret = match secret {
            Some(secret) => secret,
            None => api.post(
                &format!("{path}/secrets"),
                json!({
                    "name":SECRET,"value":"hello-from-k1ss-lab","environmentId":demo.environment
                }),
            )?,
        };
        current.configuration["environments"][environment]["secretBindings"] = json!([{
            "componentId":demo.stateful,"variable":"K1SS_DEMO_MESSAGE","secretId":secret.id
        }]);
        current = api.patch(
            &path,
            json!({"generation":current.number,"configuration":current.configuration}),
        )?;
    }

    let deployments = format!("{path}/deployments");
    let operation = api
        .get::<Vec<Operation>>(&deployments)?
        .into_iter()
        .find(|op| op.environment_id == demo.environment);
    let id = match operation {
        Some(operation) => operation.id,
        None => {
            api.post::<Created>(
                &format!("{path}/environments/{}/deploy", demo.environment),
                json!({"generation":current.number}),
            )?
            .id
        }
    };
    wait_for("the demo deployment", WAIT_LIMIT, || {
        let Some(operation) = api
            .get::<Vec<Operation>>(&deployments)?
            .into_iter()
            .find(|op| op.id == id)
        else {
            return Ok(None);
        };
        if operation.phase == "failed" {
            bail!(
                "Demo deployment failed: {}. Retry in the dashboard.",
                operation
                    .error
                    .as_deref()
                    .unwrap_or("Kubernetes rejected the deployment")
            );
        }
        Ok((operation.phase == "succeeded").then_some(()))
    })?;
    demo.initialized = true;
    demo.save(lima, paths)?;
    println!(
        "Demo ready: {}",
        current.configuration["name"].as_str().unwrap_or(NAME)
    );
    Ok(())
}

/// Calls `check` every 3 seconds until it returns a value, for at most
/// `limit`. A gateway error from the controller counts as a pending answer.
pub(super) fn wait_for<T>(
    description: &str,
    limit: Duration,
    mut check: impl FnMut() -> Result<Option<T>>,
) -> Result<T> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        match check() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => {}
            Err(error)
                if error
                    .downcast_ref::<Rejected>()
                    .is_some_and(|e| matches!(e.status, 502..=504)) => {}
            Err(error) => return Err(error),
        }
        thread::sleep(Duration::from_secs(3));
    }
    bail!("Timed out waiting for {description}")
}
