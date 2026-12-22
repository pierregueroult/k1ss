//! The HTTPS probe of the active routes, run by the controller after the DNS
//! checks: a route is reachable when its hostname, resolved by the
//! configured resolver, answers a `HEAD` of its path over TLS with a
//! certificate valid for the name, trusted by the public roots or by
//! `[exposure] acme_root_certificate`.
//!
//! The first IPv4 address is tried, an IPv6 one only without IPv4: K3s
//! `hostPort` is not mapped for IPv6, so an AAAA record must not point at a
//! gateway for now.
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

use super::dns::Lookup;

/// A probe gives up after this delay, the lookup included.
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
            .with_context(|| format!("Cannot connect to {address}"))?;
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

/// Resolves `hostname`, then probes its first IPv4 address, or IPv6 when it
/// has none, within [`TIMEOUT`].
pub(crate) async fn reach(
    resolver: &impl Lookup,
    prober: &impl Prober,
    hostname: &str,
    path: &str,
) -> Result<()> {
    tokio::time::timeout(TIMEOUT, async {
        let found = resolver.lookup(hostname).await?;
        let address = found
            .ipv4
            .first()
            .map(|ip| IpAddr::V4(*ip))
            .or_else(|| found.ipv6.first().map(|ip| IpAddr::V6(*ip)))
            .with_context(|| format!("No address found for {hostname}"))?;
        prober.probe(address, hostname, path).await
    })
    .await
    .with_context(|| format!("No answer within {} seconds", TIMEOUT.as_secs()))?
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

    #[test]
    fn an_unreadable_root_is_an_error() {
        assert!(Https::new(Some(Path::new("/nonexistent/k1ss-root.pem"))).is_err());
        assert!(Https::new(None).is_ok());
    }
}
