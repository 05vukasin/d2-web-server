//! Who the client is: the address that the rate limits and the connection caps count by.
//!
//! Without a proxy the client is simply the other end of the TCP connection. Behind a tunnel
//! (cloudflared) every connection comes from the tunnel, and the visitor's address is only in a
//! header the tunnel writes, `CF-Connecting-IP`. A header is just text and anybody can send it,
//! so it is believed only when the TCP peer is exactly the one address named in
//! `TRUSTED_PROXY`, and only when the proxy's answer is unambiguous: the header occurs once and
//! its value is one IPv4 or IPv6 address. In every other case the client is the TCP peer.
//!
//! `X-Forwarded-For` is never read: a proxy appends to whatever the client already sent, so the
//! list starts with text the client chose.
//!
//! Nothing here allocates or makes a system call; the environment is read once, at start-up.

use std::net::IpAddr;
use std::sync::OnceLock;

use crate::request::Request;

/// The address in `TRUSTED_PROXY`, or `None` when it is unset. Set once by `configure`.
static TRUSTED_PROXY: OnceLock<Option<IpAddr>> = OnceLock::new();

/// Reads `TRUSTED_PROXY` and prints which mode is active. Called once by `main`, before the
/// workers start. A value that is not one IP address stops the server with exit code 2, like a
/// malformed `FAKE_NOW`: guessing would either trust nobody or trust the wrong machine.
pub fn configure() {
    let proxy = match std::env::var("TRUSTED_PROXY") {
        Err(_) => None,
        Ok(text) => match text.parse::<IpAddr>() {
            Ok(addr) => Some(addr),
            Err(_) => {
                eprintln!("TRUSTED_PROXY must be one IP address, such as 10.77.0.1");
                std::process::exit(2);
            }
        },
    };
    match proxy {
        None => println!("Client address: the TCP peer (TRUSTED_PROXY is not set)"),
        Some(addr) => println!("Client address: CF-Connecting-IP when the TCP peer is {}, else the TCP peer", addr),
    }
    // `main` calls this once; a second call would keep the first value.
    let _ = TRUSTED_PROXY.set(proxy);
}

/// The trusted proxy, if any. `None` also before `configure` (the unit tests and the
/// allocation tests never call it).
pub fn trusted_proxy() -> Option<IpAddr> {
    TRUSTED_PROXY.get().copied().flatten()
}

/// The client's address for a request that arrived from `peer`.
///
/// Without a trusted proxy this is one comparison: the header is not even looked at.
pub fn address(req: &Request, peer: IpAddr, proxy: Option<IpAddr>) -> IpAddr {
    // `to_canonical` turns `::ffff:10.77.0.1`, which a dual-stack listener reports for an IPv4
    // peer, into `10.77.0.1`, so the same machine compares equal however it is written.
    let Some(proxy) = proxy else { return peer };
    if peer.to_canonical() != proxy.to_canonical() {
        return peer; // not the proxy: whatever the header says was written by the client
    }
    // From the proxy. It writes the header exactly once; none, two, or text that is not one
    // address cannot be told apart from a client's forgery, so the proxy's own address is used.
    if req.connecting_ip_count != 1 {
        return peer;
    }
    // `IpAddr::from_str` from `std`: no spaces, no port, no zone, no list; it does not allocate.
    match req.connecting_ip.map(std::str::from_utf8) {
        Some(Ok(text)) => text.parse().unwrap_or(peer),
        _ => peer,
    }
}

