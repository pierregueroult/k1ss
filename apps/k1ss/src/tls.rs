use rustls_acme::{
    AcmeConfig, AcmeState, CertCache, EventError, EventOk, caches::DirCache, is_tls_alpn_challenge,
};
use serde::Serialize;
use std::{
    fs::{self, DirBuilder},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_rustls::{
    LazyConfigAcceptor,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, pem::PemObject},
        server::Acceptor,
    },
    server::TlsStream,
};

use crate::config::TlsConfig;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(100);
const LISTEN_BACKLOG: i32 = 1024;
/// The relay listener on the WireGuard address: Traefik passes the
/// controller's TLS connections through to it when the controller machine is
/// a public entry. Bound by address only, without `SO_BINDTODEVICE`, so that
/// pods on the controller machine reach it through the host's local route.
/// Port 5479 already serves the cluster Agents on the same address. Every
/// relayed connection starts with a PROXY protocol v2 header from a trusted
/// peer ([`crate::proxy_protocol`]), the public port never reads one.
pub(crate) const RELAY: SocketAddr = SocketAddr::new(
    std::net::IpAddr::V4(crate::network::CONTROLLER_ADDRESS),
    5480,
);

#[derive(Clone, Default, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum CertificateState {
    #[default]
    Disabled,
    Pending,
    Ready {
        expires_at: i64,
    },
    Failed {
        message: String,
    },
}

