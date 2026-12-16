// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

pub use crate::policy_enforcement::{
    parse_endpoint, EgressRule, IpCidr, ParsedEndpoint, PolicyEnforcementError, Protocol,
    StructuredEgressPolicy,
};
use ring::signature::{self, KeyPair};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trust_governance::{
    AuthenticatedGovernanceSnapshot, CanonicalEncoder, CredentialEnrollment, GovernanceError,
    HybridAuthError, HybridKeyPair, HybridSignatureBundle, Permission, SecurityProfile,
    TrustRegistry, DOMAIN_HYBRID_PEER_SYNC_V1, DOMAIN_HYBRID_SESSION_LEASE_V1,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLeaseClaims {
    pub session_id: String,
    pub egress_policy_id: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub max_duration_secs: u64,
    pub max_bandwidth_mbps: u64,
    pub allowed_protocols: Vec<Protocol>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLease {
    pub key_id: String,
    pub claims: SessionLeaseClaims,
    pub signature: Vec<u8>,
}

impl SessionLease {
    pub fn sign(
        key_id: impl Into<String>,
        claims: SessionLeaseClaims,
        key_pair: &signature::Ed25519KeyPair,
    ) -> Self {
        let payload = serde_json::to_vec(&claims).expect("lease claims should serialize");
        let signature = key_pair.sign(&payload).as_ref().to_vec();
        Self {
            key_id: key_id.into(),
            claims,
            signature,
        }
    }

    pub fn verify(&self, verification_key: &[u8], now_epoch_secs: u64) -> bool {
        if now_epoch_secs >= self.claims.expires_at {
            return false;
        }

        let payload = match serde_json::to_vec(&self.claims) {
            Ok(payload) => payload,
            Err(_) => return false,
        };

        signature::UnparsedPublicKey::new(&signature::ED25519, verification_key)
            .verify(&payload, &self.signature)
            .is_ok()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EgressPolicy {
    pub id: String,
    pub allowed_destinations: Vec<String>,
}

/// Canonical SHA3-256 digest of an [`EgressPolicy`] used for contextual session binding
/// and policy version conflict detection.
pub fn egress_policy_canonical_digest(policy: &EgressPolicy) -> [u8; 32] {
    let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-EGRESS-POLICY-V1");
    enc.push_str(&policy.id);
    enc.push_u64(policy.allowed_destinations.len() as u64);
    for dest in &policy.allowed_destinations {
        enc.push_str(dest);
    }
    enc.sha3_256()
}

pub fn egress_policy_canonical_digest_hex(policy: &EgressPolicy) -> String {
    egress_policy_canonical_digest(policy)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Convert a legacy [`EgressPolicy`] into a [`StructuredEgressPolicy`] for strict
/// label-boundary and port/protocol enforcement in protected mode.
///
/// Rejects ambiguous entries that cannot be parsed as a canonical URL, host:port, or CIDR.
pub fn egress_policy_to_structured(
    policy: &EgressPolicy,
) -> Result<StructuredEgressPolicy, &'static str> {
    let mut rules = Vec::new();
    for raw in &policy.allowed_destinations {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.chars().any(char::is_whitespace)
            || trimmed.contains('@')
            || trimmed.contains('?')
            || trimmed.contains('#')
        {
            return Err("malformed or ambiguous destination rule in egress policy");
        }
        if let Ok(cidr) = IpCidr::parse(trimmed) {
            rules.push(EgressRule::IpCidr {
                cidr,
                ports: vec![],
                protocols: vec![],
            });
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
        {
            let default_port = if trimmed.starts_with("https://") {
                443
            } else {
                80
            };
            let proto = if trimmed.starts_with("https://") {
                Protocol::Https
            } else {
                Protocol::Http
            };
            let host_part = rest.split('/').next().unwrap_or("");
            if let Some(wildcard_domain) = host_part.strip_prefix("*.") {
                if crate::policy_enforcement::normalize_domain(wildcard_domain).is_none() {
                    return Err("malformed wildcard domain in egress policy");
                }
                rules.push(EgressRule::DomainBoundary {
                    pattern: host_part.to_string(),
                    ports: vec![default_port],
                    protocols: vec![proto, Protocol::Tcp],
                });
            } else if let Ok(parsed) = parse_endpoint(trimmed, proto) {
                rules.push(EgressRule::ExactHost {
                    host: parsed.canonical_host,
                    ports: vec![parsed.port],
                    protocols: vec![proto, Protocol::Tcp],
                });
            } else {
                return Err("malformed destination rule in egress policy");
            }
            continue;
        }
        if let Some(wildcard_domain) = trimmed.strip_prefix("*.") {
            if crate::policy_enforcement::normalize_domain(wildcard_domain).is_none() {
                return Err("malformed wildcard domain in egress policy");
            }
            rules.push(EgressRule::DomainBoundary {
                pattern: trimmed.to_string(),
                ports: vec![],
                protocols: vec![],
            });
            continue;
        }
        if let Some((host_part, port_part)) = trimmed.rsplit_once(':') {
            if let Ok(port) = port_part.parse::<u16>() {
                if port == 0 {
                    return Err("egress policy rule port must be > 0");
                }
                rules.push(EgressRule::ExactHost {
                    host: host_part.to_string(),
                    ports: vec![port],
                    protocols: vec![],
                });
                continue;
            }
        }
        // Bare hostname or IP without explicit port
        rules.push(EgressRule::ExactHost {
            host: trimmed.to_string(),
            ports: vec![],
            protocols: vec![],
        });
    }

    Ok(StructuredEgressPolicy {
        id: policy.id.clone(),
        rules,
        deny_cidrs: Vec::new(),
        enforce_resolved_ip_check: false,
    })
}

/// Revocation and offline freshness classification (Phase 4B Gate F4).
///
/// Explicitly distinguishes locally known revocations from bounded offline validity
/// windows where remote revocation updates cannot be received during a partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RevocationFreshnessStatus {
    /// Credential is active in the current local epoch and within both `expires_at`
    /// and `offline_freshness_deadline`.
    FreshLocallyVerified,
    /// Credential or session is known locally to be revoked or superseded by epoch change.
    LocallyKnownRevoked,
    /// Offline freshness window elapsed without refreshed governance checkpoint; fail closed.
    OfflineWindowExpiredPartitioned,
}

/// Protected Phase 4B session lease claims bound to subject, audience, service scope,
/// authorization epoch, nonce, bounded offline freshness deadline, and canonical policy digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtectedSessionLeaseClaims {
    pub session_id: String,
    pub subject_node_id: String,
    pub audience: String,
    pub service_scope: String,
    pub egress_policy_id: String,
    pub egress_policy_digest: [u8; 32],
    pub authorization_epoch: u64,
    pub nonce: String,
    pub issued_at: u64,
    pub expires_at: u64,
    /// Maximum timestamp up to which offline operation is permitted without renewed
    /// governance freshness (bounded offline authorization; never claims instant global revocation).
    pub offline_freshness_deadline: u64,
    pub max_duration_secs: u64,
    pub max_bandwidth_mbps: u64,
    pub allowed_protocols: Vec<Protocol>,
}

impl ProtectedSessionLeaseClaims {
    pub fn canonical_payload(&self) -> Vec<u8> {
        let mut enc = CanonicalEncoder::new(DOMAIN_HYBRID_SESSION_LEASE_V1);
        enc.push_str(&self.session_id);
        enc.push_str(&self.subject_node_id);
        enc.push_str(&self.audience);
        enc.push_str(&self.service_scope);
        enc.push_str(&self.egress_policy_id);
        enc.push_bytes(&self.egress_policy_digest);
        enc.push_u64(self.authorization_epoch);
        enc.push_str(&self.nonce);
        enc.push_u64(self.issued_at);
        enc.push_u64(self.expires_at);
        enc.push_u64(self.offline_freshness_deadline);
        enc.push_u64(self.max_duration_secs);
        enc.push_u64(self.max_bandwidth_mbps);
        enc.push_u64(self.allowed_protocols.len() as u64);
        for proto in &self.allowed_protocols {
            enc.push_str(&format!("{proto:?}"));
        }
        enc.finish()
    }
}

/// Protected Phase 4B session lease carrying conjunctive Ed25519 + ML-DSA-65 authorization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtectedSessionLease {
    pub claims: ProtectedSessionLeaseClaims,
    pub signature: HybridSignatureBundle,
}

impl ProtectedSessionLease {
    pub fn sign(
        key_id: impl Into<String>,
        claims: ProtectedSessionLeaseClaims,
        key_pair: &HybridKeyPair,
    ) -> Result<Self, HybridAuthError> {
        let payload = claims.canonical_payload();
        let signature = key_pair.sign_protected(
            key_id,
            claims.authorization_epoch,
            claims.nonce.clone(),
            claims.expires_at,
            &payload,
        )?;
        Ok(Self { claims, signature })
    }

    pub fn verify_with_registry(
        &self,
        registry: &mut TrustRegistry,
        now_epoch_secs: u64,
    ) -> Result<(), &'static str> {
        if self.claims.subject_node_id.is_empty()
            || self.claims.audience.is_empty()
            || self.claims.service_scope.is_empty()
        {
            return Err("protected lease missing subject, audience, or service_scope binding");
        }
        if now_epoch_secs >= self.claims.offline_freshness_deadline {
            return Err("protected lease offline freshness window expired (fail closed)");
        }
        if self.claims.authorization_epoch != registry.current_epoch() {
            return Err("cross-epoch protected lease rejected");
        }
        if self.signature.epoch != self.claims.authorization_epoch
            || self.signature.expires_at != self.claims.expires_at
            || self.signature.nonce != self.claims.nonce
        {
            return Err("lease signature metadata mismatch");
        }
        let payload = self.claims.canonical_payload();
        registry
            .verify_authorized_action(
                &self.signature,
                &payload,
                Permission::AuthorizeSession,
                now_epoch_secs,
            )
            .map(|_| ())
            .map_err(|_| "protected lease authorization failed")
    }
}

#[derive(Debug, Clone)]
pub struct LocalPolicyCache {
    pub allowed_protocols: HashSet<Protocol>,
    pub egress_policies: HashMap<String, EgressPolicy>,
    pub structured_policies: HashMap<String, StructuredEgressPolicy>,
    pub verification_keys: HashMap<String, Vec<u8>>,
    pub lease_metadata: HashMap<String, SessionLeaseClaims>,
    pub security_profile: SecurityProfile,
    pub trust_registry: Option<TrustRegistry>,
    pub applied_sync_digests: HashSet<(u64, String, [u8; 32])>,
    offline_read_only: bool,
}

impl Default for LocalPolicyCache {
    fn default() -> Self {
        Self {
            allowed_protocols: HashSet::new(),
            egress_policies: HashMap::new(),
            structured_policies: HashMap::new(),
            verification_keys: HashMap::new(),
            lease_metadata: HashMap::new(),
            security_profile: SecurityProfile::LegacyClassical,
            trust_registry: None,
            applied_sync_digests: HashSet::new(),
            offline_read_only: false,
        }
    }
}

impl LocalPolicyCache {
    /// Construct a policy cache configured for [`SecurityProfile::ProtectedHybridPq`]
    /// backed by a governed [`TrustRegistry`].
    pub fn new_protected(trust_registry: TrustRegistry) -> Self {
        Self {
            allowed_protocols: HashSet::new(),
            egress_policies: HashMap::new(),
            structured_policies: HashMap::new(),
            verification_keys: HashMap::new(),
            lease_metadata: HashMap::new(),
            security_profile: SecurityProfile::ProtectedHybridPq,
            trust_registry: Some(trust_registry),
            applied_sync_digests: HashSet::new(),
            offline_read_only: false,
        }
    }

    pub fn set_offline_read_only(&mut self, value: bool) {
        self.offline_read_only = value;
    }

    pub fn upsert_egress_policy(&mut self, policy: EgressPolicy) -> Result<(), &'static str> {
        if self.offline_read_only {
            return Err("cache is read-only in offline mode");
        }
        if self.security_profile == SecurityProfile::ProtectedHybridPq {
            let structured = egress_policy_to_structured(&policy)?;
            if let Some(registry) = self.trust_registry.as_mut() {
                let digest_hex = egress_policy_canonical_digest_hex(&policy);
                let epoch = registry.current_epoch();
                registry
                    .reconcile_policy_version(&policy.id, 1, &digest_hex, epoch)
                    .map_err(|_| "policy version conflict in trust registry")?;
            }
            self.structured_policies
                .insert(policy.id.clone(), structured);
        }
        self.egress_policies.insert(policy.id.clone(), policy);
        Ok(())
    }

    /// Upsert a structured telecommunications egress policy with explicit rules and CIDR controls.
    pub fn upsert_structured_policy(
        &mut self,
        policy: StructuredEgressPolicy,
        version: u64,
    ) -> Result<(), &'static str> {
        if self.offline_read_only {
            return Err("cache is read-only in offline mode");
        }
        if let Some(registry) = self.trust_registry.as_mut() {
            let digest_hex = policy.canonical_digest_hex();
            let epoch = registry.current_epoch();
            registry
                .reconcile_policy_version(&policy.id, version, &digest_hex, epoch)
                .map_err(|_| "policy version conflict in trust registry")?;
        }
        self.structured_policies.insert(policy.id.clone(), policy);
        Ok(())
    }

    pub fn upsert_verification_key(
        &mut self,
        key_id: impl Into<String>,
        key: Vec<u8>,
    ) -> Result<(), &'static str> {
        if self.offline_read_only {
            return Err("cache is read-only in offline mode");
        }
        if self.security_profile == SecurityProfile::ProtectedHybridPq {
            return Err("protected profile requires governed TrustRegistry credential admission");
        }
        self.verification_keys.insert(key_id.into(), key);
        Ok(())
    }

    pub fn store_lease_metadata(&mut self, lease: &SessionLease) -> Result<(), &'static str> {
        if self.offline_read_only {
            return Err("cache is read-only in offline mode");
        }
        if self.security_profile == SecurityProfile::ProtectedHybridPq {
            return Err("legacy lease metadata cannot be stored in protected mode");
        }
        self.lease_metadata
            .insert(lease.claims.session_id.clone(), lease.claims.clone());
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditRecord {
    pub event_type: String,
    pub session_id: String,
    pub details: String,
    pub bytes: u64,
    pub at: u64,
    pub prev_hash: String,
    pub hash: String,
}

