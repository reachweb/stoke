//! Shared network bucketing helpers for IP-based rate limiters and audit coalescing.

use std::net::{IpAddr, Ipv6Addr};

/// Formats a client IP address as a rate-limit network key matching `Request::ip_network()`:
/// exact IPv4 address (after canonicalizing IPv4-mapped IPv6 addresses) or truncated IPv6 `/64`
/// prefix (`"<network>/64"`).
#[must_use]
pub fn ip_rate_limit_bucket(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let masked = u128::from(v6) & (!0u128 << 64);
            format!("{}/64", Ipv6Addr::from(masked))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::ip_rate_limit_bucket;

    #[test]
    fn ip_rate_limit_bucket_groups_ipv6_by_slash_64_and_preserves_ipv4() {
        assert_eq!(
            ip_rate_limit_bucket(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10))),
            "203.0.113.10"
        );
        // IPv4-mapped IPv6 canonicalizes back to exact IPv4 address.
        assert_eq!(
            ip_rate_limit_bucket("::ffff:203.0.113.10".parse().unwrap()),
            "203.0.113.10"
        );
        // Two IPv6 hosts within the same /64 collapse to the identical /64 network prefix.
        let v6_a: IpAddr = "2001:db8:abcd:1:1111:2222:3333:4444".parse().unwrap();
        let v6_b: IpAddr = "2001:db8:abcd:1:ffff:eeee:dddd:cccc".parse().unwrap();
        let v6_other: IpAddr = "2001:db8:abcd:2::1".parse().unwrap();
        assert_eq!(ip_rate_limit_bucket(v6_a), "2001:db8:abcd:1::/64");
        assert_eq!(ip_rate_limit_bucket(v6_a), ip_rate_limit_bucket(v6_b));
        assert_eq!(ip_rate_limit_bucket(v6_other), "2001:db8:abcd:2::/64");
        assert_ne!(ip_rate_limit_bucket(v6_a), ip_rate_limit_bucket(v6_other));
        assert_eq!(ip_rate_limit_bucket(IpAddr::V6(Ipv6Addr::LOCALHOST)), "::/64");
    }
}
