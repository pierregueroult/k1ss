//! The HTTPS probe of the active routes, run by the controller after the DNS
//! checks and right after a deployment serves a route: a route is reachable
//! when a public entry of its cluster answers a `HEAD` of its path over TLS,
//! with the hostname as SNI and `Host`, with a certificate valid for the name,
//! trusted by the public roots or by `[exposure] acme_root_certificate`.
//!
//! The probe connects to the public entry the DNS check compared the name
//! with, never to what the name resolves to at probe time, so that a DNS
//! change cannot aim it at another address. The first IPv4 entry is asked,
//! an IPv6 one only without IPv4: K3s `hostPort` is not mapped for IPv6, so an
//! AAAA record must not point at a gateway for now.
//!
//! Roots: <https://docs.rs/webpki-roots/1.0.12/webpki_roots/>; client:
//! <https://docs.rs/tokio-rustls/0.26.6/tokio_rustls/struct.TlsConnector.html>.

use std::{net::IpAddr, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    },
};

use super::dns::Addresses;

/// A probe gives up after this delay.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);

/// Asks a route over HTTPS, replaced in tests.
pub(crate) trait Prober {
    fn probe(
        &self,
        address: IpAddr,
        hostname: &str,
        path: &str,
    ) -> impl Future<Output = Result<()>> + Send;
}

#[derive(Clone)]
pub(crate) struct Https {
    config: Arc<ClientConfig>,
    port: u16,
}

impl Https {
    /// Trusts the public roots and the certificates of `root`, when given.
    pub(crate) fn new(root: Option<&Path>) -> Result<Self> {
        let mut roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if let Some(path) = root {
            for certificate in CertificateDer::pem_file_iter(path)
                .with_context(|| format!("Failed to read {}", path.display()))?
            {
                roots.add(
                    certificate.with_context(|| format!("Invalid PEM in {}", path.display()))?,
                )?;
            }
        }
        let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            config: Arc::new(config),
            port: 443,
        })
    }
}

