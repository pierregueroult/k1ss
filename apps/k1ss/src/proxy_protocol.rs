//! PROXY protocol version 2 on the relay listener: Traefik passes the
//! controller's TLS connections through unopened, and prepends the binary
//! header that carries the real client address
//! (<https://www.haproxy.org/download/3.0/doc/proxy-protocol.txt>).
//!
//! The receiver "MUST not try to guess whether the protocol header is present
//! or not" and should accept it only from trusted proxies: the relay requires
//! the header on every connection and closes connections whose peer is not a
//! WireGuard or pod address, while the public port never reads it.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

use tokio::io::{AsyncRead, AsyncReadExt};

pub(crate) const SIGNATURE: [u8; 12] = [
    0x0D, 0x0A, 0x0D, 0x0A, 0x00, 0x0D, 0x0A, 0x51, 0x55, 0x49, 0x54, 0x0A,
];
/// The longest address block and TLVs accepted after the 16 fixed bytes.
const MAX_LENGTH: usize = 512;
const LOCAL: u8 = 0x20;
const PROXY: u8 = 0x21;
const TCP_IPV4: u8 = 0x11;
const TCP_IPV6: u8 = 0x21;

/// Reads one PROXY protocol v2 header from `stream`, and nothing past it: the
/// TLS ClientHello follows. `Ok(None)` for a `LOCAL` header (a connection of
/// the proxy itself, whose real endpoints apply), the source address for a
/// TCP over IPv4 or IPv6 `PROXY` header, an error otherwise.
pub(crate) async fn read_v2<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> io::Result<Option<SocketAddr>> {
    let mut fixed = [0; 16];
    stream.read_exact(&mut fixed).await?;
    if fixed[..12] != SIGNATURE {
        return Err(invalid("no PROXY protocol v2 signature"));
    }
    let length = usize::from(u16::from_be_bytes([fixed[14], fixed[15]]));
    if length > MAX_LENGTH {
        return Err(invalid("PROXY protocol header too long"));
    }
    let command = fixed[12];
    if command != LOCAL && command != PROXY {
        return Err(invalid("unknown PROXY protocol version or command"));
    }
    let mut block = vec![0; length];
    stream.read_exact(&mut block).await?;
    if command == LOCAL {
        return Ok(None);
    }
    source(fixed[13], &block).map(Some)
}

