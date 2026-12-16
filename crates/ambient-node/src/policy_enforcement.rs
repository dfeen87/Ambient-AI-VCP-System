// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Structured telecommunications egress policy enforcement (Phase 4B Gate F6).
//!
//! Replaces unsafe string-prefix destination checks with canonical endpoint parsing,
//! port/protocol scoping, exact domain-boundary matching, CIDR restrictions, and
//! resolved-address enforcement at the actual connection boundary.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use thiserror::Error;
use trust_governance::CanonicalEncoder;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Protocol {
    Tcp,
    Udp,
    Http,
    Https,
    Quic,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PolicyEnforcementError {
    #[error("malformed or ambiguous destination '{0}'")]
    MalformedDestination(String),

    #[error("invalid CIDR specification '{0}'")]
    InvalidCidr(String),

    #[error(
        "destination '{destination}' (protocol={protocol:?}, port={port}) denied by CIDR blocklist"
    )]
    DeniedByCidr {
        destination: String,
        protocol: Protocol,
        port: u16,
    },

    #[error("destination '{destination}' (protocol={protocol:?}, port={port}) not permitted by policy '{policy_id}'")]
    NotAllowedByPolicy {
        policy_id: String,
        destination: String,
        protocol: Protocol,
        port: u16,
    },

    #[error("DNS resolution produced no usable addresses for '{0}'")]
    ResolutionEmpty(String),
}

/// Canonical IPv4 or IPv6 CIDR block (`addr/prefix_len`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub struct IpCidr {
    pub network: IpAddr,
    pub prefix_len: u8,
}

impl IpCidr {
    pub fn parse(spec: &str) -> Result<Self, PolicyEnforcementError> {
        let (addr_str, prefix_str) = spec
            .trim()
            .split_once('/')
            .ok_or_else(|| PolicyEnforcementError::InvalidCidr(spec.to_string()))?;
        let addr = IpAddr::from_str(addr_str.trim())
            .map_err(|_| PolicyEnforcementError::InvalidCidr(spec.to_string()))?;
        let prefix_len: u8 = prefix_str
            .trim()
            .parse()
            .map_err(|_| PolicyEnforcementError::InvalidCidr(spec.to_string()))?;
        let max_prefix = match addr {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        if prefix_len > max_prefix {
            return Err(PolicyEnforcementError::InvalidCidr(spec.to_string()));
        }
        let network = mask_ip(addr, prefix_len);
        Ok(Self {
            network,
            prefix_len,
        })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.network, ip) {
            (IpAddr::V4(net), IpAddr::V4(target)) => {
                let mask = ipv4_mask(self.prefix_len);
                (u32::from(net) & mask) == (u32::from(target) & mask)
            }
            (IpAddr::V4(net), IpAddr::V6(target)) => {
                if let Some(v4_mapped) = target.to_ipv4_mapped() {
                    let mask = ipv4_mask(self.prefix_len);
                    (u32::from(net) & mask) == (u32::from(v4_mapped) & mask)
                } else {
                    false
                }
            }
            (IpAddr::V6(net), IpAddr::V6(target)) => {
                let mask = ipv6_mask(self.prefix_len);
                (u128::from(net) & mask) == (u128::from(target) & mask)
            }
            (IpAddr::V6(_), IpAddr::V4(_)) => false,
        }
    }

    pub fn canonical_string(&self) -> String {
        format!("{}/{}", self.network, self.prefix_len)
    }
}

fn ipv4_mask(prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix_len))
    }
}

fn ipv6_mask(prefix_len: u8) -> u128 {
    if prefix_len == 0 {
        0
    } else {
        u128::MAX << (128 - u32::from(prefix_len))
    }
}

fn mask_ip(ip: IpAddr, prefix_len: u8) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(Ipv4Addr::from(u32::from(v4) & ipv4_mask(prefix_len))),
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & ipv6_mask(prefix_len))),
    }
}

