//! The egress policy of LLM calls
//! (`docs/adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md`).
//!
//! A credential's base URL is `https://` without user info, query or
//! fragment; `http://` only in local mode and only for a host the
//! operator allowlists. Before every connection, each address the host
//! resolves to must be a public unicast address: loopback, private,
//! unique local, link-local, carrier-grade NAT, documentation,
//! benchmarking, multicast, unspecified and reserved addresses, cloud
//! metadata addresses (which fall in those ranges) and IPv6 forms that
//! embed an IPv4 address of them are refused, unless the host, or the
//! address's network, is on the operator allowlist
//! (`ORRERY_LLM_ALLOWED_HOSTS`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::Url;

/// The longest base URL.
pub const MAX_BASE_URL_LEN: usize = 2_048;

/// Why a call was refused before it left orrery. Messages name the rule,
/// never the URL (which may carry a customer's internal names).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EgressError {
    /// Not an absolute `http(s)://` URL with a host.
    #[error("the base URL is not an http(s) URL with a host")]
    NotAUrl,
    /// User info, a query or a fragment.
    #[error("the base URL must not hold credentials, a query or a fragment")]
    ExtraParts,
    /// Longer than [`MAX_BASE_URL_LEN`].
    #[error("the base URL is longer than 2048 bytes")]
    TooLong,
    /// `http://` where only `https://` is allowed.
    #[error("the base URL must be https:// (http:// only in local mode for an allowlisted host)")]
    PlainHttp,
    /// The host resolves to an address the policy refuses.
    #[error(
        "the provider's host resolves to an address that is not public (loopback, private, link-local, metadata or reserved); allowlist it with ORRERY_LLM_ALLOWED_HOSTS"
    )]
    DeniedAddress,
    /// The host does not resolve.
    #[error("the provider's host does not resolve")]
    Unresolved,
}

/// An allowlist entry.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Allowed {
    /// A host name or address, compared without case.
    Host(String),
    /// An IPv4 network.
    V4(Ipv4Addr, u8),
    /// An IPv6 network.
    V6(Ipv6Addr, u8),
}

/// An invalid allowlist entry.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("ORRERY_LLM_ALLOWED_HOSTS entries are host names, IP addresses or CIDR networks")]
pub struct InvalidAllowlist;

/// The egress policy of a process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EgressPolicy {
    allowed: Vec<Allowed>,
    local_mode: bool,
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn parse_entry(entry: &str) -> Result<Allowed, InvalidAllowlist> {
    let entry = entry.trim();
    if let Some((addr, prefix)) = entry.split_once('/') {
        let prefix: u8 = prefix.parse().map_err(|_| InvalidAllowlist)?;
        return match addr.parse::<IpAddr>().map_err(|_| InvalidAllowlist)? {
            IpAddr::V4(v4) if prefix <= 32 => Ok(Allowed::V4(v4, prefix)),
            IpAddr::V6(v6) if prefix <= 128 => Ok(Allowed::V6(v6, prefix)),
            _ => Err(InvalidAllowlist),
        };
    }
    let host = normalize_host(entry);
    let valid = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.:_".contains(&b));
    if valid {
        Ok(Allowed::Host(host))
    } else {
        Err(InvalidAllowlist)
    }
}

fn in_v4(addr: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    u32::from(addr) & mask == u32::from(net) & mask
}

fn in_v6(addr: Ipv6Addr, net: Ipv6Addr, prefix: u8) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - u32::from(prefix))
    };
    u128::from(addr) & mask == u128::from(net) & mask
}

/// Whether `addr` is a public unicast IPv4 address.
fn public_v4(addr: Ipv4Addr) -> bool {
    const DENIED: [([u8; 4], u8); 16] = [
        ([0, 0, 0, 0], 8),       // "this" network
        ([10, 0, 0, 0], 8),      // private
        ([100, 64, 0, 0], 10),   // carrier-grade NAT (and 100.100.100.200)
        ([127, 0, 0, 0], 8),     // loopback
        ([169, 254, 0, 0], 16),  // link-local, cloud metadata 169.254.169.254
        ([172, 16, 0, 0], 12),   // private
        ([192, 0, 0, 0], 24),    // IETF protocol assignments
        ([192, 0, 2, 0], 24),    // documentation
        ([192, 88, 99, 0], 24),  // 6to4 relay anycast
        ([192, 168, 0, 0], 16),  // private
        ([198, 18, 0, 0], 15),   // benchmarking
        ([198, 51, 100, 0], 24), // documentation
        ([203, 0, 113, 0], 24),  // documentation
        ([224, 0, 0, 0], 4),     // multicast
        ([240, 0, 0, 0], 4),     // reserved, broadcast
        ([255, 255, 255, 255], 32),
    ];
    !DENIED
        .iter()
        .any(|(net, prefix)| in_v4(addr, Ipv4Addr::from(*net), *prefix))
}