#[derive(Debug, Clone)]
pub struct PersistentAuditQueue {
    path: PathBuf,
}

impl PersistentAuditQueue {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub fn append(
        &self,
        event_type: impl Into<String>,
        session_id: impl Into<String>,
        details: impl Into<String>,
        bytes: u64,
        at: u64,
    ) -> std::io::Result<AuditRecord> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }

        let prev_hash = self.last_hash().unwrap_or_else(|| "GENESIS".to_string());
        let event_type = event_type.into();
        let session_id = session_id.into();
        let details = details.into();
        let hash = hash_record(&event_type, &session_id, &details, bytes, at, &prev_hash);

        let record = AuditRecord {
            event_type,
            session_id,
            details,
            bytes,
            at,
            prev_hash,
            hash,
        };

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(
            file,
            "{}",
            serde_json::to_string(&record)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?
        )?;
        Ok(record)
    }

    pub fn verify_chain(&self) -> std::io::Result<bool> {
        let records = self.read_all()?;
        let mut prev = "GENESIS".to_string();
        for rec in records {
            let expected = hash_record(
                &rec.event_type,
                &rec.session_id,
                &rec.details,
                rec.bytes,
                rec.at,
                &prev,
            );
            if rec.prev_hash != prev || rec.hash != expected {
                return Ok(false);
            }
            prev = rec.hash;
        }
        Ok(true)
    }

    pub fn read_all(&self) -> std::io::Result<Vec<AuditRecord>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }

        let file = OpenOptions::new().read(true).open(&self.path)?;
        let reader = BufReader::new(file);
        let mut output = Vec::new();

        for line in reader.lines() {
            let line = line?;
            let record: AuditRecord = serde_json::from_str(&line)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
            output.push(record);
        }

        Ok(output)
    }

    pub fn clear(&self) -> std::io::Result<()> {
        if self.path.exists() {
            fs::remove_file(&self.path)?;
        }
        Ok(())
    }

    fn last_hash(&self) -> Option<String> {
        self.read_all()
            .ok()
            .and_then(|records| records.last().map(|r| r.hash.clone()))
    }
}

