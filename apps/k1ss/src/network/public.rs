use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AddressSource {
    Observed,
    Override,
}

/// The public address of a machine: the override wins over the observed
/// address; unparsable stored values are ignored.
pub(crate) fn effective_address<T: std::str::FromStr>(
    observed: Option<String>,
    overridden: Option<String>,
) -> Option<(T, AddressSource)> {
    let parse = |value: Option<String>| value.and_then(|value| value.parse().ok());
    parse(overridden)
        .map(|address| (address, AddressSource::Override))
        .or_else(|| parse(observed).map(|address| (address, AddressSource::Observed)))
}

pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

/// Whether a machine address may serve as its public address. The lab setting
/// `private_addresses` also accepts private, CGNAT, ULA and documentation
/// ranges, never loopback, unspecified, link-local, multicast or broadcast.
pub(crate) fn accepts(ip: IpAddr, private_addresses: bool) -> bool {
    let ip = ip.to_canonical();
    is_public(ip) || (private_addresses && is_lab_private(ip))
}

fn is_lab_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || is_carrier_grade_nat(ip) || ip.is_documentation(),
        IpAddr::V6(ip) => is_unique_local(ip) || is_documentation_v6(ip),
    }
}

fn is_carrier_grade_nat(ip: Ipv4Addr) -> bool {
    let [first, second, ..] = ip.octets();
    first == 100 && second & 0b1100_0000 == 64
}

fn is_unique_local(ip: Ipv6Addr) -> bool {
    ip.segments()[0] & 0xfe00 == 0xfc00
}

fn is_documentation_v6(ip: Ipv6Addr) -> bool {
    let [first, second, ..] = ip.segments();
    first == 0x2001 && second == 0x0db8
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [first, second, ..] = ip.octets();
    let carrier_grade_nat = is_carrier_grade_nat(ip);
    let benchmarking = first == 198 && second & 0b1111_1110 == 18;
    let reserved = first == 0 || first >= 240;
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || carrier_grade_nat
        || benchmarking
        || reserved)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let unique_local = is_unique_local(ip);
    let link_local = ip.segments()[0] & 0xffc0 == 0xfe80;
    let documentation = is_documentation_v6(ip);
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || unique_local
        || link_local
        || documentation)
}

pub(crate) async fn record_observed(
    database: &impl ConnectionTrait,
    observations: &[(u16, IpAddr)],
    private_addresses: bool,
) -> Result<(), DbErr> {
    for (slot, ip) in observations {
        let ip = ip.to_canonical();
        if !accepts(ip, private_addresses) {
            continue;
        }
        let column = match ip {
            IpAddr::V4(_) => "observed_ipv4",
            IpAddr::V6(_) => "observed_ipv6",
        };
        database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!(
                    "UPDATE nodes SET {column} = ?1
                     WHERE id = (SELECT node_id FROM node_network WHERE address_slot = ?2)
                       AND {column} IS NOT ?1"
                ),
                [ip.to_string().into(), (*slot).into()],
            ))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database;
    use anyhow::Result;
    use sea_orm::ConnectionTrait;

    #[test]
    fn is_public_rejects_private_cgnat_ula_and_link_local() {
        for address in [
            "10.0.0.1",
            "192.168.1.1",
            "172.16.0.1",
            "100.64.0.1",
            "100.127.255.254",
            "169.254.1.1",
            "198.18.0.1",
            "203.0.113.9",
            "224.0.0.1",
            "255.255.255.255",
            "0.0.0.0",
            "127.0.0.1",
            "fd00::1",
            "fe80::1",
            "::1",
            "::",
            "ff02::1",
            "2001:db8::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
        for address in [
            "1.1.1.1",
            "100.128.0.1",
            "198.20.0.1",
            "2606:4700::1111",
            "::ffff:1.1.1.1",
        ] {
            assert!(is_public(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn accepts_private_addresses_only_when_the_lab_setting_is_on() {
        let lab = [
            "192.168.104.3",
            "10.0.0.1",
            "100.64.0.1",
            "203.0.113.9",
            "fd00::1",
            "2001:db8::1",
            "::ffff:192.168.104.3",
        ];
        for address in lab {
            assert!(!accepts(address.parse().unwrap(), false), "{address}");
            assert!(accepts(address.parse().unwrap(), true), "{address}");
        }
        for address in [
            "127.0.0.1",
            "0.0.0.0",
            "169.254.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!accepts(address.parse().unwrap(), true), "{address}");
        }
        for address in ["1.1.1.1", "2606:4700::1111"] {
            assert!(accepts(address.parse().unwrap(), false), "{address}");
        }
    }

    async fn seed(database: &impl ConnectionTrait) -> Result<()> {
        database
            .execute_unprepared(
                "INSERT INTO nodes (id, site_id, name, hostname, status, created_at, updated_at)
                 SELECT x'00000000000000000000000000000002', id, 'Edge', 'edge', 'pending',
                        CURRENT_TIMESTAMP, CURRENT_TIMESTAMP FROM sites;
                 INSERT INTO node_network (node_id, public_key, address_slot)
                 VALUES (x'00000000000000000000000000000002', zeroblob(32), 2);",
            )
            .await?;
        Ok(())
    }

    async fn observed(database: &impl ConnectionTrait) -> Result<(Option<String>, Option<String>)> {
        let row = database
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT observed_ipv4, observed_ipv6 FROM nodes",
            ))
            .await?
            .unwrap();
        Ok((row.try_get_by_index(0)?, row.try_get_by_index(1)?))
    }

    #[tokio::test]
    async fn observed_endpoint_is_recorded_only_when_public() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = database::open(&directory.path().join("k1ss.db")).await?;
        seed(&database).await?;

        record_observed(&database, &[(2, "100.64.3.4".parse()?)], false).await?;
        assert_eq!(observed(&database).await?, (None, None));

        record_observed(
            &database,
            &[(2, "1.2.3.4".parse()?), (2, "2606:4700::1111".parse()?)],
            false,
        )
        .await?;
        assert_eq!(
            observed(&database).await?,
            (
                Some("1.2.3.4".to_owned()),
                Some("2606:4700::1111".to_owned())
            )
        );

        record_observed(
            &database,
            &[(2, "fe80::1".parse()?), (9, "1.1.1.1".parse()?)],
            false,
        )
        .await?;
        assert_eq!(observed(&database).await?.0.as_deref(), Some("1.2.3.4"));
        Ok(())
    }

    #[tokio::test]
    async fn lab_records_a_private_observed_endpoint() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = database::open(&directory.path().join("k1ss.db")).await?;
        seed(&database).await?;

        record_observed(&database, &[(2, "192.168.104.3".parse()?)], false).await?;
        assert_eq!(observed(&database).await?, (None, None));
        record_observed(&database, &[(2, "192.168.104.3".parse()?)], true).await?;
        assert_eq!(
            observed(&database).await?.0.as_deref(),
            Some("192.168.104.3")
        );
        record_observed(&database, &[(2, "127.0.0.1".parse()?)], true).await?;
        assert_eq!(
            observed(&database).await?.0.as_deref(),
            Some("192.168.104.3")
        );
        Ok(())
    }
}