impl CertificateState {
    fn failed(message: &str) -> Self {
        Self::Failed {
            message: message.to_owned(),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct CertificateStatus(Arc<RwLock<CertificateState>>);

impl CertificateStatus {
    pub(crate) fn get(&self) -> CertificateState {
        let state = self
            .0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match state {
            CertificateState::Ready { expires_at } if expires_at <= now() => {
                CertificateState::failed("Certificate expired")
            }
            state => state,
        }
    }

    pub(crate) fn set(&self, state: CertificateState) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = state;
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

#[derive(Debug, Error)]
enum StartError {
    #[error("Failed to prepare the ACME cache {}: {error}", path.display())]
    Cache { path: PathBuf, error: io::Error },
    #[error("Failed to read the ACME root certificate {}: {error}", path.display())]
    RootCertificate {
        path: PathBuf,
        error: tokio_rustls::rustls::pki_types::pem::Error,
    },
    #[error("Failed to trust the ACME root certificate {}: {error}", path.display())]
    Trust {
        path: PathBuf,
        error: tokio_rustls::rustls::Error,
    },
    #[error("Failed to bind the HTTPS port {port}: {error}")]
    Bind { port: u16, error: io::Error },
}

impl StartError {
    fn public_message(&self) -> &'static str {
        match self {
            Self::Cache { .. } => "Certificate cache unavailable",
            Self::RootCertificate { .. } | Self::Trust { .. } => "ACME root certificate unusable",
            Self::Bind { .. } => "HTTPS port unavailable",
        }
    }
}

pub(crate) struct TlsListener {
    listener: TcpListener,
    /// Absent when the relay address cannot be bound, without WireGuard.
    relay: Option<TcpListener>,
    /// The peers the relay takes a PROXY protocol header from.
    trusted: fn(IpAddr) -> bool,
    challenge: Arc<ServerConfig>,
    default: Arc<ServerConfig>,
    events: JoinHandle<()>,
}

pub(crate) struct Handshake {
    stream: TcpStream,
    /// The TCP peer, IPv4 peers of the dual stack port unmapped.
    peer: IpAddr,
    /// Whether the connection came through the relay, which requires a
    /// PROXY protocol header from a trusted peer.
    relay: bool,
    trusted: fn(IpAddr) -> bool,
    challenge: Arc<ServerConfig>,
    default: Arc<ServerConfig>,
}

pub(crate) async fn start(
    config: &TlsConfig,
    cache_dir: &Path,
    status: CertificateStatus,
) -> Option<TlsListener> {
    start_with_relay(config, cache_dir, status, Some(RELAY)).await
}

/// [`start`] with another relay address, or none.
pub(crate) async fn start_with_relay(
    config: &TlsConfig,
    cache_dir: &Path,
    status: CertificateStatus,
    relay: Option<SocketAddr>,
) -> Option<TlsListener> {
    match listen(config, cache_dir, &status, relay) {
        Ok(listener) => Some(listener),
        Err(error) => {
            eprintln!("HTTPS is unavailable: {error}");
            status.set(CertificateState::failed(error.public_message()));
            None
        }
    }
}

fn listen(
    config: &TlsConfig,
    cache_dir: &Path,
    status: &CertificateStatus,
    relay: Option<SocketAddr>,
) -> Result<TlsListener, StartError> {
    prepare_cache(cache_dir).map_err(|error| StartError::Cache {
        path: cache_dir.to_owned(),
        error,
    })?;
    let mut acme = AcmeConfig::new([config.domain.as_str()])
        .directory(&config.acme_directory)
        .cache(DirCache::new(cache_dir.to_owned()));
    if let Some(contact) = &config.acme_contact {
        acme = acme.contact_push(contact);
    }
    if let Some(path) = &config.acme_root_certificate {
        acme = acme.client_tls_config(acme_client(path)?);
    }
    let port = config.port.get();
    let listener = bind(port).map_err(|error| StartError::Bind { port, error })?;
    let relay = relay.and_then(|relay| match bind_to(relay) {
        Ok(listener) => Some(listener),
        Err(error) => {
            eprintln!("HTTPS relay {relay} is unavailable: {error}");
            None
        }
    });

    let state = acme.state();
    let challenge = state.challenge_rustls_config();
    let mut default = Arc::unwrap_or_clone(state.default_rustls_config());
    default.alpn_protocols = vec![b"http/1.1".to_vec()];
    status.set(CertificateState::Pending);
    let events = tokio::spawn(watch(
        state,
        DirCache::new(cache_dir.to_owned()),
        vec![config.domain.clone()],
        config.acme_directory.clone(),
        status.clone(),
    ));
    Ok(TlsListener {
        listener,
        relay,
        trusted: crate::proxy_protocol::trusted_proxy,
        challenge,
        default: Arc::new(default),
        events,
    })
}

fn prepare_cache(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

fn acme_client(path: &Path) -> Result<Arc<ClientConfig>, StartError> {
    let read_error = |error| StartError::RootCertificate {
        path: path.to_owned(),
        error,
    };
    let trust_error = |error| StartError::Trust {
        path: path.to_owned(),
        error,
    };
    let mut roots = RootCertStore::empty();
    for certificate in CertificateDer::pem_file_iter(path).map_err(read_error)? {
        roots
            .add(certificate.map_err(read_error)?)
            .map_err(trust_error)?;
    }
    if roots.is_empty() {
        return Err(read_error(
            tokio_rustls::rustls::pki_types::pem::Error::NoItemsFound,
        ));
    }
    let client = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(trust_error)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(client))
}

fn bind(port: u16) -> io::Result<TcpListener> {
    match bind_to(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
        Ok(listener) => Ok(listener),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
            ) =>
        {
            Err(error)
        }
        Err(_) => bind_to(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))),
    }
}

fn bind_to(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(address),
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )?;
    if address.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    socket.listen(LISTEN_BACKLOG)?;
    TcpListener::from_std(socket.into())
}

async fn watch(
    mut state: AcmeState<io::Error>,
    cache: DirCache<PathBuf>,
    domains: Vec<String>,
    directory: String,
    status: CertificateStatus,
) {
    use futures_util::StreamExt;

    while let Some(event) = state.next().await {
        match event {
            Ok(EventOk::DeployedCachedCert | EventOk::CertCacheStore) => {
                let state = match cache.load_cert(&domains, &directory).await {
                    Ok(Some(pem)) => match certificate_expiry(&pem) {
                        Some(expires_at) => CertificateState::Ready { expires_at },
                        None => {
                            eprintln!("ACME certificate: the cached certificate is unreadable");
                            CertificateState::failed("Certificate cache unavailable")
                        }
                    },
                    Ok(None) => {
                        eprintln!("ACME certificate: missing from the cache after deployment");
                        CertificateState::failed("Certificate cache unavailable")
                    }
                    Err(error) => {
                        eprintln!("ACME certificate: failed to read the cache: {error}");
                        CertificateState::failed("Certificate cache unavailable")
                    }
                };
                status.set(state);
            }
            Ok(EventOk::DeployedNewCert | EventOk::AccountCacheStore) => {}
            Err(error) => {
                eprintln!("ACME certificate: {error}");
                if !matches!(status.get(), CertificateState::Ready { .. }) {
                    status.set(CertificateState::failed(public_event_message(&error)));
                }
            }
        }
    }
}

