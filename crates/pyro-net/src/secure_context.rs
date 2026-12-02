//! Secure Contexts "potentially trustworthy" origins and URLs
//! (<https://w3c.github.io/webappsec-secure-contexts/#potentially-trustworthy-origin>).

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;
use url::{Host, Origin, Url};

/// Local Network Access IP address space (<https://wicg.github.io/local-network-access/#ip-address-space>).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IpAddressSpace {
    Loopback,
    Local,
    Public,
}

impl IpAddressSpace {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "loopback" => Some(Self::Loopback),
            "local" => Some(Self::Local),
            "public" => Some(Self::Public),
            _ => None,
        }
    }
}

fn address_space_overrides() -> &'static [(u16, IpAddressSpace)] {
    static OVERRIDES: OnceLock<Vec<(u16, IpAddressSpace)>> = OnceLock::new();
    OVERRIDES.get_or_init(|| {
        if std::env::var_os("PYRO_TEST_APIS").is_none() {
            return Vec::new();
        }
        let Ok(raw) = std::env::var("PYRO_IP_ADDRESS_SPACE_OVERRIDES") else {
            return Vec::new();
        };
        raw.split(',')
            .filter_map(|entry| {
                let (port, space) = entry.trim().split_once('=')?;
                Some((port.trim().parse::<u16>().ok()?, IpAddressSpace::parse(space.trim())?))
            })
            .collect()
    })
}

fn has_loopback_host_resolver_override() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        std::env::var_os("PYRO_TEST_APIS").is_some()
            && std::env::var("PYRO_HOST_RESOLVER_RULES").is_ok_and(|v| v.contains("127.0.0.1"))
    })
}

fn is_local_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || (a == 100 && (64..=127).contains(&b))
}

fn is_local_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return v4.is_loopback() || is_local_ipv4(v4);
    }
    ip.is_unspecified()
        || (ip.segments()[0] & 0xfe00) == 0xfc00
        || (ip.segments()[0] & 0xffc0) == 0xfe80
}

/// Classifies `url` into its Local Network Access [`IpAddressSpace`].
pub fn ip_address_space_of(url: &Url) -> IpAddressSpace {
    if let Some(port) = url.port_or_known_default() {
        if let Some((_, space)) = address_space_overrides().iter().find(|(p, _)| *p == port) {
            return *space;
        }
    }
    match url.host() {
        Some(Host::Ipv4(ip)) => {
            if ip.is_loopback() {
                IpAddressSpace::Loopback
            } else if is_local_ipv4(ip) {
                IpAddressSpace::Local
            } else {
                IpAddressSpace::Public
            }
        }
        Some(Host::Ipv6(ip)) => {
            if ip == Ipv6Addr::LOCALHOST || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()) {
                IpAddressSpace::Loopback
            } else if is_local_ipv6(ip) {
                IpAddressSpace::Local
            } else {
                IpAddressSpace::Public
            }
        }
        Some(Host::Domain(name)) => {
            let name = name.strip_suffix('.').unwrap_or(name);
            if name.eq_ignore_ascii_case("localhost")
                || (name.len() > ".localhost".len()
                    && name[name.len() - ".localhost".len()..].eq_ignore_ascii_case(".localhost"))
                || has_loopback_host_resolver_override()
            {
                IpAddressSpace::Loopback
            } else {
                IpAddressSpace::Public
            }
        }
        None => IpAddressSpace::Public,
    }
}

/// The permission name required for a request from `source` to `target` under Local Network Access,
/// or `None` if no LNA permission is needed.
pub fn required_lna_permission(source: IpAddressSpace, target: IpAddressSpace) -> Option<&'static str> {
    match (source, target) {
        (IpAddressSpace::Public, IpAddressSpace::Local) => Some("local-network"),
        (IpAddressSpace::Public, IpAddressSpace::Loopback) => Some("loopback-network"),
        _ => None,
    }
}

/// Whether `origin` is potentially trustworthy: `https`/`wss`, a loopback
/// host (127.0.0.0/8, `[::1]`) or a `localhost` name (`localhost` and
/// `*.localhost`, which browsers resolve to loopback) of any scheme. An
/// opaque origin is not; see [`is_potentially_trustworthy_url`] for `file:`.
pub fn is_potentially_trustworthy_origin(origin: &Origin) -> bool {
    let Origin::Tuple(scheme, host, _) = origin else { return false };
    if scheme == "https" || scheme == "wss" {
        return true;
    }
    match host {
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => *ip == Ipv6Addr::LOCALHOST,
        Host::Domain(name) => {
            let name = name.strip_suffix('.').unwrap_or(name);
            name.eq_ignore_ascii_case("localhost")
                || name.len() > ".localhost".len()
                    && name[name.len() - ".localhost".len()..].eq_ignore_ascii_case(".localhost")
        }
    }
}