fn hash_record(
    event_type: &str,
    session_id: &str,
    details: &str,
    bytes: u64,
    at: u64,
    prev_hash: &str,
) -> String {
    let mut hasher = Sha3_256::new();
    hasher.update(event_type.as_bytes());
    hasher.update(session_id.as_bytes());
    hasher.update(details.as_bytes());
    hasher.update(bytes.to_le_bytes());
    hasher.update(at.to_le_bytes());
    hasher.update(prev_hash.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum NodeState {
    OnlineControlPlane,
    OfflineControlPlane,
    NoUpstream,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackhaulPath {
    pub name: String,
    pub is_up: bool,
}

pub trait BackhaulMonitor {
    fn available_paths(&self) -> Vec<BackhaulPath>;
}

#[derive(Debug, Clone)]
pub struct StaticBackhaulMonitor {
    pub paths: Vec<BackhaulPath>,
}

impl BackhaulMonitor for StaticBackhaulMonitor {
    fn available_paths(&self) -> Vec<BackhaulPath> {
        self.paths.clone()
    }
}

#[derive(Debug, Clone)]
pub struct ActiveSession {
    pub lease: SessionLease,
    pub security_profile: SecurityProfile,
    pub signer_key_id: Option<String>,
    pub subject_node_id: Option<String>,
    pub audience: Option<String>,
    pub service_scope: Option<String>,
    pub offline_freshness_deadline: Option<u64>,
    pub authorization_epoch: Option<u64>,
    pub egress_policy_digest: Option<[u8; 32]>,
    pub started_at: u64,
    pub last_heartbeat_at: u64,
    pub bytes_sent: u64,
}

#[derive(Debug)]
pub struct LocalSessionManager {
    pub state: NodeState,
    pub cache: LocalPolicyCache,
    pub audit_queue: PersistentAuditQueue,
    pub node_identity: Option<String>,
    sessions: HashMap<String, ActiveSession>,
}

impl LocalSessionManager {
    pub fn new(cache: LocalPolicyCache, audit_queue: PersistentAuditQueue) -> Self {
        Self {
            state: NodeState::OnlineControlPlane,
            cache,
            audit_queue,
            node_identity: None,
            sessions: HashMap::new(),
        }
    }

    /// Bind this node's local identity for strict audience verification on protected leases.
    pub fn with_node_identity(mut self, node_id: impl Into<String>) -> Self {
        self.node_identity = Some(node_id.into());
        self
    }

    pub fn refresh_state<M: BackhaulMonitor>(
        &mut self,
        control_plane_reachable: bool,
        monitor: &M,
    ) -> NodeState {
        let any_upstream = monitor.available_paths().iter().any(|path| path.is_up);
        let next_state = if !any_upstream {
            NodeState::NoUpstream
        } else if control_plane_reachable {
            NodeState::OnlineControlPlane
        } else {
            NodeState::OfflineControlPlane
        };

        if self.state != next_state {
            let _ = self.audit_queue.append(
                "node_state_transition",
                "node",
                format!("{:?} -> {:?}", self.state, next_state),
                0,
                now_epoch_secs(),
            );
        }

        self.state = next_state.clone();
        self.cache.set_offline_read_only(matches!(
            self.state,
            NodeState::OfflineControlPlane | NodeState::NoUpstream
        ));
        next_state
    }

    pub fn activate_session(&mut self, lease: SessionLease, now: u64) -> Result<(), &'static str> {
        if self.cache.security_profile == SecurityProfile::ProtectedHybridPq {
            return Err(
                "legacy classical session lease rejected under protected hybrid PQ profile",
            );
        }

        let key = self
            .cache
            .verification_keys
            .get(&lease.key_id)
            .ok_or("missing verification key")?;
        if !lease.verify(key, now) {
            return Err("invalid or expired lease");
        }

        let policy = self
            .cache
            .egress_policies
            .get(&lease.claims.egress_policy_id)
            .ok_or("missing egress policy")?;

        if lease
            .claims
            .allowed_protocols
            .iter()
            .any(|protocol| !self.cache.allowed_protocols.contains(protocol))
        {
            return Err("lease protocol exceeds local allowlist");
        }

        if policy.allowed_destinations.is_empty() {
            return Err("egress policy has no destinations");
        }

        self.sessions.insert(
            lease.claims.session_id.clone(),
            ActiveSession {
                lease: lease.clone(),
                security_profile: SecurityProfile::LegacyClassical,
                signer_key_id: Some(lease.key_id.clone()),
                subject_node_id: None,
                audience: None,
                service_scope: None,
                offline_freshness_deadline: None,
                authorization_epoch: None,
                egress_policy_digest: None,
                started_at: now,
                last_heartbeat_at: now,
                bytes_sent: 0,
            },
        );
        let _ = self.audit_queue.append(
            "session_activated",
            lease.claims.session_id,
            "lease accepted",
            0,
            now,
        );
        Ok(())
    }

    /// Activate an offline session under the Phase 4B [`SecurityProfile::ProtectedHybridPq`] profile.
    ///
    /// Enforces:
    /// - Protected profile active (never allows classical-only fallback).
    /// - Conjunctive Ed25519 + ML-DSA-65 verification against a governed [`TrustRegistry`] credential
    ///   with [`Permission::AuthorizeSession`].
    /// - Subject, audience (against `node_identity` if configured), and service scope binding.
    /// - Bounded offline freshness window (`now < offline_freshness_deadline`).
    /// - Strict authorization epoch matching and replay protection.
    /// - Structured policy existence and canonical `egress_policy_digest` contextual binding.
    pub fn activate_protected_session(
        &mut self,
        lease: ProtectedSessionLease,
        now: u64,
    ) -> Result<(), &'static str> {
        if self.cache.security_profile != SecurityProfile::ProtectedHybridPq {
            return Err("protected session requires ProtectedHybridPq security profile");
        }
        if lease.claims.session_id.is_empty()
            || lease.claims.max_duration_secs == 0
            || lease.claims.max_bandwidth_mbps == 0
            || lease.claims.allowed_protocols.is_empty()
            || lease.claims.expires_at <= lease.claims.issued_at
            || lease.claims.offline_freshness_deadline <= lease.claims.issued_at
        {
            return Err("malformed protected session lease bounds");
        }
        if self.sessions.contains_key(&lease.claims.session_id) {
            return Err("protected session_id already active");
        }

        if let Some(local_id) = &self.node_identity {
            if &lease.claims.audience != local_id {
                return Err("protected lease audience does not match local node identity");
            }
        }

        let policy_digest = {
            let policy = self
                .cache
                .egress_policies
                .get(&lease.claims.egress_policy_id)
                .ok_or("missing egress policy")?;

            if policy.allowed_destinations.is_empty() {
                return Err("egress policy has no destinations");
            }

            if !self
                .cache
                .structured_policies
                .contains_key(&lease.claims.egress_policy_id)
            {
                let structured = egress_policy_to_structured(policy)?;
                self.cache
                    .structured_policies
                    .insert(policy.id.clone(), structured);
            }

            let digest = egress_policy_canonical_digest(policy);
            if digest != lease.claims.egress_policy_digest {
                return Err("lease egress_policy_digest does not match local policy");
            }
            digest
        };

        if lease
            .claims
            .allowed_protocols
            .iter()
            .any(|protocol| !self.cache.allowed_protocols.contains(protocol))
        {
            return Err("lease protocol exceeds local allowlist");
        }

        let registry = self
            .cache
            .trust_registry
            .as_mut()
            .ok_or("missing trust registry in protected mode")?;
        lease.verify_with_registry(registry, now)?;

        let legacy_projection = SessionLease {
            key_id: lease.signature.signer_key_id.clone(),
            claims: SessionLeaseClaims {
                session_id: lease.claims.session_id.clone(),
                egress_policy_id: lease.claims.egress_policy_id.clone(),
                issued_at: lease.claims.issued_at,
                expires_at: lease.claims.expires_at,
                max_duration_secs: lease.claims.max_duration_secs,
                max_bandwidth_mbps: lease.claims.max_bandwidth_mbps,
                allowed_protocols: lease.claims.allowed_protocols.clone(),
            },
            signature: Vec::new(),
        };

        self.sessions.insert(
            lease.claims.session_id.clone(),
            ActiveSession {
                lease: legacy_projection,
                security_profile: SecurityProfile::ProtectedHybridPq,
                signer_key_id: Some(lease.signature.signer_key_id.clone()),
                subject_node_id: Some(lease.claims.subject_node_id.clone()),
                audience: Some(lease.claims.audience.clone()),
                service_scope: Some(lease.claims.service_scope.clone()),
                offline_freshness_deadline: Some(lease.claims.offline_freshness_deadline),
                authorization_epoch: Some(lease.claims.authorization_epoch),
                egress_policy_digest: Some(policy_digest),
                started_at: now,
                last_heartbeat_at: now,
                bytes_sent: 0,
            },
        );
        let _ = self.audit_queue.append(
            "protected_session_activated",
            lease.claims.session_id,
            format!(
                "hybrid PQ lease accepted at epoch {}",
                lease.claims.authorization_epoch
            ),
            0,
            now,
        );
        Ok(())
    }

    /// Evaluate and enforce credential revocation, epoch validity, and offline freshness
    /// on an already-active protected session (closing the Phase 4A same-epoch revocation gap).
    pub fn check_protected_session_status(
        &mut self,
        session_id: &str,
        now: u64,
    ) -> Result<RevocationFreshnessStatus, &'static str> {
        let Some(session) = self.sessions.get(session_id) else {
            return Err("unknown session");
        };
        if session.security_profile != SecurityProfile::ProtectedHybridPq {
            return Ok(RevocationFreshnessStatus::FreshLocallyVerified);
        }

        let registry = self
            .cache
            .trust_registry
            .as_ref()
            .ok_or("missing trust registry in protected mode")?;

        let epoch_ok = session.authorization_epoch == Some(registry.current_epoch());
        let cred_active = session
            .signer_key_id
            .as_deref()
            .zip(session.authorization_epoch)
            .is_some_and(|(kid, ep)| registry.is_credential_active_in_epoch(kid, ep));

        if !epoch_ok || !cred_active {
            self.sessions.remove(session_id);
            let _ = self.audit_queue.append(
                "protected_session_revoked",
                session_id,
                "credential revoked or epoch advanced",
                0,
                now,
            );
            return Ok(RevocationFreshnessStatus::LocallyKnownRevoked);
        }

        if session
            .offline_freshness_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.sessions.remove(session_id);
            let _ = self.audit_queue.append(
                "protected_session_terminated",
                session_id,
                "offline freshness window expired (partition fail-closed)",
                0,
                now,
            );
            return Ok(RevocationFreshnessStatus::OfflineWindowExpiredPartitioned);
        }

        Ok(RevocationFreshnessStatus::FreshLocallyVerified)
    }

    /// Immediately revoke an active session by ID.
    pub fn revoke_session(&mut self, session_id: &str, now: u64) -> bool {
        if let Some(removed) = self.sessions.remove(session_id) {
            let _ = self.audit_queue.append(
                "session_revoked",
                session_id,
                "explicitly revoked",
                removed.bytes_sent,
                now,
            );
            true
        } else {
            false
        }
    }

    /// Revoke a credential in [`TrustRegistry`] under governance authorization and immediately
    /// terminate all active protected sessions issued by that credential (even within the same epoch).
    pub fn apply_governed_revocation(
        &mut self,
        target_key_id: &str,
        governance_auth: &HybridSignatureBundle,
        now: u64,
    ) -> Result<usize, &'static str> {
        let registry = self
            .cache
            .trust_registry
            .as_mut()
            .ok_or("missing trust registry in protected mode")?;
        registry
            .revoke_credential(target_key_id, governance_auth, now)
            .map_err(|_| "governed credential revocation failed")?;
        Ok(self.purge_sessions_for_credential(target_key_id, now))
    }

    fn purge_sessions_for_credential(&mut self, key_id: &str, now: u64) -> usize {
        let mut terminated = 0usize;
        self.sessions.retain(|session_id, session| {
            let revoke = session.signer_key_id.as_deref() == Some(key_id);
            if revoke {
                terminated += 1;
                let _ = self.audit_queue.append(
                    "protected_session_revoked",
                    session_id,
                    format!("signing credential {key_id} revoked"),
                    session.bytes_sent,
                    now,
                );
            }
            !revoke
        });
        terminated
    }

    pub fn record_traffic(
        &mut self,
        session_id: &str,
        protocol: Protocol,
        destination: &str,
        bytes: u64,
        now: u64,
    ) -> Result<(), &'static str> {
        if matches!(self.state, NodeState::NoUpstream) {
            return Err("internet egress disabled without upstream");
        }

        match self.check_protected_session_status(session_id, now)? {
            RevocationFreshnessStatus::FreshLocallyVerified => {}
            RevocationFreshnessStatus::LocallyKnownRevoked => {
                return Err("protected session revoked or invalidated by epoch/credential state");
            }
            RevocationFreshnessStatus::OfflineWindowExpiredPartitioned => {
                return Err("protected session offline freshness window expired (fail closed)");
            }
        }

        let session = self.sessions.get_mut(session_id).ok_or("unknown session")?;

        if now >= session.lease.claims.expires_at {
            self.sessions.remove(session_id);
            return Err("lease expired");
        }

        if now.saturating_sub(session.started_at) > session.lease.claims.max_duration_secs {
            self.sessions.remove(session_id);
            return Err("session duration exceeded lease");
        }

        if !session.lease.claims.allowed_protocols.contains(&protocol) {
            return Err("protocol not allowed by lease");
        }

        let policy = self
            .cache
            .egress_policies
            .get(&session.lease.claims.egress_policy_id)
            .ok_or("missing egress policy")?;
        if let Some(expected_digest) = session.egress_policy_digest {
            if egress_policy_canonical_digest(policy) != expected_digest {
                return Err("egress policy digest mismatch");
            }
        }

        if session.security_profile == SecurityProfile::ProtectedHybridPq {
            let structured = self
                .cache
                .structured_policies
                .get(&session.lease.claims.egress_policy_id)
                .ok_or("missing structured policy for protected session")?;
            structured
                .validate_destination(protocol, destination)
                .map_err(|_| "destination denied by structured policy")?;
        } else if !policy
            .allowed_destinations
            .iter()
            .any(|allowed| destination.starts_with(allowed))
        {
            return Err("destination not allowed");
        }

        let elapsed = now.saturating_sub(session.started_at).max(1);
        let max_bytes = session
            .lease
            .claims
            .max_bandwidth_mbps
            .saturating_mul(125_000)
            .saturating_mul(elapsed);
        let projected = session.bytes_sent.saturating_add(bytes);
        if projected > max_bytes {
            return Err("bandwidth exceeded");
        }

        session.bytes_sent = projected;
        let _ = self.audit_queue.append(
            "traffic_metered",
            session_id,
            format!("{:?} {}", protocol, destination),
            bytes,
            now,
        );
        Ok(())
    }

    pub fn heartbeat(&mut self, session_id: &str, now: u64) -> Result<(), &'static str> {
        match self.check_protected_session_status(session_id, now)? {
            RevocationFreshnessStatus::FreshLocallyVerified => {}
            RevocationFreshnessStatus::LocallyKnownRevoked => {
                return Err("protected session revoked or invalidated by epoch/credential state");
            }
            RevocationFreshnessStatus::OfflineWindowExpiredPartitioned => {
                return Err("protected session offline freshness window expired (fail closed)");
            }
        }

        let session = self.sessions.get_mut(session_id).ok_or("unknown session")?;
        session.last_heartbeat_at = now;
        let _ = self
            .audit_queue
            .append("heartbeat", session_id, "local heartbeat", 0, now);
        Ok(())
    }

    pub fn expire_stale_sessions(&mut self, now: u64, heartbeat_timeout: Duration) {
        let timeout_secs = heartbeat_timeout.as_secs();
        self.sessions.retain(|session_id, session| {
            let lease_live = now < session.lease.claims.expires_at
                && now.saturating_sub(session.started_at) <= session.lease.claims.max_duration_secs;
            let heartbeat_live = now.saturating_sub(session.last_heartbeat_at) <= timeout_secs;
            let keep = lease_live && heartbeat_live;
            if !keep {
                let _ = self.audit_queue.append(
                    "session_terminated",
                    session_id,
                    "lease/heartbeat timeout",
                    session.bytes_sent,
                    now,
                );
            }
            keep
        });
    }

    pub fn reconcile_on_reconnect(&mut self) -> std::io::Result<Vec<AuditRecord>> {
        if !matches!(self.state, NodeState::OnlineControlPlane) {
            return Ok(Vec::new());
        }

        if !self.audit_queue.verify_chain()? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "audit queue hash chain verification failed before reconciliation",
            ));
        }
        let records = self.audit_queue.read_all()?;
        self.audit_queue.clear()?;
        Ok(records)
    }

    /// Export this node's policy cache as a [`PeerPolicySyncMessage`].
    ///
    /// The resulting message can be serialised and sent to peer nodes so that
    /// they can acquire fresh session policies even when the central API
    /// endpoint is unreachable.
    pub fn export_peer_sync(
        &self,
        node_id: impl Into<String>,
        key_pair: &signature::Ed25519KeyPair,
    ) -> PeerPolicySyncMessage {
        PeerPolicySyncMessage::from_cache(node_id, &self.cache, key_pair)
    }

    /// Import policies from a [`PeerPolicySyncMessage`] received from a peer.
    ///
    /// Policies are merged **non-destructively**: existing local entries are
    /// kept unchanged; only entries absent from the local cache are added.
    /// This ensures that a compromised or stale peer cannot overwrite policies
    /// that were previously verified by the control plane.
    ///
    /// # Security
    /// Always verify that the message originates from a trusted peer before
    /// calling this method.  The integrity hash guards against accidental
    /// corruption but not against intentional forgery.
    ///
    /// # Returns
    /// The number of new egress policies applied, or an error if the
    /// integrity check fails.
    pub fn import_peer_sync(&mut self, msg: &PeerPolicySyncMessage) -> Result<usize, &'static str> {
        if self.cache.security_profile == SecurityProfile::ProtectedHybridPq {
            return Err("legacy classical peer sync rejected under protected hybrid PQ profile");
        }

        if !msg.verify_integrity() {
            return Err("peer sync message failed integrity check");
        }

        if !msg.verify_signature() {
            return Err("peer sync message has invalid signature");
        }

        // Reject the message unless the signer's public key is registered in
        // our local trusted key set.  This prevents an attacker from crafting a
        // message with an arbitrary key pair they control.
        let trusted = self
            .cache
            .verification_keys
            .values()
            .any(|k| k == &msg.signer_public_key);
        if !trusted {
            return Err("peer sync message signer is not a trusted key");
        }

        let mut applied = 0;

        // Merge egress policies — only add entries not already present locally.
        for policy in &msg.egress_policies {
            if !self.cache.egress_policies.contains_key(&policy.id) {
                self.cache
                    .egress_policies
                    .insert(policy.id.clone(), policy.clone());
                applied += 1;
            }
        }

        // SECURITY (Phase 4A): A peer sync message NEVER confers authority to
        // admit new verification keys into `self.cache.verification_keys`.
        // Verification keys must be provisioned out-of-band or via governed
        // TrustRegistry admission (`import_protected_peer_sync`).

        let _ = self.audit_queue.append(
            "peer_sync_applied",
            &msg.sender_node_id,
            format!("{} new policies imported from peer", applied),
            0,
            now_epoch_secs(),
        );

        Ok(applied)
    }

    /// Import governed policies and/or credential updates atomically from a
    /// [`ProtectedPeerPolicySyncMessage`] (Phase 4B Gate F5).
    ///
    /// - Validates all peer signatures, credential actions (`Admit`, `Replace`, `Revoke`),
    ///   policy authorizations, policy version reconciliation, and structured policy parsing
    ///   against a staged copy of [`TrustRegistry`] and policy maps.
    /// - If ANY item in the batch fails, zero state changes are committed.
    /// - Exact duplicate delivery of an already-committed authorized sync is idempotent (`Ok(0)`)
    ///   without weakening replay protection for modified or cross-epoch payloads.
    pub fn import_protected_peer_sync(
        &mut self,
        msg: &ProtectedPeerPolicySyncMessage,
        now: u64,
    ) -> Result<usize, &'static str> {
        if self.cache.security_profile != SecurityProfile::ProtectedHybridPq {
            return Err("protected peer sync requires ProtectedHybridPq security profile");
        }

        if !msg.verify_integrity() {
            return Err("protected peer sync failed integrity check");
        }

        if !msg.unapproved_verification_keys.is_empty() {
            return Err("peer sync attempted unapproved verification key introduction");
        }

        let current_registry = self
            .cache
            .trust_registry
            .as_ref()
            .ok_or("missing trust registry in protected mode")?;

        if msg.authorization_epoch != current_registry.current_epoch() {
            return Err("cross-epoch protected peer sync rejected");
        }

        let sync_key = (
            msg.authorization_epoch,
            msg.sender_node_id.clone(),
            msg.content_hash,
        );
        if self.cache.applied_sync_digests.contains(&sync_key) {
            // Idempotent redelivery: verify peer signature statelessly so forged duplicates fail,
            // then return Ok(0) without mutating state.
            let peer_payload = msg.canonical_peer_payload();
            current_registry
                .verify_authorized_action_stateless(
                    &msg.peer_signature,
                    &peer_payload,
                    Permission::RelayPeerSync,
                    now,
                )
                .map_err(|_| "duplicate peer sync failed stateless authorization")?;
            return Ok(0);
        }

        // Stage all state transitions off-line before committing atomically.
        let mut staged_registry = current_registry.clone();
        let mut staged_policies = self.cache.egress_policies.clone();
        let mut staged_structured = self.cache.structured_policies.clone();
        let mut revoked_or_replaced_keys: Vec<String> = Vec::new();

        // 1. Authenticate the relaying peer using conjunctive Ed25519 + ML-DSA-65.
        let peer_payload = msg.canonical_peer_payload();
        staged_registry
            .verify_authorized_action(
                &msg.peer_signature,
                &peer_payload,
                Permission::RelayPeerSync,
                now,
            )
            .map_err(|_| "protected peer sync failed peer hybrid PQ authorization")?;

        // 2. Stage all governed credential admissions / replacements / revocations.
        for action in &msg.credential_actions {
            match action {
                GovernedCredentialAction::Admit {
                    enrollment,
                    governance_signature,
                } => {
                    staged_registry
                        .admit_credential(enrollment.clone(), governance_signature, now)
                        .map_err(|_| "unauthorized credential enrollment in peer sync")?;
                }
                GovernedCredentialAction::Replace {
                    old_key_id,
                    new_enrollment,
                    governance_signature,
                } => {
                    staged_registry
                        .replace_credential(
                            old_key_id,
                            new_enrollment.clone(),
                            governance_signature,
                            now,
                        )
                        .map_err(|_| "unauthorized credential replacement in peer sync")?;
                    revoked_or_replaced_keys.push(old_key_id.clone());
                }
                GovernedCredentialAction::Revoke {
                    target_key_id,
                    governance_signature,
                } => {
                    staged_registry
                        .revoke_credential(target_key_id, governance_signature, now)
                        .map_err(|_| "unauthorized credential revocation in peer sync")?;
                    revoked_or_replaced_keys.push(target_key_id.clone());
                }
            }
        }

        // 3. Stage all policy authorizations, version reconciliations, and structured rules.
        let mut applied = 0usize;
        for bundle in &msg.policies {
            if bundle.authorization_epoch != staged_registry.current_epoch() {
                return Err("policy bundle epoch mismatch inside peer sync batch");
            }
            let admin_payload = bundle.canonical_payload();
            staged_registry
                .verify_authorized_action(
                    &bundle.admin_signature,
                    &admin_payload,
                    Permission::DistributePolicy,
                    now,
                )
                .map_err(|_| "policy bundle lacks independent administrative authorization")?;

            let structured = egress_policy_to_structured(&bundle.policy)?;
            let digest_hex = egress_policy_canonical_digest_hex(&bundle.policy);
            let updated = staged_registry
                .reconcile_policy_version(
                    &bundle.policy.id,
                    bundle.version,
                    &digest_hex,
                    bundle.authorization_epoch,
                )
                .map_err(|_| "stale or conflicting policy version rejected")?;

            if updated {
                staged_policies.insert(bundle.policy.id.clone(), bundle.policy.clone());
                staged_structured.insert(bundle.policy.id.clone(), structured);
                applied += 1;
            }
        }

        // Atomic commit: all validations passed.
        self.cache.trust_registry = Some(staged_registry);
        self.cache.egress_policies = staged_policies;
        self.cache.structured_policies = staged_structured;
        self.cache.applied_sync_digests.insert(sync_key);

        for revoked_kid in revoked_or_replaced_keys {
            self.purge_sessions_for_credential(&revoked_kid, now);
        }

        let _ = self.audit_queue.append(
            "protected_peer_sync_applied",
            &msg.sender_node_id,
            format!(
                "{} policy updates applied atomically at epoch {}",
                applied, msg.authorization_epoch
            ),
            0,
            now,
        );

        Ok(applied)
    }

    pub fn active_sessions(&self) -> usize {
        self.sessions.len()
    }

    /// Returns `true` when at least one relay session is currently active and
    /// the internet path **must** be kept alive.
    ///
    /// The backhaul management loop (or any caller that owns a
    /// [`BackhaulManager`](crate::BackhaulManager)) should call
    /// [`BackhaulManager::hardware_keepalive_tick`] at least as often as the
    /// configured keepalive interval whenever this returns `true`.  This is the
    /// primary signal that ensures `connect_only` relay tasks remain operational
    /// for their full declared duration: as long as at least one session is
    /// active, the WAN hardware must not be allowed to idle-disconnect.
    pub fn internet_required(&self) -> bool {
        !self.sessions.is_empty()
    }
}

