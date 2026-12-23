use hyper::{Request, body::Incoming, server::conn::http1, service::Service};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::GracefulShutdown,
    service::TowerToHyperService,
};
use std::{
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use thiserror::Error;
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    task::JoinSet,
    time::timeout,
};

use crate::http::ClientAddress;

const MAX_CONNECTIONS: usize = 128;
const MAX_SECURE_CONNECTIONS: usize = 64;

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
    tls: Option<&crate::config::TlsConfig>,
    wireguard: Option<crate::config::WireguardConfig>,
    exposure: &crate::config::ExposureConfig,
    update: &crate::config::UpdateConfig,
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
    // Nothing runs any more of what was building before this start; queued
    // builds start again.
    if let Err(error) =
        crate::builds::queue::recover(&database, std::path::Path::new(crate::path::DATA_DIR)).await
    {
        eprintln!("Failed to fail the interrupted builds: {error}");
    }
    let builders = crate::builds::builder::Builders::default();
    let wake = crate::builds::queue::Wake::default();
    let store = crate::http::repository_store();
    let git = tokio::spawn(crate::applications::git::run(
        database.clone(),
        wake.clone(),
    ));
    let builds = tokio::spawn(crate::builds::queue::run(
        crate::builds::queue::Queue {
            db: database.clone(),
            builders: builders.clone(),
            repositories: store.clone(),
            data: std::path::PathBuf::from(crate::path::DATA_DIR),
        },
        wake.clone(),
    ));
    let mut routers = Routers::new(&database, store, secure_cookies).extension(wake);
    if exposure.private_addresses {
        routers = routers.extension(crate::exposure::PrivateAddresses);
    }
    if let Some(config) = tls {
        routers = routers.extension(crate::exposure::ControllerDomain(config.domain.clone()));
    }
    // One resolver serves the periodic checks and the checks on demand.
    let domain_checks = match crate::exposure::dns::Resolver::new(exposure.nameserver) {
        Ok(resolver) => {
            routers = routers.extension(resolver.clone());
            let root = exposure.acme_root_certificate.as_deref();
            let prober = crate::exposure::probe::Https::new(root).or_else(|error| {
                eprintln!("The route probes trust the public roots only: {error:#}");
                crate::exposure::probe::Https::new(None)
            });
            match prober {
                Ok(prober) => Some(crate::exposure::checks::spawn(
                    database.clone(),
                    resolver,
                    prober,
                )),
                Err(error) => {
                    eprintln!("Domain checks are unavailable: {error:#}");
                    None
                }
            }
        }
        Err(error) => {
            eprintln!("Domain checks are unavailable: {error:#}");
            None
        }
    };
    let mut metrics = None;
    let mut clusters = None;
    let mut build_material = None;
    let network = if let Some(config) = wireguard {
        let directory = std::path::Path::new(crate::path::DATA_DIR);
        let (mut controller, peer) = crate::network::controller::Controller::start(
            directory,
            config.endpoint,
            &database,
            exposure.private_addresses,
        )
        .await
        .map_err(ServerError::Network)?;
        // Agents reach the cluster transport as soon as their peer is set, and
        // they run what it sends: no peer is configured before it is bound.
        let (cluster_tcp, cluster_unix) =
            crate::clusters::transport::listeners().map_err(ServerError::Network)?;
        controller
            .refresh(&database)
            .await
            .map_err(ServerError::Network)?;
        routers = routers.extension(peer);
        // The root provisioner on this host installs the registry from this
        // material once it exists, see `builds::registry_service::ensure`.
        build_material = Some(tokio::spawn(crate::builds::registry_service::keep_trying(
            "create the build material",
            crate::builds::registry_service::prepare,
        )));
        let listener = crate::metrics::transport::listener()
            .map_err(|error| ServerError::Network(error.into()))?;
        metrics = Some(tokio::spawn(crate::metrics::transport::controller(
            listener,
            database.clone(),
        )));

        let broker = crate::clusters::access::Broker::default();
        routers = routers.extension(broker.clone());
        let observations = crate::applications::observability::Broker::default();
        routers = routers.extension(observations.clone());
        routers = routers.extension(builders.clone());
        routers = routers.extension(crate::clusters::transport::ProvisioningAvailable);
        clusters = Some(tokio::spawn(crate::clusters::transport::controller(
            cluster_tcp,
            cluster_unix,
            database.clone(),
            crate::clusters::transport::Services {
                broker,
                observations,
                builders,
                exposures: crate::exposure::system::Applies::new(
                    tls.map(|config| config.domain.as_str()),
                    exposure,
                ),
                releases: crate::clusters::negotiation::Releases::cached(
                    crate::release::Cache::new(
                        std::path::Path::new(crate::path::DATA_DIR).join("releases"),
                        update.release_base.clone(),
                        update.root_certificate.clone(),
                        std::path::PathBuf::from(crate::release::VERIFIED_SUMS_DIR),
                    ),
                ),
            },
        )));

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
    let certificate = crate::tls::CertificateStatus::default();
    routers = routers.extension(certificate.clone());
    let secure = match tls {
        Some(config) => {
            let directory = std::path::Path::new(crate::path::ACME_DIR);
            crate::tls::start(config, directory, certificate)
                .await
                .inspect(|_| {
                    println!(
                        "k1ss listening on https://{}:{}",
                        config.domain, config.port
                    );
                })
        }
        None => None,
    };
    crate::service::notify_ready().map_err(ServerError::NotifyReady)?;
    println!("k1ss listening on {address}");

    let shutdown = async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    };
    serve(listener, secure, routers, shutdown).await?;
    if let Some(domain_checks) = domain_checks {
        domain_checks.abort();
        let _ = domain_checks.await;
    }
    if let Some(clusters) = clusters {
        clusters.abort();
        let _ = clusters.await;
    }
    if let Some(build_material) = build_material {
        build_material.abort();
        let _ = build_material.await;
    }
    if let Some(metrics) = metrics {
        metrics.abort();
        let _ = metrics.await;
    }
    if let Some(network) = network {
        network.abort();
        let _ = network.await;
    }
    // Aborting the queue drops the running builds, whose guards kill
    // their buildctl process groups.
    builds.abort();
    let _ = builds.await;
    git.abort();
    let _ = git.await;
    timeout(Duration::from_secs(3), database.close())
        .await
        .map_err(ServerError::DatabaseShutdownTimeout)?
        .map_err(ServerError::CloseDatabase)?;
    Ok(())
}

