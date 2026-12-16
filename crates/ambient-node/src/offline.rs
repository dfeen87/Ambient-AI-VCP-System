// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use ring::signature::{self, KeyPair};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trust_governance::{
    CanonicalEncoder, CredentialEnrollment, HybridAuthError, HybridKeyPair, HybridSignatureBundle,
    Permission, SecurityProfile, TrustRegistry, DOMAIN_HYBRID_PEER_SYNC_V1,
    DOMAIN_HYBRID_SESSION_LEASE_V1,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Protocol {
    Tcp,
    Udp,
    Http,
    Https,
    Quic,
}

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

/// Protected Phase 4A session lease claims bound to authorization epoch, nonce,
/// and canonical egress policy digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtectedSessionLeaseClaims {
    pub session_id: String,
    pub egress_policy_id: String,
    pub egress_policy_digest: [u8; 32],
    pub authorization_epoch: u64,
    pub nonce: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub max_duration_secs: u64,
    pub max_bandwidth_mbps: u64,
    pub allowed_protocols: Vec<Protocol>,
}

impl ProtectedSessionLeaseClaims {
    pub fn canonical_payload(&self) -> Vec<u8> {
        let mut enc = CanonicalEncoder::new(DOMAIN_HYBRID_SESSION_LEASE_V1);
        enc.push_str(&self.session_id);
        enc.push_str(&self.egress_policy_id);
        enc.push_bytes(&self.egress_policy_digest);
        enc.push_u64(self.authorization_epoch);
        enc.push_str(&self.nonce);
        enc.push_u64(self.issued_at);
        enc.push_u64(self.expires_at);
        enc.push_u64(self.max_duration_secs);
        enc.push_u64(self.max_bandwidth_mbps);
        enc.push_u64(self.allowed_protocols.len() as u64);
        for proto in &self.allowed_protocols {
            enc.push_str(&format!("{proto:?}"));
        }
        enc.finish()
    }
}

/// Protected Phase 4A session lease carrying conjunctive Ed25519 + ML-DSA-65 authorization.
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
    pub verification_keys: HashMap<String, Vec<u8>>,
    pub lease_metadata: HashMap<String, SessionLeaseClaims>,
    pub security_profile: SecurityProfile,
    pub trust_registry: Option<TrustRegistry>,
    offline_read_only: bool,
}

impl Default for LocalPolicyCache {
    fn default() -> Self {
        Self {
            allowed_protocols: HashSet::new(),
            egress_policies: HashMap::new(),
            verification_keys: HashMap::new(),
            lease_metadata: HashMap::new(),
            security_profile: SecurityProfile::LegacyClassical,
            trust_registry: None,
            offline_read_only: false,
        }
    }
}

