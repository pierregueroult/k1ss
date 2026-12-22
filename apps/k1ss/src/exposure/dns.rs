//! DNS checks of the domains and route hostnames, resolved by the controller
//! itself against the configured name server or the system resolver.
//! See https://docs.rs/hickory-resolver/0.26.4/hickory_resolver/

use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use anyhow::{Context, Result};
use hickory_resolver::{
    TokioResolver,
    config::{ConnectionConfig, NameServerConfig, ResolveHosts, ResolverConfig},
    lookup::Lookup as Answer,
    net::{NetError, runtime::TokioRuntimeProvider},
    proto::rr::RData,
};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Addresses {
    pub(crate) ipv4: BTreeSet<Ipv4Addr>,
    pub(crate) ipv6: BTreeSet<Ipv6Addr>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The name has A records, all of them public entries, and its AAAA
    /// records, if any, are public entries too.
    Verified,
    /// The name has no A record.
    Missing,
    /// The name points at addresses that are not public entries.
    Unexpected(Vec<IpAddr>),
    /// The cluster has no public entry to compare with.
    NoPublicEntry,
}

/// Compares what a name resolves to with the public addresses of the
/// cluster's gateway machines.
pub(crate) fn judge(found: &Addresses, expected: &Addresses) -> Verdict {
    if expected.ipv4.is_empty() && expected.ipv6.is_empty() {
        return Verdict::NoPublicEntry;
    }
    let unexpected: Vec<IpAddr> = found
        .ipv4
        .difference(&expected.ipv4)
        .map(|ip| IpAddr::V4(*ip))
        .chain(
            found
                .ipv6
                .difference(&expected.ipv6)
                .map(|ip| IpAddr::V6(*ip)),
        )
        .collect();
    if !unexpected.is_empty() {
        Verdict::Unexpected(unexpected)
    } else if found.ipv4.is_empty() {
        Verdict::Missing
    } else {
        Verdict::Verified
    }
}

/// Resolves a name to its A and AAAA records. A name that does not exist or
/// has no such record resolves to empty sets; a failure is an error.
pub(crate) trait Lookup {
    fn lookup(&self, name: &str) -> impl Future<Output = Result<Addresses>> + Send;
}

#[derive(Clone)]
pub(crate) struct Resolver {
    inner: TokioResolver,
}

impl Resolver {
    /// Uses `nameserver` over UDP and TCP, or the system configuration when
    /// absent. Answers are never cached and the hosts file is ignored, so a
    /// check on demand sees the DNS as it is; DNSSEC is not validated.
    pub(crate) fn new(nameserver: Option<SocketAddr>) -> Result<Self> {
        let mut builder = match nameserver {
            Some(address) => {
                // NameServerConfig has no port: each connection carries it.
                let connections = [ConnectionConfig::udp(), ConnectionConfig::tcp()]
                    .into_iter()
                    .map(|mut connection| {
                        connection.port = address.port();
                        connection
                    })
                    .collect();
                let server = NameServerConfig::new(address.ip(), true, connections);
                TokioResolver::builder_with_config(
                    ResolverConfig::from_name_servers(vec![server]),
                    TokioRuntimeProvider::default(),
                )
            }
            None => TokioResolver::builder_tokio()
                .context("Failed to read the system DNS configuration")?,
        };
        let options = builder.options_mut();
        options.timeout = TIMEOUT;
        options.cache_size = 0;
        options.use_hosts_file = ResolveHosts::Never;
        let inner = builder
            .build()
            .context("Failed to create the DNS resolver")?;
        Ok(Self { inner })
    }
}

impl Lookup for Resolver {
    async fn lookup(&self, name: &str) -> Result<Addresses> {
        // A final dot skips the search domains of the system configuration.
        let fully_qualified = format!("{}.", name.trim_end_matches('.'));
        let (ipv4, ipv6) = tokio::time::timeout(TIMEOUT, async {
            tokio::join!(
                self.inner.ipv4_lookup(fully_qualified.as_str()),
                self.inner.ipv6_lookup(fully_qualified.as_str()),
            )
        })
        .await
        .with_context(|| format!("DNS lookup of {name} timed out"))?;
        let ipv4 = records(ipv4)
            .with_context(|| format!("DNS lookup of {name} failed"))?
            .filter_map(|data| match data {
                RData::A(address) => Some(address.0),
                _ => None,
            })
            .collect();
        let ipv6 = records(ipv6)
            .with_context(|| format!("DNS lookup of {name} failed"))?
            .filter_map(|data| match data {
                RData::AAAA(address) => Some(address.0),
                _ => None,
            })
            .collect();
        Ok(Addresses { ipv4, ipv6 })
    }
}

