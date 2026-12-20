//! The egress broker sits between a body and the network.
//!
//! All outbound traffic from the agent (HTTP and browser) goes through it. The
//! broker checks the destination against an allow-list, injects credentials
//! resolved from [`SecretRef`]s at request time, and records the destination in
//! the log. Secret values never enter the body, the log or any snapshot.

use habitat_core::SecretRef;

pub mod proxy;
pub use proxy::{Proxy, ProxyConfig, Secret};

/// Policy deciding which hosts an agent may reach.
#[derive(Debug, Clone, Default)]
pub struct EgressPolicy {
    allowed_hosts: Vec<String>,
    any: bool,
    registries_only: bool,
}

impl EgressPolicy {
    /// Creates a policy that allows only the given hosts.
    pub fn allow(hosts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let allowed_hosts: Vec<String> = hosts.into_iter().map(Into::into).collect();
        let any = allowed_hosts.iter().any(|h| h == "*");
        Self {
            allowed_hosts,
            any,
            registries_only: false,
        }
    }

    /// Exact package registry endpoints. The proxy accepts only CONNECT on port 443.
    pub fn package_registries() -> Self {
        let mut policy = Self::allow([
            "pypi.org",
            "files.pythonhosted.org",
            "registry.npmjs.org",
            "index.crates.io",
            "static.crates.io",
            "crates.io",
        ]);
        policy.registries_only = true;
        policy
    }

    /// Creates a policy that allows every host. Requests are still logged.
    pub fn any() -> Self {
        Self::allow(["*"])
    }

    /// Whether every host is allowed.
    pub fn allows_any(&self) -> bool {
        self.any
    }

    /// The hosts allowed, as given.
    pub fn hosts(&self) -> &[String] {
        &self.allowed_hosts
    }

    /// Returns true if the host is allowed, exactly or as a subdomain.
    pub fn permits(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if self.registries_only {
            return self.allowed_hosts.contains(&host);
        }
        self.any
            || self
                .allowed_hosts
                .iter()
                .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
    }
}

/// Resolves secret references to values at request time.
pub trait SecretResolver {
    /// Returns the secret value, or `None` if it is unknown or revoked.
    fn resolve(&self, secret: &SecretRef) -> Option<String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_allows_listed_hosts_and_their_subdomains_only() {
        let policy = EgressPolicy::allow(["github.com"]);
        assert!(policy.permits("github.com"));
        assert!(policy.permits("api.github.com"));
        assert!(!policy.permits("evilgithub.com"));
        assert!(!policy.permits("example.com"));
    }
}