/// A signed, serialisable snapshot of a node's policy cache that can be shared
/// with peer nodes when the central API endpoint is unreachable.
///
/// When a node is in [`NodeState::OfflineControlPlane`] or
/// [`NodeState::NoUpstream`] it can still accept policy updates from a trusted
/// peer node by calling [`LocalSessionManager::import_peer_sync`].  This
/// enables the mesh to stay operational and continue routing internet traffic
/// even without a connection to the central control plane.
///
/// # Integrity
/// A SHA3-256 hash of the message content is embedded and verified on receipt.
/// Only use this with messages from nodes you trust — the hash guards against
/// accidental corruption, not adversarial tampering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerPolicySyncMessage {
    /// Identifier of the sending node.
    pub sender_node_id: String,
    /// Egress policies exported from the sender's cache.
    pub egress_policies: Vec<EgressPolicy>,
    /// Verification keys exported from the sender's cache.
    pub verification_keys: HashMap<String, Vec<u8>>,
    /// Unix epoch seconds when this snapshot was taken.
    pub snapshot_at: u64,
    /// SHA3-256 hash of the serialised content (integrity check).
    pub content_hash: String,
    /// Ed25519 signature of the content hash.
    pub signature: Vec<u8>,
    /// Public key of the signer.
    pub signer_public_key: Vec<u8>,
}