/// The record data of an answer; NXDOMAIN and an empty answer are no records.
fn records(answer: Result<Answer, NetError>) -> Result<impl Iterator<Item = RData>, NetError> {
    let records = match answer {
        Ok(answer) => answer
            .answers()
            .iter()
            .map(|record| record.data.clone())
            .collect(),
        Err(error) if error.is_no_records_found() => Vec::new(),
        Err(error) => return Err(error),
    };
    Ok(records.into_iter())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UdpSocket;

    fn addresses(ipv4: &[&str], ipv6: &[&str]) -> Addresses {
        Addresses {
            ipv4: ipv4.iter().map(|ip| ip.parse().unwrap()).collect(),
            ipv6: ipv6.iter().map(|ip| ip.parse().unwrap()).collect(),
        }
    }

    #[test]
    fn judge_compares_with_the_public_entries() {
        let entries = addresses(&["203.0.113.1", "203.0.113.2"], &["2001:db8::1"]);
        assert_eq!(
            judge(&addresses(&["203.0.113.1"], &[]), &Addresses::default()),
            Verdict::NoPublicEntry
        );
        assert_eq!(judge(&Addresses::default(), &entries), Verdict::Missing);
        assert_eq!(
            judge(&addresses(&["203.0.113.1"], &[]), &entries),
            Verdict::Verified
        );
        assert_eq!(
            judge(
                &addresses(&["203.0.113.1", "203.0.113.2"], &["2001:db8::1"]),
                &entries
            ),
            Verdict::Verified
        );
        assert_eq!(
            judge(&addresses(&["203.0.113.1", "198.51.100.7"], &[]), &entries),
            Verdict::Unexpected(vec!["198.51.100.7".parse().unwrap()])
        );
        assert_eq!(
            judge(&addresses(&["203.0.113.1"], &["2001:db8::9"]), &entries),
            Verdict::Unexpected(vec!["2001:db8::9".parse().unwrap()])
        );
        assert_eq!(
            judge(
                &addresses(&["203.0.113.1"], &["2001:db8::9"]),
                &addresses(&["203.0.113.1"], &[])
            ),
            Verdict::Unexpected(vec!["2001:db8::9".parse().unwrap()])
        );
        assert_eq!(
            judge(&addresses(&[], &["2001:db8::1"]), &entries),
            Verdict::Missing
        );
    }

    /// Answers every A question with 192.0.2.10, NXDOMAIN for names starting
    /// with `missing`, and an empty answer otherwise.
    async fn serve_dns(socket: UdpSocket) {
        let mut buffer = [0u8; 512];
        loop {
            let Ok((length, peer)) = socket.recv_from(&mut buffer).await else {
                return;
            };
            if let Some(response) = respond(&buffer[..length]) {
                let _ = socket.send_to(&response, peer).await;
            }
        }
    }

    fn respond(query: &[u8]) -> Option<Vec<u8>> {
        let mut end = 12;
        while *query.get(end)? != 0 {
            end += 1 + usize::from(query[end]);
        }
        let question = query.get(12..end + 5)?;
        let record_type =
            u16::from_be_bytes([question[question.len() - 4], question[question.len() - 3]]);
        let missing = query.get(13..20)? == b"missing";
        let answer = record_type == 1 && !missing;
        let mut response = Vec::new();
        response.extend_from_slice(&query[..2]);
        response.extend_from_slice(&[0x81, if missing { 0x83 } else { 0x80 }]);
        response.extend_from_slice(&[0, 1, 0, u8::from(answer), 0, 0, 0, 0]);
        response.extend_from_slice(question);
        if answer {
            response.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
            response.extend_from_slice(&[192, 0, 2, 10]);
        }
        Some(response)
    }

    #[tokio::test]
    async fn resolver_queries_the_configured_name_server() -> Result<()> {
        let socket = UdpSocket::bind("127.0.0.1:0").await?;
        let address = socket.local_addr()?;
        let server = tokio::spawn(serve_dns(socket));
        let resolver = Resolver::new(Some(address))?;

        assert_eq!(
            resolver.lookup("k1ss-check.example.test").await?,
            addresses(&["192.0.2.10"], &[])
        );
        assert_eq!(
            resolver.lookup("missing.example.test").await?,
            Addresses::default()
        );
        server.abort();
        Ok(())
    }
}