/// "Is url potentially trustworthy?": `about:blank`, `about:srcdoc` and
/// `data:` URLs are, `file:` URLs are (their origin is opaque here), and any
/// other URL is when its origin is ([`is_potentially_trustworthy_origin`];
/// a `blob:` URL's origin is its creator's).
pub fn is_potentially_trustworthy_url(url: &Url) -> bool {
    match url.scheme() {
        "about" => matches!(url.path(), "blank" | "srcdoc"),
        "data" | "file" => true,
        _ => is_potentially_trustworthy_origin(&url.origin()),
    }
}

/// What the client does with an `http:` request hop under an [`InsecurePolicy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InsecureStep {
    Allow,
    /// Change the scheme to `https` (Upgrade Insecure Requests, or Mixed Content's image/audio/video autoupgrade).
    Upgrade,
    Block,
}

/// Upgrade Insecure Requests §3.1 and Mixed Content §4.4 / §4.1 for one hop whose URL is `http:`.
pub(crate) fn insecure_step(
    policy: crate::request::InsecurePolicy,
    destination: crate::request::Destination,
    is_imageset: bool,
    url: &Url,
) -> InsecureStep {
    use crate::request::Destination;
    if url.scheme() != "http" || destination == Destination::Document {
        return InsecureStep::Allow;
    }
    if policy.upgrade {
        return InsecureStep::Upgrade;
    }
    if policy.prohibits_mixed && !is_potentially_trustworthy_url(url) {
        if is_imageset {
            return InsecureStep::Block;
        }
        return match destination {
            Destination::Image | Destination::Audio | Destination::Video => InsecureStep::Upgrade,
            _ => InsecureStep::Block,
        };
    }
    InsecureStep::Allow
}

/// Whether `url` will be upgraded from `http:` to `https:` by Upgrade Insecure Requests or Mixed
/// Content autoupgrade.
pub fn should_upgrade_insecure(
    policy: crate::request::InsecurePolicy,
    destination: crate::request::Destination,
    is_imageset: bool,
    url: &Url,
) -> bool {
    insecure_step(policy, destination, is_imageset, url) == InsecureStep::Upgrade
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trustworthy(url: &str) -> bool {
        is_potentially_trustworthy_url(&Url::parse(url).unwrap())
    }

    #[test]
    fn potentially_trustworthy_urls() {
        for url in [
            "https://example.com/",
            "wss://example.com/",
            "http://localhost:3000/",
            "http://LOCALHOST/",
            "http://app.localhost:3000/x",
            "http://a.b.localhost./",
            "http://127.0.0.1/",
            "http://127.0.0.2:8080/",
            "http://127.255.255.254/",
            "http://[::1]:4000/",
            "ws://localhost/",
            "file:///tmp/a.html",
            "about:blank",
            "about:srcdoc",
            "data:text/html,x",
            "blob:https://example.com/0f0e",
        ] {
            assert!(trustworthy(url), "{url}");
        }
        for url in [
            "http://example.com/",
            "http://localhost.evil.test/",
            "http://127.0.0.1.nip.io/",
            "http://notlocalhost/",
            "http://.localhost.example/",
            "http://128.0.0.1/",
            "http://[::2]/",
            "ws://example.com/",
            "about:config",
            "blob:http://example.com/0f0e",
        ] {
            assert!(!trustworthy(url), "{url}");
        }
    }

    #[test]
    fn insecure_steps() {
        use crate::request::{Destination, InsecurePolicy};
        let http = Url::parse("http://example.test/").unwrap();
        let local = Url::parse("http://localhost/").unwrap();
        let mixed = InsecurePolicy { prohibits_mixed: true, upgrade: false };
        let upgrade = InsecurePolicy { prohibits_mixed: false, upgrade: true };
        assert_eq!(insecure_step(InsecurePolicy::default(), Destination::Fetch, false, &http), InsecureStep::Allow);
        assert_eq!(insecure_step(mixed, Destination::Fetch, false, &http), InsecureStep::Block);
        assert_eq!(insecure_step(mixed, Destination::Image, false, &http), InsecureStep::Upgrade);
        assert_eq!(insecure_step(mixed, Destination::Image, true, &http), InsecureStep::Block);
        assert_eq!(insecure_step(mixed, Destination::Fetch, false, &local), InsecureStep::Allow);
        assert_eq!(insecure_step(mixed, Destination::Document, false, &http), InsecureStep::Allow);
        assert_eq!(insecure_step(upgrade, Destination::Script, false, &http), InsecureStep::Upgrade);
        assert_eq!(insecure_step(upgrade, Destination::Image, true, &http), InsecureStep::Upgrade);
        assert_eq!(insecure_step(upgrade, Destination::Document, false, &http), InsecureStep::Allow);
    }
}