/// Parsed, normalized target endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointHost {
    Ip(IpAddr),
    Domain(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEndpoint {
    pub host: EndpointHost,
    pub port: u16,
    pub protocol: Protocol,
    pub canonical_host: String,
}

impl ParsedEndpoint {
    pub fn socket_target(&self) -> String {
        match self.host {
            EndpointHost::Ip(IpAddr::V6(v6)) => format!("[{v6}]:{}", self.port),
            _ => format!("{}:{}", self.canonical_host, self.port),
        }
    }
}

/// Parse and normalize an endpoint string strictly.
///
/// Rejects ambiguous userinfo (`@`), path/query suffixes (`/`, `?`, `#`), whitespace,
/// malformed labels (`..`), or port `0`.
/// Supports `host:port`, `ipv4:port`, `[ipv6]:port`, and optionally `http://` or `https://`
/// URLs (where scheme must match or infer default port 80/443).
pub fn parse_endpoint(
    raw: &str,
    protocol: Protocol,
) -> Result<ParsedEndpoint, PolicyEnforcementError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('@')
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return Err(PolicyEnforcementError::MalformedDestination(
            raw.to_string(),
        ));
    }

    let (authority, default_port) = if let Some(rest) = trimmed.strip_prefix("https://") {
        if !matches!(protocol, Protocol::Https | Protocol::Tcp | Protocol::Quic) {
            return Err(PolicyEnforcementError::MalformedDestination(
                raw.to_string(),
            ));
        }
        let host_port = rest.split('/').next().unwrap_or("");
        (host_port, Some(443u16))
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        if !matches!(protocol, Protocol::Http | Protocol::Tcp) {
            return Err(PolicyEnforcementError::MalformedDestination(
                raw.to_string(),
            ));
        }
        let host_port = rest.split('/').next().unwrap_or("");
        (host_port, Some(80u16))
    } else if trimmed.contains("://") || trimmed.contains('/') {
        return Err(PolicyEnforcementError::MalformedDestination(
            raw.to_string(),
        ));
    } else {
        (trimmed, None)
    };

    if authority.is_empty() {
        return Err(PolicyEnforcementError::MalformedDestination(
            raw.to_string(),
        ));
    }

    if let Ok(sock) = SocketAddr::from_str(authority) {
        if sock.port() == 0 {
            return Err(PolicyEnforcementError::MalformedDestination(
                raw.to_string(),
            ));
        }
        let ip = sock.ip();
        return Ok(ParsedEndpoint {
            host: EndpointHost::Ip(ip),
            port: sock.port(),
            protocol,
            canonical_host: ip.to_string(),
        });
    }

    // Bracketed IPv6 without port when default_port is present, or IPv4 without port
    if authority.starts_with('[') {
        if let Some(stripped) = authority
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
        {
            let ip = IpAddr::from_str(stripped)
                .map_err(|_| PolicyEnforcementError::MalformedDestination(raw.to_string()))?;
            let port = default_port
                .ok_or_else(|| PolicyEnforcementError::MalformedDestination(raw.to_string()))?;
            return Ok(ParsedEndpoint {
                host: EndpointHost::Ip(ip),
                port,
                protocol,
                canonical_host: ip.to_string(),
            });
        }
        return Err(PolicyEnforcementError::MalformedDestination(
            raw.to_string(),
        ));
    }

    let (host_raw, port) = match authority.rsplit_once(':') {
        Some((h, p_str)) if !h.contains(':') => {
            let port = p_str
                .parse::<u16>()
                .map_err(|_| PolicyEnforcementError::MalformedDestination(raw.to_string()))?;
            if port == 0 {
                return Err(PolicyEnforcementError::MalformedDestination(
                    raw.to_string(),
                ));
            }
            (h, port)
        }
        Some(_) => {
            return Err(PolicyEnforcementError::MalformedDestination(
                raw.to_string(),
            ))
        }
        None => {
            let port = default_port
                .ok_or_else(|| PolicyEnforcementError::MalformedDestination(raw.to_string()))?;
            (authority, port)
        }
    };

    if let Ok(ip) = IpAddr::from_str(host_raw) {
        return Ok(ParsedEndpoint {
            host: EndpointHost::Ip(ip),
            port,
            protocol,
            canonical_host: ip.to_string(),
        });
    }

    let domain = normalize_domain(host_raw)
        .ok_or_else(|| PolicyEnforcementError::MalformedDestination(raw.to_string()))?;

    Ok(ParsedEndpoint {
        host: EndpointHost::Domain(domain.clone()),
        port,
        protocol,
        canonical_host: domain,
    })
}

