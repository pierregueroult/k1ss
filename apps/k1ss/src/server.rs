use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::GracefulShutdown,
    service::TowerToHyperService,
};
use std::{io, net::SocketAddr, time::Duration};
use thiserror::Error;
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    task::JoinSet,
    time::timeout,
};

const MAX_CONNECTIONS: usize = 128;

#[derive(Debug, Error)]
pub(crate) enum ServerError {
    #[error("Failed to register {signal} handler")]
    Signal {
        signal: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("Failed to bind {address}")]
    Bind {
        address: SocketAddr,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    OpenDatabase(anyhow::Error),
    #[error("Failed to initialize the owner account")]
    InitOwner(#[source] anyhow::Error),
    #[error("Failed to initialize the WireGuard network")]
    Network(#[source] anyhow::Error),
    #[error("Failed to notify systemd that k1ss is ready")]
    NotifyReady(#[source] io::Error),
    #[error("Failed to accept a connection")]
    Accept(#[source] io::Error),
    #[error("SQLite shutdown timed out")]
    DatabaseShutdownTimeout(#[source] tokio::time::error::Elapsed),
    #[error("Failed to close SQLite database")]
    CloseDatabase(#[source] sea_orm::DbErr),
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run(
    address: SocketAddr,
    secure_cookies: bool,
    wireguard: Option<crate::config::WireguardConfig>,
) -> Result<(), ServerError> {
    let mut terminate = signal(SignalKind::terminate()).map_err(|source| ServerError::Signal {
        signal: "SIGTERM",
        source,
    })?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|source| ServerError::Signal {
        signal: "SIGINT",
        source,
    })?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|source| ServerError::Bind { address, source })?;
    let database = crate::database::open(&crate::path::database_file())
        .await
        .map_err(ServerError::OpenDatabase)?;
    crate::auth::owner::provision(&database)
        .await
        .map_err(ServerError::InitOwner)?;
    let builds = tokio::spawn(crate::applications::git::run(database.clone()));
    let mut router = crate::http::router(database.clone(), secure_cookies);
    let mut metrics = None;
    let mut clusters = None;
    let network = if let Some(config) = wireguard {
        let directory = std::path::Path::new(crate::path::DATA_DIR);
        let (mut controller, peer) =
            crate::network::controller::Controller::start(directory, config.endpoint, &database)
                .await
                .map_err(ServerError::Network)?;
        controller
            .refresh(&database)
            .await
            .map_err(ServerError::Network)?;
        router = router.layer(axum::Extension(peer));
        let listener = crate::metrics::transport::listener()
            .map_err(|error| ServerError::Network(error.into()))?;
        metrics = Some(tokio::spawn(crate::metrics::transport::controller(
            listener,
            database.clone(),
        )));

        match crate::clusters::transport::listeners() {
            Ok((tcp, unix)) => {
                let broker = crate::clusters::access::Broker::default();
                router = router.layer(axum::Extension(broker.clone()));
                let observations = crate::applications::observability::Broker::default();
                router = router.layer(axum::Extension(observations.clone()));
                router = router.layer(axum::Extension(
                    crate::clusters::transport::ProvisioningAvailable,
                ));
                clusters = Some(tokio::spawn(crate::clusters::transport::controller(
                    tcp,
                    unix,
                    database.clone(),
                    broker,
                    observations,
                )));
            }
            Err(error) => eprintln!("Cluster provisioning is unavailable: {error:#}"),
        }

        let database = database.clone();
        Some(tokio::spawn(async move {
            let period = Duration::from_secs(2);
            let mut refresh =
                tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                refresh.tick().await;
                if let Err(error) = controller.refresh(&database).await {
                    eprintln!("Failed to update WireGuard peers: {error:#}");
                }
            }
        }))
    } else {
        None
    };
    crate::service::notify_ready().map_err(ServerError::NotifyReady)?;
    println!("k1ss listening on {address}");

    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5))
        .keep_alive(false);
    let graceful = GracefulShutdown::new();
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result {
                    eprintln!("Connection task failed: {error}");
                }
            }
            connection = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                let (stream, _) = connection.map_err(ServerError::Accept)?;
                let service = TowerToHyperService::new(router.clone());
                let connection = http.serve_connection(TokioIo::new(stream), service);
                let connection = graceful.watch(connection);
                connections.spawn(async move {
                    let _ = connection.await;
                });
            }
        }
    }

    drop(listener);
    if timeout(Duration::from_secs(10), graceful.shutdown())
        .await
        .is_err()
    {
        eprintln!("Connection shutdown timed out");
        connections.abort_all();
    }
    while connections.join_next().await.is_some() {}
    drop(router);
    if let Some(clusters) = clusters {
        clusters.abort();
        let _ = clusters.await;
    }
    if let Some(metrics) = metrics {
        metrics.abort();
        let _ = metrics.await;
    }
    if let Some(network) = network {
        network.abort();
        let _ = network.await;
    }
    builds.abort();
    let _ = builds.await;
    timeout(Duration::from_secs(3), database.close())
        .await
        .map_err(ServerError::DatabaseShutdownTimeout)?
        .map_err(ServerError::CloseDatabase)?;
    Ok(())
}