impl PeerPolicySyncMessage {
    /// Build a sync message from a [`LocalPolicyCache`].
    pub fn from_cache(
        sender_node_id: impl Into<String>,
        cache: &LocalPolicyCache,
        key_pair: &signature::Ed25519KeyPair,
    ) -> Self {
        let sender_node_id = sender_node_id.into();
        let egress_policies: Vec<EgressPolicy> = cache.egress_policies.values().cloned().collect();
        let verification_keys = cache.verification_keys.clone();
        let snapshot_at = now_epoch_secs();
        let content_hash = compute_sync_hash(
            &sender_node_id,
            &egress_policies,
            &verification_keys,
            snapshot_at,
        );

        let signature = key_pair.sign(content_hash.as_bytes()).as_ref().to_vec();
        let signer_public_key = key_pair.public_key().as_ref().to_vec();

        Self {
            sender_node_id,
            egress_policies,
            verification_keys,
            snapshot_at,
            content_hash,
            signature,
            signer_public_key,
        }
    }

    /// Verify that the embedded hash matches the message content.
    pub fn verify_integrity(&self) -> bool {
        let expected = compute_sync_hash(
            &self.sender_node_id,
            &self.egress_policies,
            &self.verification_keys,
            self.snapshot_at,
        );
        self.content_hash == expected
    }

    /// Verify that the signature matches the content hash and public key.
    pub fn verify_signature(&self) -> bool {
        signature::UnparsedPublicKey::new(&signature::ED25519, &self.signer_public_key)
            .verify(self.content_hash.as_bytes(), &self.signature)
            .is_ok()
    }
}

fn compute_sync_hash(
    sender_node_id: &str,
    egress_policies: &[EgressPolicy],
    verification_keys: &HashMap<String, Vec<u8>>,
    snapshot_at: u64,
) -> String {
    let mut hasher = Sha3_256::new();
    hasher.update(sender_node_id.as_bytes());

    // Sort by ID for determinism, then hash the full policy content so that
    // a tampered allowed_destinations list will invalidate the hash.
    let mut policies: Vec<&EgressPolicy> = egress_policies.iter().collect();
    policies.sort_unstable_by_key(|p| p.id.as_str());
    for policy in &policies {
        hasher.update(policy.id.as_bytes());
        for dest in &policy.allowed_destinations {
            hasher.update(dest.as_bytes());
        }
    }

    // Sort by key ID for determinism, then hash the full key material so that
    // substituted key bytes will invalidate the hash.
    let mut keys: Vec<(&str, &Vec<u8>)> = verification_keys
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    keys.sort_unstable_by_key(|(id, _)| *id);
    for (id, bytes) in &keys {
        hasher.update(id.as_bytes());
        hasher.update(bytes.as_slice());
    }

    hasher.update(snapshot_at.to_le_bytes());
    format!("{:x}", hasher.finalize())
}

/// Independently authorized policy bundle signed by a `PolicyAdministrator` or `TrustRootAuthority`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthorizedPolicyBundle {
    pub policy: EgressPolicy,
    pub version: u64,
    pub authorization_epoch: u64,
    pub admin_signature: HybridSignatureBundle,
}

impl AuthorizedPolicyBundle {
    pub fn canonical_payload_for(
        policy: &EgressPolicy,
        version: u64,
        authorization_epoch: u64,
    ) -> Vec<u8> {
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-AUTHORIZED-POLICY-V1");
        enc.push_str(&policy.id);
        enc.push_bytes(&egress_policy_canonical_digest(policy));
        enc.push_u64(version);
        enc.push_u64(authorization_epoch);
        enc.finish()
    }

    pub fn canonical_payload(&self) -> Vec<u8> {
        Self::canonical_payload_for(&self.policy, self.version, self.authorization_epoch)
    }

    pub fn sign(
        admin_key_id: impl Into<String>,
        policy: EgressPolicy,
        version: u64,
        authorization_epoch: u64,
        nonce: impl Into<String>,
        expires_at: u64,
        admin_key_pair: &HybridKeyPair,
    ) -> Result<Self, HybridAuthError> {
        let payload = Self::canonical_payload_for(&policy, version, authorization_epoch);
        let admin_signature = admin_key_pair.sign_protected(
            admin_key_id,
            authorization_epoch,
            nonce,
            expires_at,
            &payload,
        )?;
        Ok(Self {
            policy,
            version,
            authorization_epoch,
            admin_signature,
        })
    }
}

/// Explicit, governance-signed credential mutation carried inside a protected peer sync.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum GovernedCredentialAction {
    Admit {
        enrollment: CredentialEnrollment,
        governance_signature: HybridSignatureBundle,
    },
    Replace {
        old_key_id: String,
        new_enrollment: CredentialEnrollment,
        governance_signature: HybridSignatureBundle,
    },
    Revoke {
        target_key_id: String,
        governance_signature: HybridSignatureBundle,
    },
}