fn public_event_message(error: &EventError<io::Error, io::Error>) -> &'static str {
    match error {
        EventError::Order(_) | EventError::NewCertParse(_) => "Certificate request failed",
        EventError::CertCacheLoad(_)
        | EventError::AccountCacheLoad(_)
        | EventError::CertCacheStore(_)
        | EventError::AccountCacheStore(_)
        | EventError::CachedCertParse(_) => "Certificate cache unavailable",
    }
}

impl TlsListener {
    /// The next connection of the public listener or of the relay, both
    /// served by the same acceptor.
    pub(crate) async fn accept(&self) -> Handshake {
        loop {
            let (accepted, relay) = tokio::select! {
                accepted = self.listener.accept() => (accepted, false),
                accepted = async {
                    match &self.relay {
                        Some(relay) => relay.accept().await,
                        None => std::future::pending().await,
                    }
                } => (accepted, true),
            };
            match accepted {
                Ok((stream, address)) => {
                    return Handshake {
                        stream,
                        peer: address.ip().to_canonical(),
                        relay,
                        trusted: self.trusted,
                        challenge: self.challenge.clone(),
                        default: self.default.clone(),
                    };
                }
                Err(error) => {
                    eprintln!("Failed to accept an HTTPS connection: {error}");
                    sleep(ACCEPT_ERROR_PAUSE).await;
                }
            }
        }
    }
}

impl Drop for TlsListener {
    fn drop(&mut self) {
        self.events.abort();
    }
}

impl Handshake {
    /// The TLS stream and the client address, within `HANDSHAKE_TIMEOUT`:
    /// the TCP peer on the public port, the PROXY protocol source on the
    /// relay. `None` closes the connection.
    pub(crate) async fn complete(self) -> Option<(TlsStream<TcpStream>, IpAddr)> {
        timeout(HANDSHAKE_TIMEOUT, self.negotiate())
            .await
            .ok()
            .flatten()
    }

    async fn negotiate(mut self) -> Option<(TlsStream<TcpStream>, IpAddr)> {
        let client = if self.relay {
            self.relayed_client().await?
        } else {
            self.peer
        };
        let start = LazyConfigAcceptor::new(Acceptor::default(), self.stream)
            .await
            .ok()?;
        if is_tls_alpn_challenge(&start.client_hello()) {
            let mut stream = start.into_stream(self.challenge).await.ok()?;
            let _ = stream.shutdown().await;
            return None;
        }
        let stream = start.into_stream(self.default).await.ok()?;
        Some((stream, client))
    }

    /// The client of a relayed connection: the relay requires a PROXY
    /// protocol header and takes it only from a trusted peer, with a source
    /// a proxy may claim. A `LOCAL` header is a connection of the proxy
    /// itself.
    async fn relayed_client(&mut self) -> Option<IpAddr> {
        if !(self.trusted)(self.peer) {
            return None;
        }
        match crate::proxy_protocol::read_v2(&mut self.stream).await {
            Ok(Some(source)) if crate::proxy_protocol::claimable(source.ip()) => {
                Some(source.ip().to_canonical())
            }
            Ok(Some(_)) | Err(_) => None,
            Ok(None) => Some(self.peer),
        }
    }
}