/// IPv6 networks that are not public unicast.
const DENIED_V6: [([u16; 8], u8); 10] = [
    ([0, 0, 0, 0, 0, 0, 0, 0], 96), // unspecified, loopback, IPv4-compatible
    ([0x64, 0xff9b, 1, 0, 0, 0, 0, 0], 48), // local-use NAT64
    ([0x100, 0, 0, 0, 0, 0, 0, 0], 64), // discard
    ([0x2001, 0, 0, 0, 0, 0, 0, 0], 23), // IETF protocol assignments, Teredo
    ([0x2001, 0xdb8, 0, 0, 0, 0, 0, 0], 32), // documentation
    ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20), // documentation
    ([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7), // unique local, metadata fd00:ec2::254
    ([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10), // link-local
    ([0xfec0, 0, 0, 0, 0, 0, 0, 0], 10), // site-local
    ([0xff00, 0, 0, 0, 0, 0, 0, 0], 8), // multicast
];

/// The IPv4 address of segments `high` and `low`.
fn embedded(high: u16, low: u16) -> Ipv4Addr {
    let [a, b] = high.to_be_bytes();
    let [c, d] = low.to_be_bytes();
    Ipv4Addr::new(a, b, c, d)
}

/// Whether `addr` is a public unicast IPv6 address; forms that embed an
/// IPv4 address are judged by it.
fn public_v6(addr: Ipv6Addr) -> bool {
    if let Some(v4) = addr.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let [s0, s1, s2, _, _, _, s6, s7] = addr.segments();
    // IPv4-translated (::ffff:0:0:0/96), NAT64 and 6to4 carry IPv4
    // destinations too. Deprecated IPv4-compatible ::/96 stays denied.
    if in_v6(addr, Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0, 0), 96) {
        return public_v4(embedded(s6, s7));
    }
    if in_v6(addr, Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96) {
        return public_v4(embedded(s6, s7));
    }
    if s0 == 0x2002 {
        return public_v4(embedded(s1, s2));
    }
    // IANA allocates native global unicast only from 2000::/3. The
    // remaining unicast space is reserved, not implicitly public.
    in_v6(addr, Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3)
        && !DENIED_V6
            .iter()
            .any(|(net, prefix)| in_v6(addr, Ipv6Addr::from(*net), *prefix))
}

