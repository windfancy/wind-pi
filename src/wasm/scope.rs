//! Target authorization and generic resource policy for component host calls.
//!
//! Default is loopback only. Public or private targets must be explicitly
//! allowlisted on the command line.

#[derive(Debug, Clone, Copy, Default)]
pub struct ComponentLimit {
    pub instances: usize,
    pub memory_mb: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Scope {
    pub allow_any: bool,
    pub allow_private: bool,
    pub allow_hosts: Vec<String>,
    pub proxies: Vec<String>,
    pub read_roots: Vec<std::path::PathBuf>,
    pub listen_any: bool,
    pub net_probe: Option<String>,
    pub component_limits: std::collections::HashMap<String, ComponentLimit>,
}

impl Scope {
    pub fn allows(&self, host: &str) -> bool {
        if self.allow_any {
            return true;
        }
        let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
        if self
            .allow_hosts
            .iter()
            .any(|pattern| host_matches(&host, pattern))
        {
            return true;
        }
        if is_loopback(&host) {
            return true;
        }
        self.allow_private && is_private_ip(&host)
    }
}

fn host_matches(host: &str, pattern: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    if let Some((network, prefix)) = pattern.split_once('/')
        && let (Ok(network), Ok(address), Ok(prefix)) = (
            network.parse::<std::net::IpAddr>(),
            host.parse::<std::net::IpAddr>(),
            prefix.parse::<u8>(),
        )
    {
        return cidr_contains(network, prefix, address);
    }
    if let Some(suffix) = pattern.strip_prefix("*.") {
        return host == suffix || host.ends_with(&format!(".{suffix}"));
    }
    host == pattern
}

fn cidr_contains(network: std::net::IpAddr, prefix: u8, address: std::net::IpAddr) -> bool {
    match (network, address) {
        (std::net::IpAddr::V4(network), std::net::IpAddr::V4(address)) => {
            if prefix > 32 {
                return false;
            }
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(network) & mask) == (u32::from(address) & mask)
        }
        (std::net::IpAddr::V6(network), std::net::IpAddr::V6(address)) => {
            if prefix > 128 {
                return false;
            }
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(network) & mask) == (u128::from(address) & mask)
        }
        _ => false,
    }
}

fn is_loopback(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

fn is_private_ip(host: &str) -> bool {
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_private() || ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => {
            let segments = ip.segments();
            ip.is_loopback()
                || (segments[0] & 0xfe00) == 0xfc00
                || (segments[0] & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_allows_only_loopback() {
        let scope = Scope::default();
        assert!(scope.allows("127.0.0.1"));
        assert!(scope.allows("localhost"));
        assert!(!scope.allows("10.0.0.1"));
        assert!(!scope.allows("example.com"));
    }

    #[test]
    fn allowlist_and_wildcards_match() {
        let scope = Scope {
            allow_hosts: vec!["*.example.com".into(), "10.0.0.5".into()],
            ..Scope::default()
        };
        assert!(scope.allows("api.example.com"));
        assert!(scope.allows("example.com"));
        assert!(scope.allows("10.0.0.5"));
        assert!(!scope.allows("10.0.0.6"));
    }

    #[test]
    fn cidr_and_ipv6_allowlist() {
        let scope = Scope {
            allow_hosts: vec!["192.168.1.0/24".into(), "2001:db8::/32".into()],
            ..Scope::default()
        };
        assert!(scope.allows("192.168.1.42"));
        assert!(!scope.allows("192.168.2.1"));
        assert!(scope.allows("2001:db8::1"));
        assert!(!scope.allows("2001:db9::1"));
    }

    #[test]
    fn ipv6_loopback_and_private() {
        assert!(Scope::default().allows("::1"));
        let private = Scope {
            allow_private: true,
            ..Scope::default()
        };
        assert!(private.allows("fd00::1"));
        assert!(private.allows("fe80::1"));
    }

    #[test]
    fn private_and_any_flags() {
        let private = Scope {
            allow_private: true,
            ..Scope::default()
        };
        assert!(private.allows("192.168.1.10"));
        assert!(!private.allows("8.8.8.8"));
        let any = Scope {
            allow_any: true,
            ..Scope::default()
        };
        assert!(any.allows("8.8.8.8"));
    }
}