/// Authenticated durable local governance persistence store (Phase 4B Gate F7).
///
/// Persists signed [`AuthenticatedGovernanceSnapshot`]s and structured policies to disk
/// using atomic write-and-rename and tracks a monotonic `(epoch, checkpoint_seq)` high-water
/// mark file so restarts or stale snapshots cannot silently reset epochs, revocations, or
/// replay-protection entries. Private signing keys are never persisted.
#[derive(Debug, Clone)]
pub struct PersistentOfflineGovernanceStore {
    snapshot_path: PathBuf,
    hwm_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedOfflineBundle {
    authenticated_snapshot: AuthenticatedGovernanceSnapshot,
    egress_policies: Vec<EgressPolicy>,
    structured_policies: Vec<StructuredEgressPolicy>,
    applied_sync_digests: Vec<(u64, String, [u8; 32])>,
    bundle_sha3_256: [u8; 32],
    bundle_signature: HybridSignatureBundle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct GovernanceHighWaterMark {
    min_epoch: u64,
    min_checkpoint_seq: u64,
}

impl PersistentOfflineGovernanceStore {
    pub fn new(base_dir: impl AsRef<Path>) -> Self {
        let dir = base_dir.as_ref();
        Self {
            snapshot_path: dir.join("governance_snapshot.json"),
            hwm_path: dir.join("governance_hwm.json"),
        }
    }

    fn compute_bundle_digest(
        snapshot_sha3_256: &[u8; 32],
        egress_policies: &[EgressPolicy],
        structured_policies: &[StructuredEgressPolicy],
        applied_sync_digests: &[(u64, String, [u8; 32])],
    ) -> [u8; 32] {
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-OFFLINE-BUNDLE-V1");
        enc.push_bytes(snapshot_sha3_256);
        let ep_bytes = serde_json::to_vec(egress_policies)
            .expect("egress_policies serialization must succeed");
        enc.push_bytes(&ep_bytes);
        let sp_bytes = serde_json::to_vec(structured_policies)
            .expect("structured_policies serialization must succeed");
        enc.push_bytes(&sp_bytes);
        let sync_bytes = serde_json::to_vec(applied_sync_digests)
            .expect("applied_sync_digests serialization must succeed");
        enc.push_bytes(&sync_bytes);
        enc.sha3_256()
    }

    fn bundle_signature_payload(
        epoch: u64,
        checkpoint_seq: u64,
        bundle_sha3_256: &[u8; 32],
    ) -> Vec<u8> {
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-OFFLINE-BUNDLE-SIG-V1");
        enc.push_u64(epoch);
        enc.push_u64(checkpoint_seq);
        enc.push_bytes(bundle_sha3_256);
        enc.finish()
    }

    pub fn save_cache(
        &self,
        cache: &LocalPolicyCache,
        authority_key_id: &str,
        nonce: &str,
        expires_at: u64,
        authority_kp: &HybridKeyPair,
    ) -> Result<(), GovernanceError> {
        let registry = cache
            .trust_registry
            .as_ref()
            .ok_or_else(|| GovernanceError::UnknownCredential("missing trust_registry".into()))?;

        if self.hwm_path.exists() {
            let raw = fs::read(&self.hwm_path).map_err(|_| {
                GovernanceError::InvalidConfiguration(
                    "failed to read existing governance HWM".into(),
                )
            })?;
            let existing_hwm: GovernanceHighWaterMark =
                serde_json::from_slice(&raw).map_err(|_| {
                    GovernanceError::InvalidConfiguration("corrupt existing governance HWM".into())
                })?;
            if registry.current_epoch() < existing_hwm.min_epoch
                || (registry.current_epoch() == existing_hwm.min_epoch
                    && registry.checkpoint_seq() < existing_hwm.min_checkpoint_seq)
            {
                return Err(GovernanceError::NonMonotonicEpoch {
                    current: existing_hwm.min_epoch,
                    requested: registry.current_epoch(),
                });
            }
        }

        let authenticated_snapshot = AuthenticatedGovernanceSnapshot::seal(
            registry,
            authority_key_id,
            nonce,
            expires_at,
            authority_kp,
        )?;
        let mut egress_policies: Vec<_> = cache.egress_policies.values().cloned().collect();
        egress_policies.sort_by(|a, b| a.id.cmp(&b.id));
        let mut structured_policies: Vec<_> = cache.structured_policies.values().cloned().collect();
        structured_policies.sort_by(|a, b| a.id.cmp(&b.id));
        let mut applied_sync_digests: Vec<_> = cache.applied_sync_digests.iter().cloned().collect();
        applied_sync_digests.sort();

        let bundle_sha3_256 = Self::compute_bundle_digest(
            &authenticated_snapshot.snapshot_sha3_256,
            &egress_policies,
            &structured_policies,
            &applied_sync_digests,
        );
        let sig_payload = Self::bundle_signature_payload(
            authenticated_snapshot.snapshot.current_epoch,
            authenticated_snapshot.snapshot.checkpoint_seq,
            &bundle_sha3_256,
        );
        let bundle_signature = authority_kp.sign_protected(
            authority_key_id,
            authenticated_snapshot.snapshot.current_epoch,
            format!("{nonce}-bundle"),
            expires_at,
            &sig_payload,
        )?;

        let bundle = PersistedOfflineBundle {
            authenticated_snapshot: authenticated_snapshot.clone(),
            egress_policies,
            structured_policies,
            applied_sync_digests,
            bundle_sha3_256,
            bundle_signature,
        };

        if let Some(parent) = self.snapshot_path.parent() {
            fs::create_dir_all(parent).map_err(|_| {
                GovernanceError::UnknownCredential("failed to create snapshot dir".into())
            })?;
        }

        let tmp_snapshot = self.snapshot_path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(&bundle).expect("bundle serialization must succeed");
        fs::write(&tmp_snapshot, bytes).map_err(|_| {
            GovernanceError::UnknownCredential("failed to write snapshot temp file".into())
        })?;
        fs::rename(&tmp_snapshot, &self.snapshot_path).map_err(|_| {
            GovernanceError::UnknownCredential("failed to commit snapshot file".into())
        })?;

        let hwm = GovernanceHighWaterMark {
            min_epoch: authenticated_snapshot.snapshot.current_epoch,
            min_checkpoint_seq: authenticated_snapshot.snapshot.checkpoint_seq,
        };
        let tmp_hwm = self.hwm_path.with_extension("json.tmp");
        fs::write(
            &tmp_hwm,
            serde_json::to_vec(&hwm).expect("hwm serialization must succeed"),
        )
        .map_err(|_| GovernanceError::UnknownCredential("failed to write HWM file".into()))?;
        fs::rename(&tmp_hwm, &self.hwm_path)
            .map_err(|_| GovernanceError::UnknownCredential("failed to commit HWM file".into()))?;

        Ok(())
    }

    pub fn load_protected_cache(
        &self,
        now_epoch_secs: u64,
    ) -> Result<LocalPolicyCache, GovernanceError> {
        let hwm: GovernanceHighWaterMark = if self.hwm_path.exists() {
            let raw = fs::read(&self.hwm_path).map_err(|_| {
                GovernanceError::UnknownCredential("failed to read governance HWM".into())
            })?;
            serde_json::from_slice(&raw)
                .map_err(|_| GovernanceError::UnknownCredential("corrupt governance HWM".into()))?
        } else {
            GovernanceHighWaterMark {
                min_epoch: 0,
                min_checkpoint_seq: 0,
            }
        };

        let raw_bundle = fs::read(&self.snapshot_path).map_err(|_| {
            GovernanceError::UnknownCredential("missing governance snapshot".into())
        })?;
        let bundle: PersistedOfflineBundle = serde_json::from_slice(&raw_bundle).map_err(|_| {
            GovernanceError::UnknownCredential("corrupt governance snapshot".into())
        })?;

        let registry = bundle.authenticated_snapshot.verify_and_restore(
            hwm.min_epoch,
            hwm.min_checkpoint_seq,
            now_epoch_secs,
        )?;

        let expected_bundle_digest = Self::compute_bundle_digest(
            &bundle.authenticated_snapshot.snapshot_sha3_256,
            &bundle.egress_policies,
            &bundle.structured_policies,
            &bundle.applied_sync_digests,
        );
        if expected_bundle_digest != bundle.bundle_sha3_256 {
            return Err(GovernanceError::Crypto(
                HybridAuthError::InvalidClassicalSignature,
            ));
        }

        let sig_payload = Self::bundle_signature_payload(
            bundle.authenticated_snapshot.snapshot.current_epoch,
            bundle.authenticated_snapshot.snapshot.checkpoint_seq,
            &bundle.bundle_sha3_256,
        );
        registry.verify_authorized_action_stateless(
            &bundle.bundle_signature,
            &sig_payload,
            Permission::AdmitTrustRoot,
            now_epoch_secs,
        )?;

        let mut cache = LocalPolicyCache::new_protected(registry);
        for p in bundle.egress_policies {
            cache.egress_policies.insert(p.id.clone(), p);
        }
        for sp in bundle.structured_policies {
            cache.structured_policies.insert(sp.id.clone(), sp);
        }
        cache.applied_sync_digests = bundle.applied_sync_digests.into_iter().collect();
        Ok(cache)
    }
}

/// Phase 4A protected peer policy synchronization message.
///
/// Separates peer transport authentication (`peer_signature`) from administrative
/// policy authorization (`policies[].admin_signature`) and trust-root admission
/// (`credential_actions[].governance_signature`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtectedPeerPolicySyncMessage {
    pub sender_node_id: String,
    pub authorization_epoch: u64,
    pub policies: Vec<AuthorizedPolicyBundle>,
    pub credential_actions: Vec<GovernedCredentialAction>,
    /// Legacy-style raw verification keys; MUST always be empty in valid protected syncs.
    pub unapproved_verification_keys: HashMap<String, Vec<u8>>,
    pub snapshot_at: u64,
    pub content_hash: [u8; 32],
    pub peer_signature: HybridSignatureBundle,
}

/// Signing metadata for protected offline messages.
#[derive(Debug, Clone)]
pub struct ProtectedSigningParams<'a> {
    pub key_id: &'a str,
    pub authorization_epoch: u64,
    pub nonce: &'a str,
    pub expires_at: u64,
    pub key_pair: &'a HybridKeyPair,
}