/// Whether `addr` is a public unicast address.
pub fn is_public(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

impl EgressPolicy {
    /// The policy of a process: `allowed` entries (host names, addresses,
    /// CIDR networks), and whether it runs in local mode (where an
    /// allowlisted host may be reached over `http://`).
    pub fn new(allowed: &[String], local_mode: bool) -> Result<Self, InvalidAllowlist> {
        Ok(Self {
            allowed: allowed
                .iter()
                .filter(|entry| !entry.trim().is_empty())
                .map(|entry| parse_entry(entry))
                .collect::<Result<_, _>>()?,
            local_mode,
        })
    }

    /// Whether `host` itself is allowlisted.
    pub fn host_allowed(&self, host: &str) -> bool {
        let host = normalize_host(host);
        self.allowed.iter().any(|entry| match entry {
            Allowed::Host(allowed) => *allowed == host,
            Allowed::V4(..) | Allowed::V6(..) => false,
        })
    }

    fn network_allowed(&self, addr: IpAddr) -> bool {
        self.allowed.iter().any(|entry| match (entry, addr) {
            (Allowed::V4(net, prefix), IpAddr::V4(v4)) => in_v4(v4, *net, *prefix),
            (Allowed::V6(net, prefix), IpAddr::V6(v6)) => in_v6(v6, *net, *prefix),
            _ => false,
        })
    }

    /// Whether `host` may be reached at `addr`: a public address, or an
    /// allowlisted host or network.
    pub fn address_allowed(&self, host: &str, addr: IpAddr) -> bool {
        is_public(addr) || self.host_allowed(host) || self.network_allowed(addr)
    }

    /// Checks a credential's base URL (scheme, parts, length); the
    /// addresses are checked at every call. Returns it without a trailing
    /// slash.
    pub fn check_base_url(&self, text: &str) -> Result<Url, EgressError> {
        if text.len() > MAX_BASE_URL_LEN {
            return Err(EgressError::TooLong);
        }
        let mut url = Url::parse(text.trim()).map_err(|_| EgressError::NotAUrl)?;
        let host = url
            .host_str()
            .filter(|host| !host.is_empty())
            .ok_or(EgressError::NotAUrl)?
            .to_owned();
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(EgressError::ExtraParts);
        }
        match url.scheme() {
            "https" => {}
            "http" if self.local_mode && self.host_allowed(&host) => {}
            "http" => return Err(EgressError::PlainHttp),
            _ => return Err(EgressError::NotAUrl),
        }
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn only_public_unicast_addresses_pass() {
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "104.18.0.1",
            "2606:4700::1111",
            "2a00:1450:4001::200e",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::1",
        ] {
            assert!(is_public(ip(public)), "{public}");
        }
        for denied in [
            "127.0.0.1",
            "127.255.255.254",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.100.200",
            "100.64.0.1",
            "0.0.0.0",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "240.0.0.1",
            "::",
            "::1",
            "fd00:ec2::254",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::1",
            "::127.0.0.1",
            "2001::1",
        ] {
            assert!(!is_public(ip(denied)), "{denied}");
        }
    }

    #[test]
    fn the_allowlist_admits_hosts_and_networks() {
        let policy = EgressPolicy::new(
            &[
                "LLM-Gateway.internal.".to_owned(),
                "10.20.0.0/16".to_owned(),
                "fd12::/16".to_owned(),
                " ".to_owned(),
            ],
            false,
        )
        .unwrap();
        assert!(policy.address_allowed("llm-gateway.internal", ip("10.9.9.9")));
        assert!(policy.address_allowed("other", ip("10.20.3.4")));
        assert!(!policy.address_allowed("other", ip("10.21.3.4")));
        assert!(policy.address_allowed("other", ip("fd12::1")));
        assert!(!policy.address_allowed("other", ip("fd13::1")));
        assert!(policy.address_allowed("other", ip("1.1.1.1")));
        assert!(EgressPolicy::new(&["10.0.0.0/33".to_owned()], false).is_err());
        assert!(EgressPolicy::new(&["bad host!".to_owned()], false).is_err());
        assert!(EgressPolicy::new(&["x/y".to_owned()], false).is_err());
    }

    #[test]
    fn base_urls_are_https_without_extra_parts() {
        let policy = EgressPolicy::new(&["localhost".to_owned()], false).unwrap();
        assert_eq!(
            policy
                .check_base_url("https://openrouter.ai/api/v1/")
                .unwrap()
                .as_str(),
            "https://openrouter.ai/api/v1"
        );
        for (text, error) in [
            ("http://openrouter.ai/api/v1", EgressError::PlainHttp),
            ("http://localhost:4000/v1", EgressError::PlainHttp),
            ("https://user:pw@openrouter.ai/v1", EgressError::ExtraParts),
            ("https://openrouter.ai/v1?key=x", EgressError::ExtraParts),
            ("https://openrouter.ai/v1#x", EgressError::ExtraParts),
            ("ftp://openrouter.ai/v1", EgressError::NotAUrl),
            ("not a url", EgressError::NotAUrl),
            ("file:///etc/passwd", EgressError::NotAUrl),
        ] {
            assert_eq!(policy.check_base_url(text).err(), Some(error), "{text}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_BASE_URL_LEN));
        assert_eq!(
            policy.check_base_url(&long).err(),
            Some(EgressError::TooLong)
        );
        // Local mode reaches an allowlisted host over http, and no other.
        let local = EgressPolicy::new(&["localhost".to_owned()], true).unwrap();
        assert!(local.check_base_url("http://localhost:4000/v1").is_ok());
        assert_eq!(
            local.check_base_url("http://example.com/v1").err(),
            Some(EgressError::PlainHttp)
        );
    }

    #[test]
    fn a_base_url_may_fill_its_length_limit_exactly() {
        let policy = EgressPolicy::default();
        let of_length = |len: usize| {
            let start = "https://example.com/";
            format!("{start}{}", "a".repeat(len - start.len()))
        };
        let longest = of_length(2_048);
        assert_eq!(policy.check_base_url(&longest).unwrap().as_str(), longest);
        assert_eq!(
            policy.check_base_url(&of_length(2_049)).err(),
            Some(EgressError::TooLong)
        );
    }

    #[test]
    fn a_user_or_a_password_alone_is_refused() {
        let policy = EgressPolicy::default();
        for text in [
            "https://user@openrouter.ai/v1",
            "https://:pw@openrouter.ai/v1",
        ] {
            assert_eq!(
                policy.check_base_url(text).err(),
                Some(EgressError::ExtraParts),
                "{text}"
            );
        }
    }

    #[test]
    fn an_allowlisted_network_is_no_longer_than_its_address() {
        for entry in ["10.0.0.0/33", "fd12::/129"] {
            assert_eq!(
                EgressPolicy::new(&[entry.to_owned()], false),
                Err(InvalidAllowlist),
                "{entry}"
            );
        }
        let policy =
            EgressPolicy::new(&["10.0.0.5/32".to_owned(), "fd12::5/128".to_owned()], false)
                .unwrap();
        assert!(policy.address_allowed("other", ip("10.0.0.5")));
        assert!(!policy.address_allowed("other", ip("10.0.0.6")));
        assert!(policy.address_allowed("other", ip("fd12::5")));
        assert!(!policy.address_allowed("other", ip("fd12::6")));
    }
}