fn certificate_expiry(pem: &[u8]) -> Option<i64> {
    let certificate = CertificateDer::pem_slice_iter(pem).next()?.ok()?;
    let (_, certificate) = x509_parser::parse_x509_certificate(&certificate).ok()?;
    Some(certificate.validity().not_after.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{num::NonZeroU16, os::unix::fs::PermissionsExt, time::Duration};
    use tokio::io::AsyncWriteExt;

    const V3_CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----
MIIBbTCCARSgAwIBAgIBATAKBggqhkjOPQQDAjAbMRkwFwYDVQQDDBBrMXNzLmV4
YW1wbGUuY29tMB4XDTI2MDEwMTAwMDAwMFoXDTI3MDEwMTAwMDAwMFowGzEZMBcG
A1UEAwwQazFzcy5leGFtcGxlLmNvbTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IA
BE6k83+kW7854Z3vcquLmu5Cawhuc4C6XDeJhiPsO0TVJ63Wx+Mo9hVVBUkV6tNO
8KUcCy8qdsF03zfM+nmeHFWjSTBHMAkGA1UdEwQCMAAwGwYDVR0RBBQwEoIQazFz
cy5leGFtcGxlLmNvbTAdBgNVHQ4EFgQUIGhx4zWMb4dUz4tVqEnxLgDLmsIwCgYI
KoZIzj0EAwIDRwAwRAIgdUkttGbILnhZZ+wNIS7boswQlv8A0CbBSXkmogFAA6IC
IHDMnZnTfADLn6AF+bJytm4S5nzGTWd2wEN6u/xWt/vx
-----END CERTIFICATE-----
";

    const V1_GENERALIZED_TIME_CERTIFICATE: &str = "-----BEGIN CERTIFICATE-----
MIIBIDCBxgIBAjAKBggqhkjOPQQDAjAbMRkwFwYDVQQDDBBrMXNzLmV4YW1wbGUu
Y29tMCAXDTI2MDEwMTAwMDAwMFoYDzIwNTEwMTAxMDAwMDAwWjAbMRkwFwYDVQQD
DBBrMXNzLmV4YW1wbGUuY29tMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEuPZ/
rPvme2NDMFk4AwK464ypnzSLwAzxNjDvOARYQSAGQVbKM3woAbwaAXCX5PuOHgIF
V7GtCpBLbNJF5RTcbDAKBggqhkjOPQQDAgNJADBGAiEAsMf+yzsJBESbh+LTUxPh
bi4MRQsIeKjU0xRDdrugOKACIQCFRqGrcHA4fvkp/Mm9RNHd0+3mlMEd/Vq43z4+
g8x/iQ==
-----END CERTIFICATE-----
";

    fn config(port: u16, directory: &str) -> TlsConfig {
        TlsConfig {
            domain: "k1ss.example.com".to_owned(),
            port: NonZeroU16::new(port).unwrap(),
            acme_directory: directory.to_owned(),
            acme_contact: None,
            acme_root_certificate: None,
        }
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[tokio::test]
    async fn start_reports_failed_when_the_port_is_taken() {
        let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = taken.local_addr().unwrap().port();
        let cache = tempfile::tempdir().unwrap();
        let status = CertificateStatus::default();

        let listener = start_with_relay(
            &config(port, "https://127.0.0.1:9/directory"),
            &cache.path().join("acme"),
            status.clone(),
            None,
        )
        .await;

        assert!(listener.is_none());
        assert!(
            matches!(status.get(), CertificateState::Failed { message } if message == "HTTPS port unavailable")
        );
    }

    #[tokio::test]
    async fn start_reports_failed_when_the_root_certificate_is_missing() {
        let cache = tempfile::tempdir().unwrap();
        let status = CertificateStatus::default();
        let mut config = config(free_port(), "https://127.0.0.1:9/directory");
        config.acme_root_certificate = Some(cache.path().join("missing.pem"));

        assert!(
            start_with_relay(&config, &cache.path().join("acme"), status.clone(), None)
                .await
                .is_none()
        );
        assert!(
            matches!(status.get(), CertificateState::Failed { message } if message == "ACME root certificate unusable")
        );
    }

    #[tokio::test]
    async fn start_uses_the_given_cache_directory() {
        let parent = tempfile::tempdir().unwrap();
        let cache = parent.path().join("acme");
        let status = CertificateStatus::default();

        let listener = start_with_relay(
            &config(free_port(), "https://127.0.0.1:9/directory"),
            &cache,
            status.clone(),
            None,
        )
        .await;

        assert!(listener.is_some());
        let mode = std::fs::metadata(&cache).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let account = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let stored = std::fs::read_dir(&cache).unwrap().any(|entry| {
                    entry
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("cached_account_")
                });
                if stored {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            account.is_ok(),
            "the ACME account was not cached in {cache:?}"
        );
    }

    #[tokio::test]
    async fn plain_text_clients_never_reach_the_router() {
        let cache = tempfile::tempdir().unwrap();
        let port = free_port();
        let listener = start_with_relay(
            &config(port, "https://127.0.0.1:9/directory"),
            &cache.path().join("acme"),
            CertificateStatus::default(),
            None,
        )
        .await
        .unwrap();

        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        client.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        let handshake = listener.accept().await;

        assert!(handshake.complete().await.is_none());
    }

    #[tokio::test]
    async fn the_relay_serves_the_same_acceptor() {
        let cache = tempfile::tempdir().unwrap();
        let relay = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let listener = start_with_relay(
            &config(free_port(), "https://127.0.0.1:9/directory"),
            &cache.path().join("acme"),
            CertificateStatus::default(),
            Some(relay),
        )
        .await
        .unwrap();
        assert!(listener.relay.is_some());

        let mut client = tokio::net::TcpStream::connect(relay).await.unwrap();
        client.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        let handshake = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("the relay connection is accepted");
        assert!(handshake.relay);
        assert!(handshake.complete().await.is_none());
    }

    #[tokio::test]
    async fn accept_reports_the_peer_of_both_listeners() {
        let cache = tempfile::tempdir().unwrap();
        let port = free_port();
        let relay = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let listener = start_with_relay(
            &config(port, "https://127.0.0.1:9/directory"),
            &cache.path().join("acme"),
            CertificateStatus::default(),
            Some(relay),
        )
        .await
        .unwrap();
        for (target, through_relay) in [
            (SocketAddr::from(([127, 0, 0, 1], port)), false),
            (relay, true),
        ] {
            let _client = tokio::net::TcpStream::connect(target).await.unwrap();
            let handshake = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .expect("the connection is accepted");
            // The public listener is dual stack: IPv4 peers arrive mapped,
            // and are unmapped on accept.
            assert_eq!(handshake.peer, IpAddr::from([127, 0, 0, 1]));
            assert_eq!(handshake.relay, through_relay);
        }
    }

    /// A server configuration with a certificate for `k1ss.example.com`, and
    /// a client configuration that trusts it.
    fn certificates() -> (Arc<ServerConfig>, Arc<ClientConfig>) {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
        use tokio_rustls::rustls::pki_types::PrivateKeyDer;

        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["k1ss.example.com".to_owned()])
            .unwrap()
            .signed_by(&key, &ca, &ca_key)
            .unwrap();
        let provider = Arc::new(aws_lc_rs::default_provider());
        let server = ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
            )
            .unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let client = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        (Arc::new(server), Arc::new(client))
    }

    /// A listener whose relay is on loopback and whose default
    /// configuration serves a certificate the returned client trusts.
    async fn listener_with_relay() -> (
        TlsListener,
        u16,
        SocketAddr,
        Arc<ClientConfig>,
        tempfile::TempDir,
    ) {
        let cache = tempfile::tempdir().unwrap();
        let port = free_port();
        let relay = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut listener = start_with_relay(
            &config(port, "https://127.0.0.1:9/directory"),
            &cache.path().join("acme"),
            CertificateStatus::default(),
            Some(relay),
        )
        .await
        .unwrap();
        let (server, client) = certificates();
        listener.default = server;
        (listener, port, relay, client, cache)
    }

    /// Connects to `target`, sends `prelude`, then runs a TLS handshake and
    /// keeps the connection open until the task is awaited.
    fn connect(
        target: SocketAddr,
        prelude: Vec<u8>,
        client: Arc<ClientConfig>,
    ) -> JoinHandle<io::Result<tokio_rustls::client::TlsStream<TcpStream>>> {
        tokio::spawn(async move {
            let mut stream = TcpStream::connect(target).await?;
            stream.write_all(&prelude).await?;
            let name =
                tokio_rustls::rustls::pki_types::ServerName::try_from("k1ss.example.com").unwrap();
            tokio_rustls::TlsConnector::from(client)
                .connect(name, stream)
                .await
        })
    }

    async fn complete_next(listener: &TlsListener) -> Option<IpAddr> {
        let handshake = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("the connection is accepted");
        handshake.complete().await.map(|(_, client)| client)
    }

    /// A PROXY protocol v2 header for TCP over IPv4 from 198.51.100.20.
    fn proxy_header(command: u8) -> Vec<u8> {
        [
            &[
                0x0D, 0x0A, 0x0D, 0x0A, 0x00, 0x0D, 0x0A, 0x51, 0x55, 0x49, 0x54, 0x0A,
            ][..],
            &[command, 0x11, 0x00, 0x0C],
            &[198, 51, 100, 20],
            &[10, 77, 0, 1],
            &51234u16.to_be_bytes(),
            &5480u16.to_be_bytes(),
        ]
        .concat()
    }

    /// A PROXY protocol v2 `PROXY` header for TCP from `source` (IPv4 or
    /// IPv6 family after its own address type).
    fn proxy_header_from(source: IpAddr) -> Vec<u8> {
        let (family, block) = match source {
            IpAddr::V4(source) => (
                0x11,
                [
                    &source.octets()[..],
                    &[10, 77, 0, 1],
                    &[0xC8, 0x22, 0x15, 0x6C],
                ]
                .concat(),
            ),
            IpAddr::V6(source) => (
                0x21,
                [
                    &source.octets()[..],
                    &Ipv6Addr::LOCALHOST.octets(),
                    &[0xC8, 0x22, 0x15, 0x6C],
                ]
                .concat(),
            ),
        };
        let length = u16::try_from(block.len()).unwrap().to_be_bytes();
        [
            &[
                0x0D, 0x0A, 0x0D, 0x0A, 0x00, 0x0D, 0x0A, 0x51, 0x55, 0x49, 0x54, 0x0A,
            ][..],
            &[0x21, family],
            &length,
            &block,
        ]
        .concat()
    }

    #[tokio::test]
    async fn relay_refuses_sources_a_proxy_cannot_claim() {
        let (mut listener, _, relay, client, _cache) = listener_with_relay().await;
        listener.trusted = |_| true;

        for source in [
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "::",
            "10.77.0.5",
        ] {
            let connection = connect(
                relay,
                proxy_header_from(source.parse().unwrap()),
                client.clone(),
            );
            assert_eq!(complete_next(&listener).await, None, "{source}");
            assert!(connection.await.unwrap().is_err(), "{source}");
        }

        let lan = IpAddr::from([192, 168, 1, 20]);
        let connection = connect(relay, proxy_header_from(lan), client);
        assert_eq!(complete_next(&listener).await, Some(lan));
        assert!(connection.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn relay_closes_a_stalled_header_after_the_handshake_limit() {
        let (mut listener, _, relay, _, _cache) = listener_with_relay().await;
        listener.trusted = |_| true;

        let mut stalled = TcpStream::connect(relay).await.unwrap();
        stalled.write_all(&proxy_header(0x21)[..10]).await.unwrap();
        let handshake = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("the connection is accepted");
        let started = std::time::Instant::now();
        let completed = tokio::time::timeout(
            HANDSHAKE_TIMEOUT + Duration::from_secs(2),
            handshake.complete(),
        )
        .await
        .expect("the handshake limit closes the connection");
        assert!(completed.is_none());
        assert!(started.elapsed() >= HANDSHAKE_TIMEOUT - Duration::from_millis(100));
        drop(stalled);
    }

    #[tokio::test]
    async fn relay_reports_the_proxy_source() {
        let (mut listener, _, relay, client, _cache) = listener_with_relay().await;
        listener.trusted = |_| true;

        let connection = connect(relay, proxy_header(0x21), client);
        assert_eq!(
            complete_next(&listener).await,
            Some(IpAddr::from([198, 51, 100, 20]))
        );
        assert!(connection.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn relay_local_header_keeps_the_peer() {
        let (mut listener, _, relay, client, _cache) = listener_with_relay().await;
        listener.trusted = |_| true;

        let connection = connect(relay, proxy_header(0x20), client);
        assert_eq!(
            complete_next(&listener).await,
            Some(IpAddr::from([127, 0, 0, 1]))
        );
        assert!(connection.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn relay_without_header_is_closed() {
        let (mut listener, _, relay, client, _cache) = listener_with_relay().await;
        listener.trusted = |_| true;

        let connection = connect(relay, Vec::new(), client);
        assert_eq!(complete_next(&listener).await, None);
        assert!(connection.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn relay_header_from_untrusted_peer_is_closed() {
        // Loopback is not a trusted proxy.
        let (listener, _, relay, client, _cache) = listener_with_relay().await;

        let connection = connect(relay, proxy_header(0x21), client);
        assert_eq!(complete_next(&listener).await, None);
        assert!(connection.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn public_port_ignores_proxy_headers() {
        let (mut listener, port, _, client, _cache) = listener_with_relay().await;
        listener.trusted = |_| true;
        let public = SocketAddr::from(([127, 0, 0, 1], port));

        let connection = connect(public, proxy_header(0x21), client.clone());
        assert_eq!(complete_next(&listener).await, None);
        assert!(connection.await.unwrap().is_err());

        let connection = connect(public, Vec::new(), client);
        assert_eq!(
            complete_next(&listener).await,
            Some(IpAddr::from([127, 0, 0, 1]))
        );
        assert!(connection.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn https_starts_without_the_relay() {
        let cache = tempfile::tempdir().unwrap();
        let status = CertificateStatus::default();
        // TEST-NET-1 is never a local address: the bind fails.
        let listener = start_with_relay(
            &config(free_port(), "https://127.0.0.1:9/directory"),
            &cache.path().join("acme"),
            status.clone(),
            Some("192.0.2.1:5480".parse().unwrap()),
        )
        .await
        .unwrap();
        assert!(listener.relay.is_none());
        assert!(matches!(status.get(), CertificateState::Pending));
    }

    #[test]
    fn expired_certificates_are_reported_as_failed() {
        let status = CertificateStatus::default();
        status.set(CertificateState::Ready { expires_at: 1 });
        assert!(
            matches!(status.get(), CertificateState::Failed { message } if message == "Certificate expired")
        );
        status.set(CertificateState::Ready {
            expires_at: i64::MAX,
        });
        assert!(matches!(
            status.get(),
            CertificateState::Ready {
                expires_at: i64::MAX
            }
        ));
    }

    #[test]
    fn certificate_state_serializes_with_a_state_tag() {
        let json = |state| serde_json::to_value(state).unwrap();
        assert_eq!(
            json(CertificateState::Ready { expires_at: 1 }),
            serde_json::json!({"state": "ready", "expiresAt": 1})
        );
        assert_eq!(
            json(CertificateState::Failed {
                message: "boom".to_owned()
            }),
            serde_json::json!({"state": "failed", "message": "boom"})
        );
        assert_eq!(
            json(CertificateState::Disabled),
            serde_json::json!({"state": "disabled"})
        );
        assert_eq!(
            json(CertificateState::Pending),
            serde_json::json!({"state": "pending"})
        );
    }

    #[test]
    fn certificate_expiry_reads_the_leaf_not_after() {
        let cached = format!(
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n{V3_CERTIFICATE}{V1_GENERALIZED_TIME_CERTIFICATE}"
        );
        assert_eq!(certificate_expiry(cached.as_bytes()), Some(1_798_761_600));
        assert_eq!(
            certificate_expiry(V1_GENERALIZED_TIME_CERTIFICATE.as_bytes()),
            Some(2_556_144_000)
        );
        assert_eq!(certificate_expiry(b"not a certificate"), None);
        assert_eq!(
            certificate_expiry(b"-----BEGIN CERTIFICATE-----\nMAA=\n-----END CERTIFICATE-----\n"),
            None
        );
    }
}