/// The source address and port, the first fields of the address block;
/// destination and TLVs are ignored.
fn source(family: u8, block: &[u8]) -> io::Result<SocketAddr> {
    match family {
        TCP_IPV4 if block.len() >= 12 => {
            let address = Ipv4Addr::new(block[0], block[1], block[2], block[3]);
            let port = u16::from_be_bytes([block[8], block[9]]);
            Ok(SocketAddr::new(address.into(), port))
        }
        TCP_IPV6 if block.len() >= 36 => {
            let mut address = [0; 16];
            address.copy_from_slice(&block[..16]);
            let port = u16::from_be_bytes([block[32], block[33]]);
            Ok(SocketAddr::new(Ipv6Addr::from(address).into(), port))
        }
        TCP_IPV4 | TCP_IPV6 => Err(invalid("PROXY protocol address block too short")),
        // UNSPEC (0x00) is refused on purpose: Traefik never sends it with PROXY.
        _ => Err(invalid("unsupported PROXY protocol address family")),
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Whether `peer` may send a PROXY header: a WireGuard address
/// (`10.77.0.0/16`) or a pod address of a cluster slot
/// (`172.(16 + 2 * slot).0.0/16`, slots 0 to 7, see `clusters::state`).
/// Service ranges (odd second octet) and `172.32.0.0` onwards, which is
/// public address space, are not trusted.
pub(crate) fn trusted_proxy(peer: IpAddr) -> bool {
    let IpAddr::V4(peer) = peer.to_canonical() else {
        return false;
    };
    match peer.octets() {
        [10, 77, _, _] => true,
        [172, second, _, _] => (16..=30).contains(&second) && second % 2 == 0,
        _ => false,
    }
}

/// Whether a trusted proxy may state `source` as the client address. A
/// loopback, unspecified or WireGuard source would borrow the standing of
/// the controller's own listeners and peers, never that of a client: the
/// connection is closed, as for an invalid header. Private LAN addresses stay
/// allowed, a visitor may reach a gateway from one.
pub(crate) fn claimable(source: IpAddr) -> bool {
    let source = source.to_canonical();
    let wireguard = matches!(source, IpAddr::V4(source) if source.octets()[..2] == [10, 77]);
    !(source.is_loopback() || source.is_unspecified() || wireguard)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT_HELLO: u8 = 0x16;

    fn header(command: u8, family: u8, block: &[u8]) -> Vec<u8> {
        let length = u16::try_from(block.len()).unwrap().to_be_bytes();
        [&SIGNATURE[..], &[command, family], &length, block].concat()
    }

    fn ipv4_block() -> Vec<u8> {
        // 198.51.100.20:51234 -> 10.77.0.1:5480
        [
            &[198, 51, 100, 20][..],
            &[10, 77, 0, 1],
            &51234u16.to_be_bytes(),
            &5480u16.to_be_bytes(),
        ]
        .concat()
    }

    async fn read(bytes: &[u8]) -> (io::Result<Option<SocketAddr>>, Vec<u8>) {
        let mut stream = bytes;
        let result = read_v2(&mut stream).await;
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).await.unwrap();
        (result, rest)
    }

    #[tokio::test]
    async fn reads_the_source_of_an_ipv4_header() {
        let bytes = [header(0x21, 0x11, &ipv4_block()), vec![CLIENT_HELLO]].concat();
        let (result, rest) = read(&bytes).await;
        assert_eq!(
            result.unwrap(),
            Some("198.51.100.20:51234".parse().unwrap())
        );
        assert_eq!(rest, [CLIENT_HELLO]);
    }

    #[tokio::test]
    async fn reads_the_source_of_an_ipv6_header() {
        let source: std::net::Ipv6Addr = "2001:db8::20".parse().unwrap();
        let destination: std::net::Ipv6Addr = "2001:db8::1".parse().unwrap();
        let block = [
            &source.octets()[..],
            &destination.octets(),
            &443u16.to_be_bytes(),
            &5480u16.to_be_bytes(),
        ]
        .concat();
        let bytes = [header(0x21, 0x21, &block), vec![CLIENT_HELLO]].concat();
        let (result, rest) = read(&bytes).await;
        assert_eq!(result.unwrap(), Some("[2001:db8::20]:443".parse().unwrap()));
        assert_eq!(rest, [CLIENT_HELLO]);
    }

    #[tokio::test]
    async fn skips_the_tlvs_and_stops_at_the_client_hello() {
        // One 7-byte TLV: type 0x04 (PP2_TYPE_NOOP), length 4, four bytes.
        let block = [ipv4_block(), vec![0x04, 0x00, 0x04, 1, 2, 3, 4]].concat();
        let bytes = [header(0x21, 0x11, &block), vec![CLIENT_HELLO]].concat();
        let (result, rest) = read(&bytes).await;
        assert_eq!(
            result.unwrap(),
            Some("198.51.100.20:51234".parse().unwrap())
        );
        assert_eq!(rest, [CLIENT_HELLO]);
    }

    #[tokio::test]
    async fn a_local_header_carries_no_address_and_is_skipped() {
        let bytes = [header(0x20, 0x00, &[0; 12]), vec![CLIENT_HELLO]].concat();
        let (result, rest) = read(&bytes).await;
        assert_eq!(result.unwrap(), None);
        assert_eq!(rest, [CLIENT_HELLO]);
    }

    #[tokio::test]
    async fn malformed_headers_are_refused() {
        let mut wrong_signature = header(0x21, 0x11, &ipv4_block());
        wrong_signature[3] = 0x0B;
        let version_one = b"PROXY TCP4 198.51.100.20 10.77.0.1 51234 5480\r\n".to_vec();
        let too_long = header(0x21, 0x11, &[0; 600]);
        let full = header(0x21, 0x11, &ipv4_block());
        let cut = full[..20].to_vec();
        let unknown_command = header(0x22, 0x11, &ipv4_block());
        let version_three = header(0x31, 0x11, &ipv4_block());
        let udp = header(0x21, 0x12, &ipv4_block());
        let short_block = header(0x21, 0x11, &ipv4_block()[..8]);
        for bytes in [
            wrong_signature,
            version_one,
            too_long,
            cut,
            unknown_command,
            version_three,
            udp,
            short_block,
        ] {
            let (result, _) = read(&bytes).await;
            assert!(result.is_err(), "{bytes:02x?} was accepted");
        }
    }

    #[test]
    fn a_proxy_cannot_claim_local_or_wireguard_sources() {
        for address in [
            "127.0.0.1",
            "127.8.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "::",
            "10.77.0.5",
            "::ffff:10.77.0.1",
        ] {
            assert!(!claimable(address.parse().unwrap()), "{address}");
        }
        for address in [
            "192.168.1.20",
            "198.51.100.20",
            "172.16.0.9",
            "2001:db8::20",
        ] {
            assert!(claimable(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn only_wireguard_and_pod_addresses_are_trusted() {
        for address in [
            "10.77.3.4",
            "10.77.0.1",
            "172.16.0.9",
            "172.18.1.1",
            "172.30.255.254",
            "::ffff:172.16.0.9",
            "::ffff:10.77.0.2",
        ] {
            assert!(trusted_proxy(address.parse().unwrap()), "{address}");
        }
        for address in [
            "172.17.0.1",
            "172.31.0.1",
            "172.32.0.1",
            "172.15.0.1",
            "10.78.0.1",
            "10.0.0.1",
            "192.168.5.2",
            "8.8.8.8",
            "127.0.0.1",
            "::1",
            "2001:db8::1",
        ] {
            assert!(!trusted_proxy(address.parse().unwrap()), "{address}");
        }
    }
}