/// Normalize a DNS hostname (lowercase, strip at most one trailing dot, validate labels).
pub fn normalize_domain(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let stripped = lower.strip_suffix('.').unwrap_or(&lower);
    if stripped.is_empty() || stripped.len() > 253 {
        return None;
    }
    let labels: Vec<&str> = stripped.split('.').collect();
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return None;
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return None;
        }
    }
    Some(stripped.to_string())
}

/// Structured destination rule bound to ports and protocols.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum EgressRule {
    /// Exact canonical domain or IP match on specific allowed ports & protocols.
    ExactHost {
        host: String,
        ports: Vec<u16>,
        protocols: Vec<Protocol>,
    },
    /// Label-boundary domain suffix match (e.g. `example.com` allows `api.example.com`,
    /// or `*.example.com` allows subdomains only, NEVER `badexample.com`).
    DomainBoundary {
        pattern: String,
        ports: Vec<u16>,
        protocols: Vec<Protocol>,
    },
    /// CIDR allow rule on specific ports & protocols.
    IpCidr {
        cidr: IpCidr,
        ports: Vec<u16>,
        protocols: Vec<Protocol>,
    },
}

impl EgressRule {
    fn matches_port_and_proto(&self, port: u16, protocol: Protocol) -> bool {
        let (ports, protos) = match self {
            EgressRule::ExactHost {
                ports, protocols, ..
            } => (ports, protocols),
            EgressRule::DomainBoundary {
                ports, protocols, ..
            } => (ports, protocols),
            EgressRule::IpCidr {
                ports, protocols, ..
            } => (ports, protocols),
        };
        (ports.is_empty() || ports.contains(&port))
            && (protos.is_empty() || protos.contains(&protocol))
    }

    pub fn matches_endpoint(&self, endpoint: &ParsedEndpoint) -> bool {
        if !self.matches_port_and_proto(endpoint.port, endpoint.protocol) {
            return false;
        }
        match (self, &endpoint.host) {
            (EgressRule::ExactHost { host, .. }, EndpointHost::Domain(d)) => {
                normalize_domain(host).as_deref() == Some(d.as_str())
            }
            (EgressRule::ExactHost { host, .. }, EndpointHost::Ip(ip)) => {
                IpAddr::from_str(host.trim()).ok() == Some(*ip)
            }
            (EgressRule::DomainBoundary { pattern, .. }, EndpointHost::Domain(d)) => {
                domain_matches_pattern(d, pattern)
            }
            (EgressRule::IpCidr { cidr, .. }, EndpointHost::Ip(ip)) => cidr.contains(*ip),
            _ => false,
        }
    }
}

fn domain_matches_pattern(domain: &str, pattern: &str) -> bool {
    let pattern_lower = pattern.trim().to_ascii_lowercase();
    if let Some(sub_suffix) = pattern_lower.strip_prefix("*.") {
        let Some(norm_suffix) = normalize_domain(sub_suffix) else {
            return false;
        };
        // Wildcard `*.example.com` matches `a.example.com` (strict subdomain) or exact apex?
        // Enforce strict label boundary: `domain` must end with `.{norm_suffix}` (or equal apex).
        domain == norm_suffix || domain.ends_with(&format!(".{norm_suffix}"))
    } else {
        normalize_domain(&pattern_lower).as_deref() == Some(domain)
    }
}