/// One router per listener: the HTTPS router always issues secure cookies and
/// only accepts https origins, the plain router keeps the configured rule.
struct Routers {
    plain: axum::Router,
    secure: axum::Router,
}

impl Routers {
    /// Both routers share the repository store and the attempt limiter.
    fn new(
        database: &sea_orm::DatabaseConnection,
        store: crate::repositories::Store,
        secure_cookies: bool,
    ) -> Self {
        let attempts = crate::auth::attempts::Attempts::default();
        Self {
            plain: crate::http::router(
                database.clone(),
                store.clone(),
                secure_cookies,
                attempts.clone(),
            ),
            secure: crate::http::router(database.clone(), store, true, attempts),
        }
    }

    fn extension<T: Clone + Send + Sync + 'static>(self, value: T) -> Self {
        Self {
            plain: self.plain.layer(axum::Extension(value.clone())),
            secure: self.secure.layer(axum::Extension(value)),
        }
    }
}

/// The service of one connection: its router, and the address of its
/// client in every request, the only place that sets `ClientAddress`.
#[derive(Clone)]
struct ClientService {
    router: RouterService,
    client: ClientAddress,
}

type RouterService = TowerToHyperService<axum::Router>;

impl ClientService {
    fn new(router: &axum::Router, client: IpAddr) -> Self {
        Self {
            router: TowerToHyperService::new(router.clone()),
            client: ClientAddress(client),
        }
    }
}

impl Service<Request<Incoming>> for ClientService {
    type Response = <RouterService as Service<Request<Incoming>>>::Response;
    type Error = <RouterService as Service<Request<Incoming>>>::Error;
    type Future = <RouterService as Service<Request<Incoming>>>::Future;

    fn call(&self, mut request: Request<Incoming>) -> Self::Future {
        request.extensions_mut().insert(self.client);
        self.router.call(request)
    }
}