impl ProtectedPeerPolicySyncMessage {
    pub fn build(
        sender_node_id: impl Into<String>,
        policies: Vec<AuthorizedPolicyBundle>,
        credential_actions: Vec<GovernedCredentialAction>,
        signer: ProtectedSigningParams<'_>,
    ) -> Result<Self, HybridAuthError> {
        let sender_node_id = sender_node_id.into();
        let authorization_epoch = signer.authorization_epoch;
        let snapshot_at = now_epoch_secs();
        let unapproved_verification_keys = HashMap::new();
        let content_hash = Self::compute_content_hash(
            &sender_node_id,
            authorization_epoch,
            &policies,
            &credential_actions,
            &unapproved_verification_keys,
            snapshot_at,
        );
        let peer_payload = Self::canonical_peer_payload_from_hash(
            &sender_node_id,
            authorization_epoch,
            &content_hash,
            snapshot_at,
        );
        let peer_signature = signer.key_pair.sign_protected(
            signer.key_id,
            authorization_epoch,
            signer.nonce,
            signer.expires_at,
            &peer_payload,
        )?;
        Ok(Self {
            sender_node_id,
            authorization_epoch,
            policies,
            credential_actions,
            unapproved_verification_keys,
            snapshot_at,
            content_hash,
            peer_signature,
        })
    }

    pub fn canonical_peer_payload(&self) -> Vec<u8> {
        Self::canonical_peer_payload_from_hash(
            &self.sender_node_id,
            self.authorization_epoch,
            &self.content_hash,
            self.snapshot_at,
        )
    }

    fn canonical_peer_payload_from_hash(
        sender_node_id: &str,
        authorization_epoch: u64,
        content_hash: &[u8; 32],
        snapshot_at: u64,
    ) -> Vec<u8> {
        let mut enc = CanonicalEncoder::new(DOMAIN_HYBRID_PEER_SYNC_V1);
        enc.push_str(sender_node_id);
        enc.push_u64(authorization_epoch);
        enc.push_bytes(content_hash);
        enc.push_u64(snapshot_at);
        enc.finish()
    }

    fn compute_content_hash(
        sender_node_id: &str,
        authorization_epoch: u64,
        policies: &[AuthorizedPolicyBundle],
        credential_actions: &[GovernedCredentialAction],
        unapproved_verification_keys: &HashMap<String, Vec<u8>>,
        snapshot_at: u64,
    ) -> [u8; 32] {
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-PROTECTED-SYNC-CONTENT-V1");
        enc.push_str(sender_node_id);
        enc.push_u64(authorization_epoch);
        enc.push_u64(policies.len() as u64);
        for p in policies {
            enc.push_bytes(&p.canonical_payload());
        }
        enc.push_u64(credential_actions.len() as u64);
        for action in credential_actions {
            let serialized =
                serde_json::to_vec(action).expect("credential action serialization must succeed");
            enc.push_bytes(&serialized);
        }
        enc.push_u64(unapproved_verification_keys.len() as u64);
        let mut keys: Vec<(&String, &Vec<u8>)> = unapproved_verification_keys.iter().collect();
        keys.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in keys {
            enc.push_str(k);
            enc.push_bytes(v);
        }
        enc.push_u64(snapshot_at);
        enc.sha3_256()
    }

