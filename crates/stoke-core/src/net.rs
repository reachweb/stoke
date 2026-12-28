//! Shared network and SSRF IP validation helpers used across outbound clients
//! (`stoke-git` GitHub REST API, webhook delivery, and config URL validation).

use std::net::{IpAddr, Ipv4Addr};

/// Returns `true` when `ip` belongs to a private, loopback, link-local, metadata, CGNAT,
/// multicast, NAT64, SIIT, Teredo, 6to4, documentation, benchmarking, or reserved CIDR.
///
/// Loopback addresses (`127.0.0.0/8`, `::1`, and IPv4-mapped/compatible loopback) are allowed
/// strictly when `allow_loopback == true` (for explicit loopback integration tests).
#[must_use]
pub fn is_blocked_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4, allow_loopback),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_ipv4(mapped, allow_loopback);
            }

            let segs = v6.segments();
            // Deprecated IPv4-compatible IPv6 `::a.b.c.d` (`0:0:0:0:0:0:xxxx:xxxx`, excluding `::` and `::1`).
            if segs[0] == 0
                && segs[1] == 0
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0
                && (segs[6] != 0 || segs[7] > 1)
            {
                let embedded = Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    (segs[6] & 0xff) as u8,
                    (segs[7] >> 8) as u8,
                    (segs[7] & 0xff) as u8,
                );
                return is_blocked_ipv4(embedded, allow_loopback);
            }
            // RFC 2765 / RFC 6052 SIIT IPv4-translated `::ffff:0:0:0/96` (`0:0:0:0:ffff:0:xxxx:xxxx`).
            if segs[0] == 0
                && segs[1] == 0
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0xffff
                && segs[5] == 0
            {
                return true;
            }
            // NAT64 well-known prefix 64:ff9b::/96 and RFC 8215 local-use NAT64 64:ff9b:1::/48.
            if segs[0] == 0x0064 && segs[1] == 0xff9b {
                if segs[2] == 0x0001 {
                    return true;
                }
                if segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0 {
                    let embedded = Ipv4Addr::new(
                        (segs[6] >> 8) as u8,
                        (segs[6] & 0xff) as u8,
                        (segs[7] >> 8) as u8,
                        (segs[7] & 0xff) as u8,
                    );
                    return is_blocked_ipv4(embedded, allow_loopback);
                }
            }
            // RFC 6666 Discard-Only prefix `100::/64`.
            if segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 {
                return true;
            }
            // RFC 4380 Teredo tunneling `2001:0000::/32`.
            if segs[0] == 0x2001 && segs[1] == 0x0000 {
                return true;
            }
            // RFC 5180 Benchmarking `2001:2::/48`.
            if segs[0] == 0x2001 && segs[1] == 0x0002 && segs[2] == 0x0000 {
                return true;
            }
            // RFC 3849 Documentation `2001:db8::/32`.
            if segs[0] == 0x2001 && segs[1] == 0x0db8 {
                return true;
            }
            // RFC 3056 / RFC 7526 historic 6to4 `2002::/16`.
            if segs[0] == 0x2002 {
                return true;
            }

            if v6.is_unspecified() {
                return true;
            }
            if v6.is_loopback() {
                return !allow_loopback;
            }

            // fc00::/7 (Unique Local Addresses)
            if (segs[0] & 0xfe00) == 0xfc00 {
                return true;
            }
            // fe80::/10 (Link-Local)
            if (segs[0] & 0xffc0) == 0xfe80 {
                return true;
            }
            // fec0::/10 (Deprecated Site-Local)
            if (segs[0] & 0xffc0) == 0xfec0 {
                return true;
            }
            // ff00::/8 (Multicast)
            if (segs[0] & 0xff00) == 0xff00 {
                return true;
            }

            false
        }
    }
}

fn is_blocked_ipv4(v4: Ipv4Addr, allow_loopback: bool) -> bool {
    let [a, b, c, _] = v4.octets();

    // 0.0.0.0/8 ("this network")
    if a == 0 {
        return true;
    }
    // 127.0.0.0/8 (loopback)
    if a == 127 {
        return !allow_loopback;
    }
    // 10.0.0.0/8 (RFC 1918 private)
    if a == 10 {
        return true;
    }
    // 172.16.0.0/12 (RFC 1918 private)
    if a == 172 && (16..=31).contains(&b) {
        return true;
    }
    // 192.0.0.0/24 (RFC 6890 IETF protocol assignments) and 192.0.2.0/24 (RFC 5737 TEST-NET-1)
    if a == 192 && b == 0 && (c == 0 || c == 2) {
        return true;
    }
    // 192.88.99.0/24 (RFC 7526 deprecated 6to4 relay anycast)
    if a == 192 && b == 88 && c == 99 {
        return true;
    }
    // 192.168.0.0/16 (RFC 1918 private)
    if a == 192 && b == 168 {
        return true;
    }
    // 169.254.0.0/16 (link-local & cloud metadata 169.254.169.254)
    if a == 169 && b == 254 {
        return true;
    }
    // 100.64.0.0/10 (RFC 6598 shared / CGNAT)
    if a == 100 && (64..=127).contains(&b) {
        return true;
    }
    // 198.18.0.0/15 (RFC 2544 benchmarking / internal testing)
    if a == 198 && (18..=19).contains(&b) {
        return true;
    }
    // 198.51.100.0/24 (RFC 5737 TEST-NET-2)
    if a == 198 && b == 51 && c == 100 {
        return true;
    }
    // 203.0.113.0/24 (RFC 5737 TEST-NET-3)
    if a == 203 && b == 0 && c == 113 {
        return true;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved + broadcast)
    a >= 224
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_metadata_and_transition_ranges_while_allowing_public_ips() {
        for addr in [
            "0.0.0.0",
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "::ffff:169.254.169.254",
            "::ffff:0:127.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::1",
            "2001::1",
            "2002:c0a8:0101::1",
            "fc00::1",
            "fe80::1",
        ] {
            let ip: IpAddr = addr.parse().unwrap();
            assert!(is_blocked_ip(ip, false), "{addr} must be blocked");
        }

        assert!(!is_blocked_ip("127.0.0.1".parse().unwrap(), true));
        assert!(!is_blocked_ip("::1".parse().unwrap(), true));
        assert!(!is_blocked_ip("140.82.121.6".parse().unwrap(), false));
        assert!(!is_blocked_ip("2606:50c0:8000::153".parse().unwrap(), false));
    }
}