impl Prober for Https {
    async fn probe(&self, address: IpAddr, hostname: &str, path: &str) -> Result<()> {
        let stream = TcpStream::connect((address, self.port))
            .await
            .map_err(|_| anyhow::anyhow!("Cannot connect to the public entry"))?;
        let name = ServerName::try_from(hostname.to_owned())?;
        let mut tls = TlsConnector::from(self.config.clone())
            .connect(name, stream)
            .await
            .context("TLS handshake failed")?;
        tls.write_all(
            format!(
                "HEAD {path} HTTP/1.1\r\nHost: {hostname}\r\nUser-Agent: k1ss-probe\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
        let mut line = [0_u8; 12];
        let mut read = 0;
        while read < line.len() {
            let count = tls.read(&mut line[read..]).await?;
            if count == 0 {
                bail!("The connection closed without an HTTP response");
            }
            read += count;
        }
        // `HTTP/1.1 200`: any status proves that the route answers.
        ensure!(
            line.starts_with(b"HTTP/1.") && line[9..12].iter().all(u8::is_ascii_digit),
            "The answer is not an HTTP response"
        );
        Ok(())
    }
}

/// The public entry a route is asked on: the first IPv4 one, or the first
/// IPv6 one without IPv4.
pub(crate) fn entry(entries: &Addresses) -> Option<IpAddr> {
    entries
        .ipv4
        .first()
        .map(|ip| IpAddr::V4(*ip))
        .or_else(|| entries.ipv6.first().map(|ip| IpAddr::V6(*ip)))
}

/// Probes `hostname` on a public entry of its cluster within [`TIMEOUT`].
pub(crate) async fn reach(
    entries: &Addresses,
    prober: &impl Prober,
    hostname: &str,
    path: &str,
) -> Result<()> {
    reach_within(TIMEOUT, entries, prober, hostname, path).await
}

async fn reach_within(
    limit: Duration,
    entries: &Addresses,
    prober: &impl Prober,
    hostname: &str,
    path: &str,
) -> Result<()> {
    let address = entry(entries).context("This cluster has no public entry")?;
    tokio::time::timeout(limit, prober.probe(address, hostname, path))
        .await
        .map_err(|_| anyhow::anyhow!("No answer within {} seconds", limit.as_secs()))?
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    use tokio::net::TcpListener;
    use tokio_rustls::{
        TlsAcceptor,
        rustls::{ServerConfig, pki_types::PrivateKeyDer},
    };

    use super::*;

    const HOST: &str = "reservations.hotel-vaulnaire.test";

    /// A CA in a PEM file and a server whose certificate it signed for
    /// `HOST`, answering `response` to the first request.
    async fn server(response: &'static [u8]) -> Result<(tempfile::NamedTempFile, u16)> {
        let ca_key = KeyPair::generate()?;
        let mut ca_params = CertificateParams::new(Vec::new())?;
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key)?;
        let key = KeyPair::generate()?;
        let leaf = CertificateParams::new(vec![HOST.to_owned()])?.signed_by(&key, &ca, &ca_key)?;
        let mut root = tempfile::NamedTempFile::new()?;
        root.write_all(ca.pem().as_bytes())?;

        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::try_from(key.serialize_der()).map_err(anyhow::Error::msg)?,
            )?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                if let Ok(mut tls) = acceptor.accept(socket).await {
                    let mut request = [0_u8; 512];
                    let _ = tls.read(&mut request).await;
                    let _ = tls.write_all(response).await;
                    let _ = tls.shutdown().await;
                }
            }
        });
        Ok((root, port))
    }

    fn prober(root: Option<&Path>, port: u16) -> Result<Https> {
        Ok(Https {
            port,
            ..Https::new(root)?
        })
    }

    #[tokio::test]
    async fn a_route_with_a_trusted_certificate_is_reachable() -> Result<()> {
        let (root, port) = server(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n").await?;
        let local = IpAddr::from([127, 0, 0, 1]);
        prober(Some(root.path()), port)?
            .probe(local, HOST, "/booking")
            .await?;

        let untrusted = prober(None, port)?.probe(local, HOST, "/").await;
        assert!(
            format!("{:#}", untrusted.expect_err("untrusted")).contains("TLS handshake failed")
        );
        let wrong_name = prober(Some(root.path()), port)?
            .probe(local, "www.hotel-vaulnaire.test", "/")
            .await;
        assert!(wrong_name.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn an_answer_that_is_not_http_is_unreachable() -> Result<()> {
        let (root, port) = server(b"SSH-2.0-OpenSSH_9.9\r\n").await?;
        let error = prober(Some(root.path()), port)?
            .probe(IpAddr::from([127, 0, 0, 1]), HOST, "/")
            .await
            .expect_err("not HTTP");
        assert_eq!(error.to_string(), "The answer is not an HTTP response");
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_connection_does_not_name_the_address() -> Result<()> {
        // A port that was just free: nothing listens on it.
        let port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
        let error = prober(None, port)?
            .probe(IpAddr::from([127, 0, 0, 1]), HOST, "/")
            .await
            .expect_err("closed");
        assert_eq!(format!("{error:#}"), "Cannot connect to the public entry");
        Ok(())
    }

    /// Never answers.
    struct Silent;

    impl Prober for Silent {
        async fn probe(&self, _: IpAddr, _: &str, _: &str) -> Result<()> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn reach_asks_the_first_ipv4_entry_and_says_when_it_gives_up() -> Result<()> {
        let entries = Addresses {
            ipv4: ["203.0.113.11".parse()?, "203.0.113.10".parse()?].into(),
            ipv6: ["2001:db8::1".parse()?].into(),
        };
        assert_eq!(entry(&entries), Some("203.0.113.10".parse()?));
        let only_ipv6 = Addresses {
            ipv6: entries.ipv6.clone(),
            ..Addresses::default()
        };
        assert_eq!(entry(&only_ipv6), Some("2001:db8::1".parse()?));
        let error = reach_within(Duration::from_millis(10), &entries, &Silent, HOST, "/")
            .await
            .expect_err("silent");
        assert_eq!(format!("{error:#}"), "No answer within 0 seconds");
        let error = reach(&Addresses::default(), &Silent, HOST, "/")
            .await
            .expect_err("no entry");
        assert_eq!(format!("{error:#}"), "This cluster has no public entry");
        Ok(())
    }

    #[test]
    fn an_unreadable_root_is_an_error() {
        assert!(Https::new(Some(Path::new("/nonexistent/k1ss-root.pem"))).is_err());
        assert!(Https::new(None).is_ok());
    }
}
