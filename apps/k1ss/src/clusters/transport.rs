use std::{
    io,
    net::{IpAddr, SocketAddr},
    os::unix::fs::FileTypeExt,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use sea_orm::DatabaseConnection;
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpSocket, UnixListener, UnixStream},
    task::JoinSet,
    time::{MissedTickBehavior, interval, timeout},
};

use super::{
    access::Broker,
    distribution,
    negotiation::{self, Releases},
    node, reservation,
    state::{self, Answer, Hello, Job, Report},
};
use crate::{
    applications::observability, builds::builder::Builders, exposure::system::Applies,
    network::CONTROLLER_ADDRESS, path::RUNTIME_DIR,
};

const ADDRESS: SocketAddr = SocketAddr::new(IpAddr::V4(CONTROLLER_ADDRESS), 5479);
const DEADLINE: Duration = Duration::from_secs(8);
const MAX_MESSAGE: u32 = 128 * 1024;
const MAX_CONNECTIONS: usize = 16;

#[derive(Clone, Copy)]
pub(crate) struct ProvisioningAvailable;

fn local_path() -> PathBuf {
    std::path::Path::new(RUNTIME_DIR).join("clusters.sock")
}

pub(crate) fn listeners() -> Result<(TcpListener, UnixListener)> {
    let socket = crate::metrics::transport::wireguard_socket()?;
    socket.set_reuse_address(true)?;
    socket.bind(&ADDRESS.into())?;
    socket.listen(MAX_CONNECTIONS as i32)?;
    let tcp = TcpListener::from_std(socket.into())?;
    let path = local_path();
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) => {
            ensure!(
                metadata.file_type().is_socket(),
                "Unexpected file at the cluster socket"
            );
            std::fs::remove_file(&path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let unix = UnixListener::bind(path)?;
    Ok((tcp, unix))
}

/// What the controller side of the transport hands to every connection.
#[derive(Clone)]
pub(crate) struct Services {
    pub(crate) broker: Broker,
    pub(crate) observations: observability::Broker,
    pub(crate) builders: Builders,
    pub(crate) exposures: Applies,
    pub(crate) releases: Releases,
}

pub(crate) async fn controller(
    tcp: TcpListener,
    unix: UnixListener,
    database: DatabaseConnection,
    services: Services,
) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = tcp.accept(), if connections.len() < MAX_CONNECTIONS => {
                match accepted {
                    Ok((socket, source)) => {
                        let IpAddr::V4(address) = source.ip() else { continue };
                        let Some(slot) = state::address_slot(address).filter(|slot| *slot > 1) else { continue };
                        let database = database.clone();
                        connections.spawn(serve(socket, database, slot, services.clone()));
                    }
                    Err(error) => {
                        eprintln!("Cluster listener failed: {error}");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
            accepted = unix.accept(), if connections.len() < MAX_CONNECTIONS => {
                match accepted {
                    Ok((socket, _)) if socket.peer_cred().is_ok_and(|credentials| credentials.uid() == 0) => {
                        connections.spawn(serve(socket, database.clone(), 1, services.clone()));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        eprintln!("Local cluster listener failed: {error}");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        }
    }
}

async fn serve(
    mut socket: impl AsyncRead + AsyncWrite + Unpin,
    database: DatabaseConnection,
    slot: u16,
    services: Services,
) {
    let Services {
        broker,
        observations,
        builders,
        exposures,
        releases,
    } = services;
    let _ = timeout(DEADLINE, async {
        greet(&mut socket, &database, slot, &releases)
            .await
            .map_err(|error| {
                eprintln!("Cluster Agent greeting failed: {error:#}");
                error
            })?;
        let mut report = read::<Option<Report>>(&mut socket).await?;
        let observed = report
            .as_mut()
            .and_then(|report| report.observed.take().map(|value| (report.cluster, value)));
        let exported = report.as_mut().and_then(|report| {
            report
                .exported
                .take()
                .map(|export| (report.cluster, export))
        });
        let builder = report
            .as_mut()
            .and_then(|report| report.builder.take().map(|value| (report.cluster, value)));
        let exposure = report
            .as_mut()
            .and_then(|report| report.exposure.take().map(|value| (report.cluster, value)));
        let mut job = state::poll(&database, slot, report)
            .await
            .map_err(|error| {
                eprintln!("Cluster state reconciliation failed: {error:#}");
                error
            })?;
        if let Some(job) = job.as_mut().filter(|job| job.deletion.is_none()) {
            let access = tokio::task::spawn_blocking(|| {
                crate::builds::registry_service::pull_access(std::path::Path::new(
                    crate::path::DATA_DIR,
                ))
            })
            .await?;
            match access {
                Ok(access) => job.registry = Some(access),
                // A new node without the registry credentials would start K3s
                // unable to pull built images, so it gets no job until they exist.
                Err(error) if !job.installed => {
                    eprintln!("Cluster provisioning waits for the private registry: {error:#}");
                    return Err(error);
                }
                // An installed node keeps running and converges at a later poll.
                Err(_) => {}
            }
        }
        if let Some(job) = job
            .as_mut()
            .filter(|job| job.server.is_none() && job.installed && job.deletion.is_none())
        {
            if slot == 1
                && let Some(deployment) = job.deployment.as_mut()
                && deployment.prepare(&database, job.cluster).await.is_err()
            {
                eprintln!("Cluster deployment could not open its required application secrets");
            }
            // An Apply without its routes would remove the live ones: it waits
            // for the next poll instead.
            if let Some(deployment) = job.deployment.as_mut()
                && let Err(error) = deployment.prepare_routes(&database).await
            {
                eprintln!("Cluster deployment could not compute its public routes: {error}");
                job.deployment = None;
            }
            if slot == 1 {
                job.observation = observations
                    .pending(
                        job.cluster,
                        observed
                            .filter(|(cluster, _)| *cluster == job.cluster)
                            .map(|(_, value)| value),
                    )
                    .await;
            }
            // Every poll of the server Agent reconciles the builder, so that
            // the cluster view reports it and a build finds it installed.
            job.builder = crate::builds::builder::plan(
                &database,
                &builders,
                job.cluster,
                builder
                    .filter(|(cluster, _)| *cluster == job.cluster)
                    .map(|(_, value)| value),
            )
            .await;
            // `gateways` lists every installed member of the cluster.
            let controller_member = job
                .gateways
                .iter()
                .any(|(address, _)| *address == CONTROLLER_ADDRESS);
            job.exposure = crate::exposure::system::plan(
                &exposures,
                job.cluster,
                exposure
                    .filter(|(cluster, _)| *cluster == job.cluster)
                    .map(|(_, value)| value),
                controller_member,
            );
            job.export = broker
                .pending(
                    job.cluster,
                    exported
                        .filter(|(cluster, _)| *cluster == job.cluster)
                        .map(|(_, export)| export),
                )
                .await;
        }
        write(&mut socket, &job).await
    })
    .await;
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn local_agent() -> Result<()> {
    // This root service runs on the controller host after k1ss.service, so
    // after the WireGuard interface the registry listens on.
    tokio::spawn(crate::builds::registry_service::keep_trying(
        "install the private registry",
        crate::builds::registry_service::ensure,
    ));
    agent(true, Some("k1ss.service".to_owned())).await;
    Ok(())
}

pub(crate) async fn remote_agent() {
    agent(false, std::env::var("K1SS_WIREGUARD_UNIT").ok()).await;
}

async fn agent(local: bool, wireguard_unit: Option<String>) {
    let mut ticker = interval(Duration::from_secs(5));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut report = None;
    loop {
        ticker.tick().await;
        let result = timeout(DEADLINE, async {
            if local {
                let mut stream = UnixStream::connect(local_path()).await?;
                exchange(&mut stream, &report).await
            } else {
                let socket = crate::metrics::transport::wireguard_socket()?;
                let mut stream = TcpSocket::from_std_stream(socket.into())
                    .connect(ADDRESS)
                    .await?;
                exchange(&mut stream, &report).await
            }
        })
        .await;
        let job = match result {
            Ok(Ok(job)) => job,
            Ok(Err(error)) => {
                eprintln!("K3s Agent failed to fetch its cluster job: {error:#}");
                continue;
            }
            Err(_) => {
                eprintln!("K3s Agent timed out waiting for its cluster job");
                continue;
            }
        };
        let Some(job) = job else {
            report = None;
            continue;
        };
        let id = job.cluster;
        let unit = wireguard_unit.clone();
        let was_installed = job.installed;
        match tokio::task::spawn_blocking(move || execute(job, unit.as_deref())).await {
            Ok(Ok(next)) => report = next,
            Ok(Err(error)) => {
                eprintln!("K3s Agent could not reconcile the assignment: {error:#}");
                report = (!was_installed).then_some(Report {
                    cluster: id,
                    installed: false,
                    token: None,
                    ready_addresses: None,
                    inventory: None,
                    operation: None,
                    exported: None,
                    observed: None,
                    retirement: None,
                    deleted: None,
                    deployment: None,
                    builder: None,
                    exposure: None,
                    certificates: None,
                });
            }
            Err(error) => eprintln!("K3s Agent worker failed: {error}"),
        }
    }
}

/// Tells whether an installed node may be brought up to date in place. Never
/// while it is retired or deleted, nor on a machine that is not a member of
/// the cluster, so that convergence cannot provision a node again.
fn converges(job: &Job, member: bool) -> bool {
    job.installed && member && job.retirement.is_none() && job.deletion.is_none()
}

/// The gateway list of a server job, `None` when the controller did not
/// compute it: it does only for an installed server, and an empty list then
/// means that no node may carry the label. A server being provisioned again
/// must leave the live labels, and Traefik, alone.
fn wanted_gateways(
    installed: bool,
    gateways: &[(std::net::Ipv4Addr, bool)],
) -> Option<&[(std::net::Ipv4Addr, bool)]> {
    installed.then_some(gateways)
}

fn execute(job: Job, wireguard_unit: Option<&str>) -> Result<Option<Report>> {
    ensure!(
        job.version == distribution::VERSION,
        "This Agent must run the k1ss release required by the cluster"
    );
    if let Some(mode) = job.deletion {
        let result = node::retire_cluster(job.cluster, job.server.is_none(), mode);
        if let Err(error) = &result {
            eprintln!("K3s Agent could not remove this cluster: {error:#}");
        }
        return Ok(Some(Report {
            cluster: job.cluster,
            installed: true,
            token: None,
            ready_addresses: None,
            inventory: None,
            operation: None,
            exported: None,
            observed: None,
            retirement: None,
            deleted: Some(result.is_ok()),
            deployment: None,
            builder: None,
            exposure: None,
            certificates: None,
        }));
    }
    let converging = converges(&job, node::member_of(job.cluster));
    let outdated = converging && job.registry.as_ref().is_some_and(node::registry_outdated);
    if !job.installed || outdated {
        let provisioned = node::provision(node::Provision {
            cluster: job.cluster,
            address: job.address,
            server: job.server,
            pod_cidr: &job.pod_cidr,
            service_cidr: &job.service_cidr,
            dedicated: job.dedicated,
            wireguard_unit,
            token: job.token.as_deref(),
            registry: job.registry.as_ref(),
            restart: outdated,
        });
        match provisioned {
            Ok(()) => {}
            Err(error) if !job.installed => return Err(error),
            // A running node keeps serving its other operations meanwhile.
            Err(error) => {
                eprintln!("K3s Agent could not update the private registry access: {error:#}")
            }
        }
    }
    if converging && job.address != CONTROLLER_ADDRESS && !node::buildkit_sysctl_applied() {
        node::allow_rootless_buildkit();
    }
    let retirement = job.retirement.map(|action| {
        super::retirement::execute(job.address, job.cluster, job.server.is_none(), action)
    });
    if job.server.is_some() {
        return Ok((!job.installed || retirement.is_some()).then_some(Report {
            cluster: job.cluster,
            installed: true,
            token: None,
            ready_addresses: None,
            inventory: None,
            operation: None,
            exported: None,
            observed: None,
            retirement,
            deleted: None,
            deployment: None,
            builder: None,
            exposure: None,
            certificates: None,
        }));
    }
    let token =
        std::fs::read_to_string(std::path::Path::new(node::DATA_DIR).join("server/agent-token"))
            .context("K3s server has not published the agent token")?;
    let operation = job
        .operation
        .map(|operation| super::namespaces::execute(job.address, operation));
    let exported = job
        .export
        .map(|request| super::access::issue(job.address, request));
    let deployment = job
        .deployment
        .map(|job_deploy| crate::applications::deployment::execute(job.address, job_deploy));
    let observed = job
        .observation
        .map(|observation| observability::execute(job.address, observation));
    let builder = crate::builds::builder::reconcile(job.address, job.builder);
    let exposure = crate::exposure::system::reconcile(job.address, job.exposure);
    let certificates = crate::exposure::cert_manager::observe(job.address);
    let mut inventory = super::kubernetes::observe(job.address);
    converge_nodes(
        job.address,
        &job.reservations,
        &mut inventory.nodes,
        NodeMark::Reservation,
    );
    if let Some(gateways) = wanted_gateways(job.installed, &job.gateways) {
        converge_nodes(
            job.address,
            gateways,
            &mut inventory.nodes,
            NodeMark::Gateway,
        );
        strip_legacy_gateway_labels(job.address, &inventory.nodes);
    }
    let ready_addresses = inventory
        .nodes
        .iter()
        .filter(|node| node.ready)
        .filter_map(|node| node.address)
        .collect();
    Ok(Some(Report {
        cluster: job.cluster,
        installed: true,
        token: Some(token.trim().to_owned()),
        ready_addresses: Some(ready_addresses),
        inventory: Some(inventory),
        operation,
        exported,
        observed,
        retirement,
        deleted: None,
        deployment,
        builder,
        exposure,
        certificates,
    }))
}

/// What the server Agent keeps in step on the nodes: the reservation taint
/// or the gateway label.
#[derive(Clone, Copy)]
enum NodeMark {
    Reservation,
    Gateway,
}

impl NodeMark {
    fn present(self, node: &super::kubernetes::Node) -> bool {
        match self {
            Self::Reservation => node.reserved,
            Self::Gateway => node.gateway,
        }
    }

    fn record(self, node: &mut super::kubernetes::Node, set: bool) {
        match self {
            Self::Reservation => node.reserved = set,
            Self::Gateway => node.gateway = set,
        }
    }

    fn args(self, change: &reservation::Change) -> Vec<String> {
        match self {
            Self::Reservation => reservation::command_args(change),
            Self::Gateway => reservation::label_args(change),
        }
    }

    fn changes(
        self,
        wanted: &[(std::net::Ipv4Addr, bool)],
        observed: &[(String, Option<std::net::Ipv4Addr>, bool)],
    ) -> Vec<reservation::Change> {
        match self {
            Self::Reservation => reservation::changes(wanted, observed),
            Self::Gateway => reservation::label_changes(wanted, observed),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Reservation => "reservation",
            Self::Gateway => "gateway label",
        }
    }
}

fn converge_nodes(
    address: std::net::Ipv4Addr,
    wanted: &[(std::net::Ipv4Addr, bool)],
    nodes: &mut [super::kubernetes::Node],
    mark: NodeMark,
) {
    let observed = nodes
        .iter()
        .map(|node| (node.name.clone(), node.address, mark.present(node)))
        .collect::<Vec<_>>();
    for change in mark.changes(wanted, &observed) {
        let args = mark.args(&change);
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        match super::kubernetes::kubectl(address, &args).output() {
            Ok(output) if output.status.success() => {
                if let Some(node) = nodes.iter_mut().find(|node| node.name == change.node) {
                    mark.record(node, change.set);
                }
            }
            Ok(output) => eprintln!(
                "K3s Agent could not update the {} of node {}: {}",
                mark.name(),
                change.node,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            Err(error) => eprintln!(
                "K3s Agent could not update the {} of node {}: {error}",
                mark.name(),
                change.node
            ),
        }
    }
}

/// Removes the gateway label k1ss set before it moved under the
/// `node-restriction.kubernetes.io/` prefix, once per node that carries it.
fn strip_legacy_gateway_labels(address: std::net::Ipv4Addr, nodes: &[super::kubernetes::Node]) {
    for node in nodes.iter().filter(|node| node.legacy_gateway) {
        let args = reservation::legacy_label_args(&node.name);
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        match super::kubernetes::kubectl(address, &args).output() {
            Ok(output) if output.status.success() => {}
            Ok(output) => eprintln!(
                "K3s Agent could not remove the old gateway label of node {}: {}",
                node.name,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            Err(error) => eprintln!(
                "K3s Agent could not remove the old gateway label of node {}: {error}",
                node.name
            ),
        }
    }
}

/// Reads the Agent's `Hello`, records it and answers it. An invalid `Hello`
/// closes the connection.
async fn greet(
    socket: &mut (impl AsyncRead + AsyncWrite + Unpin),
    database: &DatabaseConnection,
    slot: u16,
    releases: &Releases,
) -> Result<()> {
    let hello = read::<Hello>(socket).await?;
    negotiation::validate(&hello)?;
    let controller = crate::version::VERSION;
    let (answer, state) = negotiation::negotiate(&hello, controller, releases);
    let recorded = negotiation::Recorded {
        controller: controller.to_owned(),
        state,
    };
    // The version is an observation: a failed write must not keep the Agent
    // from its Job.
    if let Err(error) = negotiation::record(database, slot, &hello, &recorded).await {
        eprintln!("The Agent version could not be recorded: {error}");
    }
    write(socket, &answer).await
}

async fn exchange(
    socket: &mut (impl AsyncRead + AsyncWrite + Unpin),
    report: &Option<Report>,
) -> Result<Option<Job>> {
    write(socket, &Hello::current()).await?;
    if let Answer::Update { version, .. } = read(socket).await? {
        eprintln!("K3s Agent was offered k1ss {version}, which it cannot install yet");
    }
    write(socket, report).await?;
    read(socket).await
}

async fn read<T: DeserializeOwned>(socket: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let size = socket.read_u32().await?;
    ensure!(
        (1..=MAX_MESSAGE).contains(&size),
        "Invalid cluster message size"
    );
    let mut payload = vec![0; size as usize];
    socket.read_exact(&mut payload).await?;
    Ok(serde_json::from_slice(&payload)?)
}

async fn write(socket: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
    let payload = serde_json::to_vec(value)?;
    ensure!(
        payload.len() <= MAX_MESSAGE as usize,
        "Cluster message too large"
    );
    socket.write_u32(payload.len() as u32).await?;
    socket.write_all(&payload).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed_job() -> Result<Job> {
        Ok(serde_json::from_str(
            r#"{"cluster":"7f1d3c2a-4b5e-4c6d-8e9f-0a1b2c3d4e5f","version":"v1.35.11+k3s1",
                "address":"10.77.0.2","server":"10.77.0.1","pod_cidr":"10.42.0.0/16",
                "service_cidr":"10.43.0.0/16","dedicated":false,"token":null,"installed":true}"#,
        )?)
    }

    #[tokio::test]
    async fn hello_is_sent_before_the_job() -> Result<()> {
        let (mut agent, mut controller) = tokio::io::duplex(4096);
        let controller = tokio::spawn(async move {
            let hello: serde_json::Value = read(&mut controller).await?;
            write(&mut controller, &Answer::Proceed).await?;
            let report: Option<Report> = read(&mut controller).await?;
            write(&mut controller, &None::<Job>).await?;
            anyhow::Ok((hello, report.is_none()))
        });
        let job = exchange(&mut agent, &None).await?;
        let (hello, no_report) = controller.await??;
        assert!(job.is_none());
        assert!(no_report);
        assert_eq!(
            hello,
            serde_json::json!({
                "version": crate::version::VERSION,
                "architecture": crate::version::architecture(),
            })
        );
        Ok(())
    }

    #[tokio::test]
    async fn update_answer_still_leads_to_the_job() -> Result<()> {
        let (mut agent, mut controller) = tokio::io::duplex(4096);
        let controller = tokio::spawn(async move {
            let _: Hello = read(&mut controller).await?;
            let offer = Answer::Update {
                version: "0.9.0".to_owned(),
                sha256: "0".repeat(64),
                size: 1,
            };
            write(&mut controller, &offer).await?;
            let _: Option<Report> = read(&mut controller).await?;
            write(&mut controller, &None::<Job>).await
        });
        assert!(exchange(&mut agent, &None).await?.is_none());
        controller.await??;
        Ok(())
    }

    #[tokio::test]
    async fn controller_answers_and_records_the_hello() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        negotiation::testing::seed_machine(&database, 2, "Hôtel Vaulnaire").await?;
        let (mut agent, mut controller) = tokio::io::duplex(4096);
        write(
            &mut agent,
            &serde_json::json!({"version": "0.0.1", "architecture": "aarch64", "later": true}),
        )
        .await?;
        greet(&mut controller, &database, 2, &Releases::unavailable()).await?;
        let answer = timeout(Duration::from_secs(5), read::<Answer>(&mut agent)).await??;
        assert_eq!(answer, Answer::Proceed);

        let machine = negotiation::testing::machine(&database, "Hôtel Vaulnaire").await?;
        assert_eq!(machine.agent_version.as_deref(), Some("0.0.1"));
        assert_eq!(machine.agent_architecture.as_deref(), Some("aarch64"));
        let recorded: negotiation::Recorded =
            serde_json::from_str(machine.update_state.as_deref().unwrap_or_default())?;
        assert_eq!(recorded.controller, crate::version::VERSION);
        assert_eq!(
            recorded.state,
            negotiation::UpdateState::NoRelease {
                reason: format!("no release of {} is available", crate::version::VERSION),
            }
        );
        Ok(())
    }

    #[tokio::test]
    async fn controller_refuses_an_invalid_hello() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = crate::database::open(&directory.path().join("k1ss.db")).await?;
        let (mut agent, mut controller) = tokio::io::duplex(4096);
        write(
            &mut agent,
            &serde_json::json!({"version": "0.1.0; rm", "architecture": "x86_64"}),
        )
        .await?;
        assert!(
            greet(&mut controller, &database, 2, &Releases::unavailable())
                .await
                .is_err()
        );
        drop(controller);
        assert!(read::<Answer>(&mut agent).await.is_err());
        Ok(())
    }

    #[test]
    fn only_installed_members_outside_retirement_and_deletion_converge() -> Result<()> {
        let job = installed_job()?;
        assert!(converges(&job, true));
        assert!(!converges(&job, false));

        let mut new = installed_job()?;
        new.installed = false;
        assert!(!converges(&new, true));

        let mut deleted = installed_job()?;
        deleted.deletion = Some(super::super::deletion::Mode::Destroy);
        assert!(!converges(&deleted, true));

        let mut retiring = installed_job()?;
        retiring.retirement = Some(serde_json::from_value(serde_json::json!({
            "id": "0b6f2f0e-8c1a-4d2b-9e3f-1a2b3c4d5e6f",
            "stage": "drain",
            "name": "worker",
            "uid": "uid",
            "allow_empty_dir": false
        }))?);
        assert!(!converges(&retiring, true));
        Ok(())
    }

    #[test]
    fn gateway_labels_converge_only_when_the_list_was_computed() -> Result<()> {
        // A server queued, provisioning or failed gets no list: no label is
        // touched, even though the field is empty.
        let mut provisioning = installed_job()?;
        provisioning.installed = false;
        assert!(wanted_gateways(provisioning.installed, &provisioning.gateways).is_none());

        // An installed cluster without any gateway strips every label.
        let installed = installed_job()?;
        assert_eq!(
            wanted_gateways(installed.installed, &installed.gateways),
            Some(&[][..])
        );
        let wanted = wanted_gateways(installed.installed, &installed.gateways).unwrap_or_default();
        let observed = [(
            "agent".to_owned(),
            Some(std::net::Ipv4Addr::new(10, 77, 0, 2)),
            true,
        )];
        assert_eq!(reservation::label_changes(wanted, &observed).len(), 1);
        Ok(())
    }
}
