//! Target authorization for component host calls.
//!
//! Default is loopback only. Public or private targets must be explicitly
//! allowlisted on the command line.

#[derive(Debug, Clone, Default)]
pub struct Scope {
    pub allow_any: bool,
    pub allow_private: bool,
    pub allow_hosts: Vec<String>,
}

impl Scope {
    pub fn allows(&self, host: &str) -> bool {
        if self.allow_any {
            return true;
        }
        let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
        if self.allow_hosts.iter().any(|pattern| host_matches(&host, pattern)) {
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
    if let Some(suffix) = pattern.strip_prefix("*.") {
        return host == suffix || host.ends_with(&format!(".{suffix}"));
    }
    host == pattern
}

fn is_loopback(host: &str) -> bool {
    host == "localhost" || host == "::1" || host.starts_with("127.")
}

fn is_private_ip(host: &str) -> bool {
    let Ok(ip) = host.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    ip.is_private() || ip.is_link_local()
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