/// The key the limits count by. Never 0, because 0 marks an empty slot in `src/limit.rs`.
///
/// - IPv4: `(1 << 32) | address`.
/// - IPv6: the upper 64 bits, the /64 prefix. One subscriber gets a whole /64 and can pick any
///   address in it, so counting single addresses would let one person look like billions.
///   A prefix of 0 (`::1`, `::`) becomes `2 << 32`.
/// - An IPv4 address written as IPv6 (`::ffff:a.b.c.d`) counts as that IPv4 address.
pub fn key(addr: IpAddr) -> u64 {
    match addr.to_canonical() {
        IpAddr::V4(v4) => (1 << 32) | u64::from(u32::from(v4)),
        IpAddr::V6(v6) => match (u128::from(v6) >> 64) as u64 {
            0 => 2 << 32,
            prefix => prefix,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::{self, Parsed};

    const LOOPBACK: &str = "127.0.0.1";
    const VISITOR: &str = "198.51.100.7";

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap() // the test's own constants, all valid addresses
    }

    /// The client of `GET /` with these extra header lines, from `peer`, with `proxy` trusted.
    fn client(headers: &str, peer: &str, proxy: Option<&str>) -> IpAddr {
        let bytes = format!("GET / HTTP/1.1\r\nHost: x\r\n{headers}\r\n");
        let Parsed::Complete(req) = request::parse(bytes.as_bytes()) else {
            panic!("the test request does not parse: {bytes:?}");
        };
        address(&req, ip(peer), proxy.map(ip))
    }

    #[test]
    fn header_is_ignored_when_not_configured() {
        let header = format!("CF-Connecting-IP: {VISITOR}\r\n");
        assert_eq!(client(&header, LOOPBACK, None), ip(LOOPBACK));
        assert_eq!(client(&header, "203.0.113.9", None), ip("203.0.113.9"));
    }

    #[test]
    fn header_is_ignored_from_a_peer_that_is_not_the_proxy() {
        let header = format!("CF-Connecting-IP: {VISITOR}\r\n");
        // Another machine, and another loopback address: only the exact address is trusted.
        assert_eq!(client(&header, "203.0.113.9", Some(LOOPBACK)), ip("203.0.113.9"));
        assert_eq!(client(&header, "127.0.0.2", Some(LOOPBACK)), ip("127.0.0.2"));
        assert_eq!(client(&header, "10.77.0.3", Some("10.77.0.1")), ip("10.77.0.3"));
    }

    #[test]
    fn header_is_used_from_the_proxy() {
        let header = format!("CF-Connecting-IP: {VISITOR}\r\n");
        assert_eq!(client(&header, "10.77.0.1", Some("10.77.0.1")), ip(VISITOR));
        // The proxy as a dual-stack listener reports it is still the proxy.
        assert_eq!(client(&header, "::ffff:10.77.0.1", Some("10.77.0.1")), ip(VISITOR));
        assert_eq!(client("cf-connecting-ip:  2001:db8::5 \r\n", LOOPBACK, Some(LOOPBACK)), ip("2001:db8::5"));
    }

    #[test]
    fn no_header_two_headers_or_a_bad_value_fall_back_to_the_peer() {
        let proxy = Some(LOOPBACK);
        let rows = [
            ("no header", String::new()),
            ("two headers", format!("CF-Connecting-IP: {VISITOR}\r\nCF-Connecting-IP: 203.0.113.9\r\n")),
            ("the same value twice", format!("CF-Connecting-IP: {VISITOR}\r\nCF-Connecting-IP: {VISITOR}\r\n")),
            ("empty", "CF-Connecting-IP:\r\n".to_string()),
            ("a list", format!("CF-Connecting-IP: {VISITOR}, 203.0.113.9\r\n")),
            ("with a port", format!("CF-Connecting-IP: {VISITOR}:443\r\n")),
            ("a name", "CF-Connecting-IP: localhost\r\n".to_string()),
            ("an IPv6 zone", "CF-Connecting-IP: fe80::1%eth0\r\n".to_string()),
            ("a non-ASCII letter", "CF-Connecting-IP: 198.51.100.\u{e9}\r\n".to_string()),
        ];
        for (name, header) in rows {
            assert_eq!(client(&header, LOOPBACK, proxy), ip(LOOPBACK), "{name}");
        }
        // X-Forwarded-For is never read, from anyone.
        let xff = format!("X-Forwarded-For: {VISITOR}\r\n");
        assert_eq!(client(&xff, LOOPBACK, proxy), ip(LOOPBACK));
    }

    #[test]
    fn one_ipv6_subscriber_is_one_key() {
        assert_eq!(key(ip("2001:db8:1:2::1")), key(ip("2001:db8:1:2:ffff:ffff:ffff:ffff")));
        assert_eq!(key(ip("2001:db8:1:2::1")), 0x2001_0db8_0001_0002);
        assert_ne!(key(ip("2001:db8:1:2::1")), key(ip("2001:db8:1:3::1")));
    }

    #[test]
    fn mapped_ipv4_equals_ipv4() {
        assert_eq!(key(ip("::ffff:198.51.100.7")), key(ip(VISITOR)));
        assert_eq!(key(ip(VISITOR)), (1 << 32) | 0xC633_6407);
    }

    #[test]
    fn a_key_is_never_zero() {
        for text in ["0.0.0.0", "::", "::1", "0:0:0:0:1::", "255.255.255.255"] {
            assert_ne!(key(ip(text)), 0, "{text}");
        }
        assert_eq!(key(ip("::")), 2 << 32);
        assert_eq!(key(ip("::1")), 2 << 32);
    }

    /// Identifying the client is on the path of every request, hot ones included: it must not
    /// allocate, with or without a proxy, whatever the header holds.
    #[test]
    fn identifying_the_client_allocates_nothing() {
        let bytes = b"GET / HTTP/1.1\r\nCF-Connecting-IP: 2001:db8:1:2::1\r\n\r\n";
        let Parsed::Complete(req) = request::parse(bytes) else { panic!("does not parse") };
        let peer = ip(LOOPBACK);
        let mut sum = 0u64;
        let before = crate::alloc_count::snapshot();
        for proxy in [None, Some(peer), Some(ip("10.77.0.1"))] {
            sum = sum.wrapping_add(key(address(&req, peer, proxy)));
        }
        let after = crate::alloc_count::snapshot();
        std::hint::black_box(sum);
        assert_eq!(after.0 - before.0, 0, "allocations while identifying the client");
    }
}