impl LocalPolicyCache {
    /// Construct a policy cache configured for the Phase 4A [`SecurityProfile::ProtectedHybridPq`]
    /// profile backed by a governed [`TrustRegistry`].
    pub fn new_protected(trust_registry: TrustRegistry) -> Self {
        Self {
            allowed_protocols: HashSet::new(),
            egress_policies: HashMap::new(),
            verification_keys: HashMap::new(),
            lease_metadata: HashMap::new(),
            security_profile: SecurityProfile::ProtectedHybridPq,
            trust_registry: Some(trust_registry),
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
        let version = self.trust_registry.as_ref().map(|_| 1u64).unwrap_or(1u64);
        if let Some(registry) = self.trust_registry.as_mut() {
            let digest_hex = egress_policy_canonical_digest_hex(&policy);
            let epoch = registry.current_epoch();
            registry
                .reconcile_policy_version(&policy.id, version, &digest_hex, epoch)
                .map_err(|_| "policy version conflict in trust registry")?;
        }
        self.egress_policies.insert(policy.id.clone(), policy);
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
    sessions: HashMap<String, ActiveSession>,
}

impl LocalSessionManager {
    pub fn new(cache: LocalPolicyCache, audit_queue: PersistentAuditQueue) -> Self {
        Self {
            state: NodeState::OnlineControlPlane,
            cache,
            audit_queue,
            sessions: HashMap::new(),
        }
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

    /// Activate an offline session under the Phase 4A [`SecurityProfile::ProtectedHybridPq`] profile.
    ///
    /// Enforces:
    /// - Protected profile active (never allows classical-only fallback).
    /// - Conjunctive Ed25519 + ML-DSA-65 verification against a governed [`TrustRegistry`] credential
    ///   with [`Permission::AuthorizeSession`].
    /// - Strict authorization epoch matching and replay protection.
    /// - Policy existence and canonical `egress_policy_digest` contextual binding.
    pub fn activate_protected_session(
        &mut self,
        lease: ProtectedSessionLease,
        now: u64,
    ) -> Result<(), &'static str> {
        if self.cache.security_profile != SecurityProfile::ProtectedHybridPq {
            return Err("protected session requires ProtectedHybridPq security profile");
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

        let session = self.sessions.get_mut(session_id).ok_or("unknown session")?;

        if session.security_profile == SecurityProfile::ProtectedHybridPq {
            let registry = self
                .cache
                .trust_registry
                .as_ref()
                .ok_or("missing trust registry in protected mode")?;
            if session.authorization_epoch != Some(registry.current_epoch()) {
                self.sessions.remove(session_id);
                return Err("protected session invalidated by epoch transition");
            }
        }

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
        if !policy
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
        let session = self.sessions.get_mut(session_id).ok_or("unknown session")?;

        if session.security_profile == SecurityProfile::ProtectedHybridPq {
            let registry = self
                .cache
                .trust_registry
                .as_ref()
                .ok_or("missing trust registry in protected mode")?;
            if session.authorization_epoch != Some(registry.current_epoch()) {
                self.sessions.remove(session_id);
                return Err("protected session invalidated by epoch transition");
            }
        }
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

    /// Import governed policies and/or credential updates from a
    /// [`ProtectedPeerPolicySyncMessage`].
    ///
    /// Enforces strict separation between:
    /// 1. Peer relay authentication (`msg.peer_signature`, requires `RelayPeerSync` or `DistributePolicy`).
    /// 2. Policy distribution (`AuthorizedPolicyBundle.admin_signature`, requires independent `DistributePolicy`).
    /// 3. Trust-root / credential admission (`GovernedCredentialAction.governance_signature`, requires
    ///    independent `TrustRootAuthority` with `AdmitTrustRoot` / `ReplaceCredential`).
    ///
    /// A valid peer signature alone can NEVER introduce new verification keys or unauthorized policies.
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

        let registry = self
            .cache
            .trust_registry
            .as_mut()
            .ok_or("missing trust registry in protected mode")?;

        if msg.authorization_epoch != registry.current_epoch() {
            return Err("cross-epoch protected peer sync rejected");
        }

        // 1. Authenticate the relaying peer using conjunctive Ed25519 + ML-DSA-65.
        let peer_payload = msg.canonical_peer_payload();
        registry
            .verify_authorized_action(
                &msg.peer_signature,
                &peer_payload,
                Permission::RelayPeerSync,
                now,
            )
            .map_err(|_| "protected peer sync failed peer hybrid PQ authorization")?;

        // 2. Apply any governed credential admissions / replacements ONLY if
        //    independently authorized by a registered TrustRootAuthority.
        for action in &msg.credential_actions {
            match action {
                GovernedCredentialAction::Admit {
                    enrollment,
                    governance_signature,
                } => {
                    registry
                        .admit_credential(enrollment.clone(), governance_signature, now)
                        .map_err(|_| "unauthorized credential enrollment in peer sync")?;
                }
                GovernedCredentialAction::Replace {
                    old_key_id,
                    new_enrollment,
                    governance_signature,
                } => {
                    registry
                        .replace_credential(
                            old_key_id,
                            new_enrollment.clone(),
                            governance_signature,
                            now,
                        )
                        .map_err(|_| "unauthorized credential replacement in peer sync")?;
                }
            }
        }

        // 3. Validate and reconcile each policy under independent PolicyAdministrator
        //    (or TrustRootAuthority) authorization, rejecting stale or conflicting syncs.
        let mut applied = 0usize;
        for bundle in &msg.policies {
            let admin_payload = bundle.canonical_payload();
            registry
                .verify_authorized_action(
                    &bundle.admin_signature,
                    &admin_payload,
                    Permission::DistributePolicy,
                    now,
                )
                .map_err(|_| "policy bundle lacks independent administrative authorization")?;

            let digest_hex = egress_policy_canonical_digest_hex(&bundle.policy);
            let updated = registry
                .reconcile_policy_version(
                    &bundle.policy.id,
                    bundle.version,
                    &digest_hex,
                    bundle.authorization_epoch,
                )
                .map_err(|_| "stale or conflicting policy version rejected")?;

            if updated {
                self.cache
                    .egress_policies
                    .insert(bundle.policy.id.clone(), bundle.policy.clone());
                applied += 1;
            }
        }

        let _ = self.audit_queue.append(
            "protected_peer_sync_applied",
            &msg.sender_node_id,
            format!(
                "{} policy updates applied at epoch {}",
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