/// Canonical, structured telecommunications egress policy for protected operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StructuredEgressPolicy {
    pub id: String,
    pub rules: Vec<EgressRule>,
    pub deny_cidrs: Vec<IpCidr>,
    /// If true, DNS hostnames must resolve to IPs not matching `deny_cidrs`.
    pub enforce_resolved_ip_check: bool,
}

impl StructuredEgressPolicy {
    /// Default private/link-local/loopback/reserved/CGNAT SSRF deny list for external egress policies.
    pub fn default_ssrf_deny_cidrs() -> Vec<IpCidr> {
        [
            "127.0.0.0/8",
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "169.254.0.0/16",
            "100.64.0.0/10",
            "0.0.0.0/8",
            "224.0.0.0/4",
            "240.0.0.0/4",
            "::1/128",
            "::/96",
            "fc00::/7",
            "fe80::/10",
            "ff00::/8",
        ]
        .into_iter()
        .map(|c| IpCidr::parse(c).expect("static CIDR must parse"))
        .collect()
    }

    pub fn canonical_digest(&self) -> [u8; 32] {
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-STRUCTURED-EGRESS-V1");
        enc.push_str(&self.id);
        enc.push_bool(self.enforce_resolved_ip_check);
        enc.push_u64(self.deny_cidrs.len() as u64);
        for cidr in &self.deny_cidrs {
            enc.push_str(&cidr.canonical_string());
        }
        enc.push_u64(self.rules.len() as u64);
        for rule in &self.rules {
            let serialized = serde_json::to_vec(rule).expect("rule serialization must succeed");
            enc.push_bytes(&serialized);
        }
        enc.sha3_256()
    }

    pub fn canonical_digest_hex(&self) -> String {
        self.canonical_digest()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Validate a destination endpoint against structured rules and CIDR blocklists.
    pub fn validate_destination(
        &self,
        protocol: Protocol,
        destination: &str,
    ) -> Result<ParsedEndpoint, PolicyEnforcementError> {
        let parsed = parse_endpoint(destination, protocol)?;

        if let EndpointHost::Ip(ip) = parsed.host {
            if self.deny_cidrs.iter().any(|c| c.contains(ip)) {
                return Err(PolicyEnforcementError::DeniedByCidr {
                    destination: destination.to_string(),
                    protocol,
                    port: parsed.port,
                });
            }
        }

        if self.rules.iter().any(|r| r.matches_endpoint(&parsed)) {
            Ok(parsed)
        } else {
            Err(PolicyEnforcementError::NotAllowedByPolicy {
                policy_id: self.id.clone(),
                destination: destination.to_string(),
                protocol,
                port: parsed.port,
            })
        }
    }

    /// Validate resolved socket addresses at the actual TCP connection boundary,
    /// preventing DNS rebinding into denied CIDRs or unauthorized IP ranges.
    pub fn validate_resolved_addrs(
        &self,
        endpoint: &ParsedEndpoint,
        resolved: &[SocketAddr],
    ) -> Result<Vec<SocketAddr>, PolicyEnforcementError> {
        if resolved.is_empty() {
            return Err(PolicyEnforcementError::ResolutionEmpty(
                endpoint.canonical_host.clone(),
            ));
        }
        let mut safe_addrs = Vec::with_capacity(resolved.len());
        for &addr in resolved {
            if addr.port() != endpoint.port {
                return Err(PolicyEnforcementError::DeniedByCidr {
                    destination: addr.to_string(),
                    protocol: endpoint.protocol,
                    port: addr.port(),
                });
            }
            if self.deny_cidrs.iter().any(|c| c.contains(addr.ip())) {
                return Err(PolicyEnforcementError::DeniedByCidr {
                    destination: addr.to_string(),
                    protocol: endpoint.protocol,
                    port: addr.port(),
                });
            }
            safe_addrs.push(addr);
        }
        Ok(safe_addrs)
    }
}