async fn serve(
    listener: TcpListener,
    secure: Option<crate::tls::TlsListener>,
    routers: Routers,
    shutdown: impl Future<Output = ()>,
) -> Result<(), ServerError> {
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5))
        .keep_alive(false);
    let graceful = GracefulShutdown::new();
    let mut connections = JoinSet::new();
    let mut secure_connections = JoinSet::new();
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        tokio::select! {
            biased;
            () = &mut shutdown => break,
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result {
                    eprintln!("Connection task failed: {error}");
                }
            }
            Some(result) = secure_connections.join_next(), if !secure_connections.is_empty() => {
                if let Err(error) = result {
                    eprintln!("HTTPS connection task failed: {error}");
                }
            }
            connection = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                let (stream, peer) = connection.map_err(ServerError::Accept)?;
                let service = ClientService::new(&routers.plain, peer.ip().to_canonical());
                let connection = http.serve_connection(TokioIo::new(stream), service);
                let connection = graceful.watch(connection);
                connections.spawn(async move {
                    let _ = connection.await;
                });
            }
            handshake = async {
                match &secure {
                    Some(secure) => secure.accept().await,
                    None => std::future::pending().await,
                }
            }, if secure_connections.len() < MAX_SECURE_CONNECTIONS => {
                let router = routers.secure.clone();
                let http = http.clone();
                let watcher = graceful.watcher();
                secure_connections.spawn(async move {
                    // The client is the TCP peer on the public port and the
                    // PROXY protocol source on the relay.
                    if let Some((stream, client)) = handshake.complete().await {
                        let service = ClientService::new(&router, client);
                        let connection = http.serve_connection(TokioIo::new(stream), service);
                        let _ = watcher.watch(connection).await;
                    }
                });
            }
        }
    }

    drop(listener);
    drop(secure);
    if timeout(Duration::from_secs(10), graceful.shutdown())
        .await
        .is_err()
    {
        eprintln!("Connection shutdown timed out");
        connections.abort_all();
        secure_connections.abort_all();
    }
    while connections.join_next().await.is_some() {}
    while secure_connections.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tls::{CertificateStatus, start_with_relay};
    use std::num::NonZeroU16;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn plain_connections_carry_the_peer_address() {
        let plain = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = plain.local_addr().unwrap();
        let router = axum::Router::new().route(
            "/client",
            axum::routing::get(
                |axum::Extension(ClientAddress(client)): axum::Extension<ClientAddress>| async move {
                    client.to_string()
                },
            ),
        );
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let routers = Routers {
            plain: router.clone(),
            secure: router,
        };
        let server = tokio::spawn(serve(plain, None, routers, async {
            let _ = stopped.await;
        }));

        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client
            .write_all(b"GET /client HTTP/1.1\r\nHost: k1ss\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let _ = stop.send(());
        server.await.unwrap().unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("127.0.0.1"), "{response}");
    }

    #[tokio::test]
    async fn both_routers_share_the_attempt_limit() {
        use axum::{
            body::Body,
            http::{StatusCode, header},
        };

        let directory = tempfile::tempdir().unwrap();
        let database = crate::database::open(&directory.path().join("k1ss.db"))
            .await
            .unwrap();
        let store = crate::repositories::Store::new(directory.path().join("repositories"));
        let routers = Routers::new(&database, store, false);
        let client = axum::Extension(ClientAddress("198.51.100.30".parse().unwrap()));
        let plain = routers.plain.layer(client);
        let secure = routers.secure.layer(client);
        let sign_in = |router: &axum::Router| {
            let router = router.clone();
            async move {
                crate::http::testing::oneshot_while_busy(&router, || {
                    Ok(axum::http::Request::post("/api/auth/sign-in/email")
                        .header(header::HOST, "k1ss.example.test")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            r#"{"email":"nobody@example.test","password":"wrong password 123"}"#,
                        ))?)
                })
                .await
            }
        };
        for _ in 0..10 {
            let status = sign_in(&plain).await.unwrap().status();
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let response = sign_in(&secure).await.unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        database.close().await.unwrap();
    }

    #[tokio::test]
    async fn idle_https_sockets_never_starve_the_plain_listener() {
        let plain = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plain_address = plain.local_addr().unwrap();
        let secure_port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let cache = tempfile::tempdir().unwrap();
        let config = crate::config::TlsConfig {
            domain: "k1ss.example.com".to_owned(),
            port: NonZeroU16::new(secure_port).unwrap(),
            acme_directory: "https://127.0.0.1:9/directory".to_owned(),
            acme_contact: None,
            acme_root_certificate: None,
        };
        let secure = start_with_relay(
            &config,
            &cache.path().join("acme"),
            CertificateStatus::default(),
            None,
        )
        .await
        .unwrap();
        let router = axum::Router::new().route("/ping", axum::routing::get(|| async { "pong" }));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let routers = Routers {
            plain: router.clone(),
            secure: router,
        };
        let server = tokio::spawn(serve(plain, Some(secure), routers, async {
            let _ = stopped.await;
        }));

        let mut idle = Vec::new();
        for _ in 0..200 {
            idle.push(
                tokio::net::TcpStream::connect(("127.0.0.1", secure_port))
                    .await
                    .unwrap(),
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;

        let response = timeout(Duration::from_secs(2), async {
            let mut client = tokio::net::TcpStream::connect(plain_address).await.unwrap();
            client
                .write_all(b"GET /ping HTTP/1.1\r\nHost: k1ss\r\n\r\n")
                .await
                .unwrap();
            let mut response = Vec::new();
            client.read_to_end(&mut response).await.unwrap();
            String::from_utf8(response).unwrap()
        })
        .await;

        drop(idle);
        let _ = stop.send(());
        server.await.unwrap().unwrap();
        let response = response.expect("the plain listener was starved by idle HTTPS sockets");
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("pong"), "{response}");
    }
}