    pub fn verify_integrity(&self) -> bool {
        let expected = Self::compute_content_hash(
            &self.sender_node_id,
            self.authorization_epoch,
            &self.policies,
            &self.credential_actions,
            &self.unapproved_verification_keys,
            self.snapshot_at,
        );
        self.content_hash == expected
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time should be monotonic after unix epoch")
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::KeyPair;
    use std::env;

    fn key_pair() -> signature::Ed25519KeyPair {
        let rng = SystemRandom::new();
        let pkcs8 = signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }

    fn lease_template(expiry_offset: u64) -> SessionLeaseClaims {
        SessionLeaseClaims {
            session_id: "s-1".into(),
            egress_policy_id: "policy-1".into(),
            issued_at: 100,
            expires_at: 100 + expiry_offset,
            max_duration_secs: 300,
            max_bandwidth_mbps: 10,
            allowed_protocols: vec![Protocol::Tcp, Protocol::Https],
        }
    }

    #[test]
    fn lease_signature_verification_works() {
        let kp = key_pair();
        let claims = lease_template(3600);
        let lease = SessionLease::sign("k1", claims.clone(), &kp);

        assert!(lease.verify(kp.public_key().as_ref(), 150));
        assert!(!lease.verify(kp.public_key().as_ref(), claims.expires_at));

        let other = key_pair();
        assert!(!lease.verify(other.public_key().as_ref(), 150));
    }

    #[test]
    fn offline_mode_enforces_without_control_plane() {
        let kp = key_pair();
        let mut cache = LocalPolicyCache::default();
        cache
            .allowed_protocols
            .extend([Protocol::Tcp, Protocol::Https]);
        cache
            .upsert_egress_policy(EgressPolicy {
                id: "policy-1".into(),
                allowed_destinations: vec!["https://allowed.example".into()],
            })
            .unwrap();
        cache
            .upsert_verification_key("k1", kp.public_key().as_ref().to_vec())
            .unwrap();

        let audit_path = env::temp_dir().join(format!("audit-{}.log", uuid::Uuid::new_v4()));
        let queue = PersistentAuditQueue::new(audit_path);
        let mut mgr = LocalSessionManager::new(cache, queue);

        let monitor = StaticBackhaulMonitor {
            paths: vec![BackhaulPath {
                name: "lte".into(),
                is_up: true,
            }],
        };
        assert_eq!(
            mgr.refresh_state(false, &monitor),
            NodeState::OfflineControlPlane
        );

        let lease = SessionLease::sign("k1", lease_template(3600), &kp);
        mgr.activate_session(lease, 120).unwrap();
        assert_eq!(mgr.active_sessions(), 1);

        mgr.record_traffic(
            "s-1",
            Protocol::Https,
            "https://allowed.example/path",
            1_000,
            140,
        )
        .unwrap();
        assert!(mgr
            .record_traffic(
                "s-1",
                Protocol::Udp,
                "https://allowed.example/path",
                1_000,
                141
            )
            .is_err());
        assert!(mgr
            .record_traffic(
                "s-1",
                Protocol::Https,
                "https://blocked.example",
                1_000,
                141
            )
            .is_err());

        assert!(mgr
            .cache
            .upsert_egress_policy(EgressPolicy {
                id: "policy-2".into(),
                allowed_destinations: vec!["https://new.example".into()],
            })
            .is_err());
    }

    #[test]
    fn reconciliation_after_reconnect_drains_queue() {
        let kp = key_pair();
        let mut cache = LocalPolicyCache::default();
        cache
            .allowed_protocols
            .extend([Protocol::Tcp, Protocol::Https]);
        cache
            .upsert_egress_policy(EgressPolicy {
                id: "policy-1".into(),
                allowed_destinations: vec!["https://allowed.example".into()],
            })
            .unwrap();
        cache
            .upsert_verification_key("k1", kp.public_key().as_ref().to_vec())
            .unwrap();

        let audit_path = env::temp_dir().join(format!("audit-{}.log", uuid::Uuid::new_v4()));
        let queue = PersistentAuditQueue::new(audit_path);
        let mut mgr = LocalSessionManager::new(cache, queue.clone());

        let lease = SessionLease::sign("k1", lease_template(3600), &kp);
        mgr.activate_session(lease, 120).unwrap();
        mgr.heartbeat("s-1", 130).unwrap();

        assert!(queue.verify_chain().unwrap());

        let offline = StaticBackhaulMonitor {
            paths: vec![BackhaulPath {
                name: "fiber".into(),
                is_up: true,
            }],
        };
        mgr.refresh_state(false, &offline);
        let online = StaticBackhaulMonitor {
            paths: vec![BackhaulPath {
                name: "fiber".into(),
                is_up: true,
            }],
        };
        mgr.refresh_state(true, &online);

        let records = mgr.reconcile_on_reconnect().unwrap();
        assert!(!records.is_empty());
        assert!(mgr.audit_queue.read_all().unwrap().is_empty());
    }

    // -----------------------------------------------------------------------
    // Peer policy sync tests
    // -----------------------------------------------------------------------

    fn make_manager_with_policy(
        policy_id: &str,
        destination: &str,
        key_id: &str,
        kp: &signature::Ed25519KeyPair,
    ) -> LocalSessionManager {
        let mut cache = LocalPolicyCache::default();
        cache
            .allowed_protocols
            .extend([Protocol::Tcp, Protocol::Https]);
        cache
            .upsert_egress_policy(EgressPolicy {
                id: policy_id.into(),
                allowed_destinations: vec![destination.into()],
            })
            .unwrap();
        cache
            .upsert_verification_key(key_id, kp.public_key().as_ref().to_vec())
            .unwrap();
        let audit_path = env::temp_dir().join(format!("audit-{}.log", uuid::Uuid::new_v4()));
        LocalSessionManager::new(cache, PersistentAuditQueue::new(audit_path))
    }

    #[test]
    fn peer_sync_message_integrity_passes() {
        let kp = key_pair();
        let mgr = make_manager_with_policy("p-1", "https://a.example", "k1", &kp);
        let msg = mgr.export_peer_sync("node-A", &kp);
        assert!(msg.verify_integrity());
        assert!(msg.verify_signature());
        assert_eq!(msg.sender_node_id, "node-A");
        assert_eq!(msg.egress_policies.len(), 1);
    }

    #[test]
    fn peer_sync_message_integrity_fails_on_tampered_destinations() {
        let kp = key_pair();
        let mgr = make_manager_with_policy("p-1", "https://a.example", "k1", &kp);
        let mut msg = mgr.export_peer_sync("node-A", &kp);
        // Tamper: change the allowed destination without updating the hash.
        msg.egress_policies[0].allowed_destinations[0] = "https://evil.example".to_string();
        assert!(
            !msg.verify_integrity(),
            "tampered destination should invalidate integrity hash"
        );
    }

    #[test]
    fn peer_sync_message_integrity_fails_on_tamper() {
        let kp = key_pair();
        let mgr = make_manager_with_policy("p-1", "https://a.example", "k1", &kp);
        let mut msg = mgr.export_peer_sync("node-A", &kp);
        // Tamper: swap the hash.
        msg.content_hash = "deadbeef".to_string();
        assert!(!msg.verify_integrity());
    }

    #[test]
    fn import_peer_sync_adds_missing_policies() {
        let kp = key_pair();

        // Peer node has policy "p-peer".
        let peer_mgr = make_manager_with_policy("p-peer", "https://peer.example", "k-peer", &kp);
        let msg = peer_mgr.export_peer_sync("node-peer", &kp);

        // Local node has a different policy "p-local".
        let mut local_mgr =
            make_manager_with_policy("p-local", "https://local.example", "k-local", &kp);

        let applied = local_mgr.import_peer_sync(&msg).unwrap();
        assert_eq!(applied, 1, "one new policy should have been imported");

        // Both policies should now be present.
        assert!(local_mgr.cache.egress_policies.contains_key("p-local"));
        assert!(local_mgr.cache.egress_policies.contains_key("p-peer"));
    }

    #[test]
    fn import_peer_sync_does_not_overwrite_existing_policy() {
        let kp = key_pair();

        // Both nodes have the same policy ID but different destinations.
        let peer_mgr = make_manager_with_policy("p-1", "https://peer.example", "k1", &kp);
        let msg = peer_mgr.export_peer_sync("node-peer", &kp);

        let mut local_mgr = make_manager_with_policy("p-1", "https://local.example", "k1", &kp);

        let applied = local_mgr.import_peer_sync(&msg).unwrap();
        // No new policies added — policy "p-1" already existed locally.
        assert_eq!(applied, 0);

        // Local destination must be preserved.
        let policy = local_mgr.cache.egress_policies.get("p-1").unwrap();
        assert!(policy.allowed_destinations[0].contains("local.example"));
    }

    #[test]
    fn import_peer_sync_rejects_tampered_message() {
        let kp = key_pair();
        let peer_mgr = make_manager_with_policy("p-1", "https://peer.example", "k1", &kp);
        let mut msg = peer_mgr.export_peer_sync("node-peer", &kp);
        msg.content_hash = "invalid".to_string();

        let mut local_mgr = make_manager_with_policy("p-local", "https://local.example", "k1", &kp);

        assert!(local_mgr.import_peer_sync(&msg).is_err());
    }

    #[test]
    fn import_peer_sync_rejects_untrusted_signer() {
        let trusted_kp = key_pair();
        let attacker_kp = key_pair();

        // Build a valid message signed by the trusted peer.
        let peer_mgr =
            make_manager_with_policy("p-peer", "https://peer.example", "k1", &trusted_kp);
        let mut msg = peer_mgr.export_peer_sync("node-peer", &trusted_kp);

        // Attacker re-signs the same content_hash with their own key and
        // substitutes their public key.  verify_signature() will pass (the sig
        // is valid for the attacker's key), but the key is not trusted.
        msg.signature = attacker_kp
            .sign(msg.content_hash.as_bytes())
            .as_ref()
            .to_vec();
        msg.signer_public_key = attacker_kp.public_key().as_ref().to_vec();

        // Local node only trusts trusted_kp — must reject the attacker's message.
        let mut local_mgr =
            make_manager_with_policy("p-local", "https://local.example", "k1", &trusted_kp);
        assert!(local_mgr.import_peer_sync(&msg).is_err());
    }

    #[test]
    fn import_peer_sync_works_in_offline_control_plane_state() {
        let kp = key_pair();

        let peer_mgr = make_manager_with_policy("p-peer", "https://peer.example", "k1", &kp);
        let msg = peer_mgr.export_peer_sync("node-peer", &kp);

        let mut local_mgr = make_manager_with_policy("p-local", "https://local.example", "k1", &kp);

        // Transition local node to OfflineControlPlane — the cache becomes read-only
        // for normal API writes, but peer sync must still be able to import.
        let monitor = StaticBackhaulMonitor {
            paths: vec![BackhaulPath {
                name: "lte".into(),
                is_up: true,
            }],
        };
        assert_eq!(
            local_mgr.refresh_state(false, &monitor),
            NodeState::OfflineControlPlane
        );

        // Normal write should be blocked.
        assert!(local_mgr
            .cache
            .upsert_egress_policy(EgressPolicy {
                id: "p-api".into(),
                allowed_destinations: vec![],
            })
            .is_err());

        // But peer sync should succeed.
        let applied = local_mgr.import_peer_sync(&msg).unwrap();
        assert_eq!(applied, 1);
        assert!(local_mgr.cache.egress_policies.contains_key("p-peer"));
    }

    #[test]
    fn peer_sync_audit_trail_is_recorded() {
        let kp = key_pair();
        let peer_mgr = make_manager_with_policy("p-peer", "https://peer.example", "k1", &kp);
        let msg = peer_mgr.export_peer_sync("node-peer", &kp);

        let audit_path = env::temp_dir().join(format!("audit-{}.log", uuid::Uuid::new_v4()));
        let queue = PersistentAuditQueue::new(&audit_path);
        let mut local_mgr = make_manager_with_policy("p-local", "https://local.example", "k1", &kp);
        // Redirect audit queue so we can inspect it.
        local_mgr.audit_queue = queue.clone();

        local_mgr.import_peer_sync(&msg).unwrap();

        let records = queue.read_all().unwrap();
        assert!(
            records.iter().any(|r| r.event_type == "peer_sync_applied"),
            "audit trail should contain a peer_sync_applied record"
        );
    }

    // -----------------------------------------------------------------------
    // internet_required – hardware keepalive signal for connect_only sessions
    // -----------------------------------------------------------------------

    /// Build a minimal `LocalSessionManager` with one policy and verification
    /// key so it can accept a signed lease.
    fn make_mgr_for_keepalive(kp: &signature::Ed25519KeyPair) -> LocalSessionManager {
        make_manager_with_policy("policy-1", "https://allowed.example", "k1", kp)
    }

    #[test]
    fn internet_required_false_when_no_sessions() {
        let kp = key_pair();
        let mgr = make_mgr_for_keepalive(&kp);
        assert!(
            !mgr.internet_required(),
            "no active sessions → internet_required must be false"
        );
    }

    #[test]
    fn internet_required_true_while_connect_only_session_active() {
        // Simulate the lifecycle of a connect_only relay task:
        // 1. Session is activated (lease accepted).
        // 2. internet_required() returns true → hardware keepalive must fire.
        // 3. Session expires / is evicted.
        // 4. internet_required() returns false again.
        let kp = key_pair();
        let mut mgr = make_mgr_for_keepalive(&kp);

        // No session yet.
        assert!(!mgr.internet_required());

        // Activate a session (this is what happens when a connect_only task
        // assigns this node as the relay).
        let claims = SessionLeaseClaims {
            session_id: "relay-session-1".into(),
            egress_policy_id: "policy-1".into(),
            issued_at: 0,
            expires_at: 9_000,
            max_duration_secs: 9_000,
            max_bandwidth_mbps: 100,
            allowed_protocols: vec![Protocol::Https],
        };
        let lease = SessionLease::sign("k1", claims, &kp);
        mgr.activate_session(lease, 100).unwrap();

        // Session is active → internet_required must be true so the backhaul
        // management loop knows to keep firing hardware_keepalive_tick().
        assert!(
            mgr.internet_required(),
            "active relay session → internet_required must be true"
        );

        // Simulate heartbeat (as the node management loop would call it).
        mgr.heartbeat("relay-session-1", 200).unwrap();
        assert!(
            mgr.internet_required(),
            "internet_required must remain true after heartbeat"
        );

        // Session expires — evict it via expire_stale_sessions.
        // Use a timestamp past expires_at so the lease is considered expired.
        mgr.expire_stale_sessions(10_000, Duration::from_secs(60));
        assert!(
            !mgr.internet_required(),
            "no active sessions after expiry → internet_required must be false"
        );
    }

    #[test]
    fn internet_required_tracks_multiple_sessions() {
        let kp = key_pair();
        let mut mgr = make_mgr_for_keepalive(&kp);

        // Activate two sessions with different IDs.
        for (sid, policy) in [("relay-s1", "policy-1"), ("relay-s2", "policy-1")] {
            let claims = SessionLeaseClaims {
                session_id: sid.into(),
                egress_policy_id: policy.into(),
                issued_at: 0,
                expires_at: 9_000,
                max_duration_secs: 9_000,
                max_bandwidth_mbps: 50,
                allowed_protocols: vec![Protocol::Https],
            };
            let lease = SessionLease::sign("k1", claims, &kp);
            mgr.activate_session(lease, 100).unwrap();
        }

        assert_eq!(mgr.active_sessions(), 2);
        assert!(mgr.internet_required());

        // Expire both sessions.
        mgr.expire_stale_sessions(10_000, Duration::from_secs(60));
        assert_eq!(mgr.active_sessions(), 0);
        assert!(!mgr.internet_required());
    }
}
