use rustls_acme::{
    AcmeConfig, AcmeState, CertCache, EventError, EventOk, caches::DirCache, is_tls_alpn_challenge,
};
use serde::Serialize;
use std::{
    fs::{self, DirBuilder},
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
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
/// Port 5479 already serves the cluster Agents on the same address.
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
    challenge: Arc<ServerConfig>,
    default: Arc<ServerConfig>,
    events: JoinHandle<()>,
}

pub(crate) struct Handshake {
    stream: TcpStream,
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
    pub(crate) async fn accept(&self) -> (Handshake, SocketAddr) {
        loop {
            let accepted = tokio::select! {
                accepted = self.listener.accept() => accepted,
                accepted = async {
                    match &self.relay {
                        Some(relay) => relay.accept().await,
                        None => std::future::pending().await,
                    }
                } => accepted,
            };
            match accepted {
                Ok((stream, address)) => {
                    let handshake = Handshake {
                        stream,
                        challenge: self.challenge.clone(),
                        default: self.default.clone(),
                    };
                    return (handshake, address);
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
    pub(crate) async fn complete(self) -> Option<TlsStream<TcpStream>> {
        timeout(HANDSHAKE_TIMEOUT, self.negotiate())
            .await
            .ok()
            .flatten()
    }

    async fn negotiate(self) -> Option<TlsStream<TcpStream>> {
        let start = LazyConfigAcceptor::new(Acceptor::default(), self.stream)
            .await
            .ok()?;
        if is_tls_alpn_challenge(&start.client_hello()) {
            let mut stream = start.into_stream(self.challenge).await.ok()?;
            let _ = stream.shutdown().await;
            return None;
        }
        start.into_stream(self.default).await.ok()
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
        let (handshake, _) = listener.accept().await;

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
        let (handshake, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .expect("the relay connection is accepted");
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
        for target in [SocketAddr::from(([127, 0, 0, 1], port)), relay] {
            let client = tokio::net::TcpStream::connect(target).await.unwrap();
            let (_, peer) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .expect("the connection is accepted");
            // The public listener is dual stack: IPv4 peers arrive mapped.
            let local = client.local_addr().unwrap();
            assert_eq!(peer.ip().to_canonical(), local.ip());
            assert_eq!(peer.port(), local.port());
        }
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
