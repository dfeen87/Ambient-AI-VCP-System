// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use crate::offline::ProtectedSessionLease;
use crate::policy_enforcement::{EndpointHost, Protocol, StructuredEgressPolicy};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::Path,
    str::FromStr,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{watch, RwLock},
};
use tracing::{debug, info, warn};
use trust_governance::{
    sha3_256_bytes, CredentialEnrollment, HybridSignatureBundle, TrustRegistry,
};

const MAX_GATEWAY_HANDSHAKE_BYTES: u64 = 16 * 1024;
const MAX_CONNECT_HEADER_BYTES: usize = 8 * 1024;
const MAX_CONNECT_HEADER_COUNT: usize = 64;

/// Deterministic host resolver abstraction for protected gateway/proxy outbound connections.
#[async_trait::async_trait]
pub trait OutboundResolver: Send + Sync + std::fmt::Debug {
    async fn resolve(&self, socket_target: &str) -> std::io::Result<Vec<SocketAddr>>;
}

/// Deterministic TCP connector abstraction enforcing numeric `SocketAddr` connections only.
#[async_trait::async_trait]
pub trait OutboundConnector: Send + Sync + std::fmt::Debug {
    async fn connect(&self, target: SocketAddr) -> std::io::Result<TcpStream>;
}

#[derive(Debug, Default)]
struct TokioOutboundResolver;

#[async_trait::async_trait]
impl OutboundResolver for TokioOutboundResolver {
    async fn resolve(&self, socket_target: &str) -> std::io::Result<Vec<SocketAddr>> {
        let iter = tokio::net::lookup_host(socket_target).await?;
        Ok(iter.collect())
    }
}

#[derive(Debug, Default)]
struct TokioOutboundConnector;

#[async_trait::async_trait]
impl OutboundConnector for TokioOutboundConnector {
    async fn connect(&self, target: SocketAddr) -> std::io::Result<TcpStream> {
        TcpStream::connect(target).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GatewaySecurityMode {
    /// Explicitly separated legacy compatibility mode (bearer token only).
    LegacyCompatibility,
    /// Phase 4B mandatory protected mode: requires governed hybrid PQ session leases,
    /// structured endpoint + resolved-IP enforcement, and active-stream revocation.
    ProtectedHybridPq,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtectedGatewaySession {
    pub lease: ProtectedSessionLease,
    pub channel_token: String,
    pub structured_policy: StructuredEgressPolicy,
}

#[derive(Debug, Clone)]
struct ProtectedGatewaySessionEntry {
    lease: ProtectedSessionLease,
    channel_token_hash: [u8; 32],
    structured_policy: StructuredEgressPolicy,
    active_tx: watch::Sender<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewaySession {
    pub session_id: String,
    pub session_token: String,
    pub egress_profile: String,
    pub destination_policy_id: String,
    pub allowed_destinations: Vec<String>,
    pub expires_at_epoch_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayConfig {
    pub listen_addr: String,
    pub connect_timeout_seconds: u64,
    pub idle_timeout_seconds: u64,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            listen_addr: "0.0.0.0:7000".to_string(),
            connect_timeout_seconds: 5,
            idle_timeout_seconds: 600,
        }
    }
}

#[derive(Debug, Clone)]
struct ProtectedSessionStore {
    gateway_id: String,
    sessions: Arc<RwLock<HashMap<String, ProtectedGatewaySessionEntry>>>,
    trust_registry: Arc<RwLock<TrustRegistry>>,
    resolver: Arc<dyn OutboundResolver>,
    connector: Arc<dyn OutboundConnector>,
    connect_timeout_override: Option<Duration>,
}

impl ProtectedSessionStore {
    fn new(gateway_id: String, trust_registry: Arc<RwLock<TrustRegistry>>) -> Self {
        Self {
            gateway_id,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            trust_registry,
            resolver: Arc::new(TokioOutboundResolver),
            connector: Arc::new(TokioOutboundConnector),
            connect_timeout_override: None,
        }
    }

    fn with_seams(
        mut self,
        resolver: Arc<dyn OutboundResolver>,
        connector: Arc<dyn OutboundConnector>,
        connect_timeout_override: Option<Duration>,
    ) -> Self {
        self.resolver = resolver;
        self.connector = connector;
        self.connect_timeout_override = connect_timeout_override;
        self
    }

    async fn admit_session(
        &self,
        session: ProtectedGatewaySession,
        now_epoch_secs: u64,
    ) -> Result<()> {
        if session.channel_token.is_empty() {
            anyhow::bail!("protected gateway session requires non-empty bound channel token");
        }
        if session.lease.claims.session_id.is_empty()
            || session.lease.claims.max_duration_secs == 0
            || session.lease.claims.max_bandwidth_mbps == 0
            || session.lease.claims.allowed_protocols.is_empty()
            || session.lease.claims.expires_at <= session.lease.claims.issued_at
            || session.lease.claims.offline_freshness_deadline <= session.lease.claims.issued_at
        {
            anyhow::bail!("malformed protected gateway session lease bounds");
        }
        {
            let map = self.sessions.read().await;
            if map.contains_key(&session.lease.claims.session_id) {
                anyhow::bail!(
                    "protected session '{}' is already active",
                    session.lease.claims.session_id
                );
            }
        }
        if session.lease.claims.audience != self.gateway_id {
            anyhow::bail!(
                "protected lease audience '{}' does not match gateway '{}'",
                session.lease.claims.audience,
                self.gateway_id
            );
        }
        if session.structured_policy.id != session.lease.claims.egress_policy_id {
            anyhow::bail!("structured policy id mismatch");
        }
        let expected_digest = session.structured_policy.canonical_digest();
        if session.lease.claims.egress_policy_digest != expected_digest {
            anyhow::bail!("protected lease egress_policy_digest does not match structured policy");
        }

        {
            let mut registry = self.trust_registry.write().await;
            session
                .lease
                .verify_with_registry(&mut registry, now_epoch_secs)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        let (active_tx, _) = watch::channel(true);
        let entry = ProtectedGatewaySessionEntry {
            lease: session.lease.clone(),
            channel_token_hash: sha3_256_bytes(session.channel_token.as_bytes()),
            structured_policy: session.structured_policy,
            active_tx,
        };
        let mut map = self.sessions.write().await;
        map.insert(session.lease.claims.session_id.clone(), entry);
        Ok(())
    }

    async fn revoke_session(&self, session_id: &str) -> bool {
        let mut map = self.sessions.write().await;
        if let Some(entry) = map.remove(session_id) {
            let _ = entry.active_tx.send(false);
            true
        } else {
            false
        }
    }

    async fn revoke_credential(
        &self,
        target_key_id: &str,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        {
            let mut registry = self.trust_registry.write().await;
            registry.revoke_credential(target_key_id, governance_auth, now_epoch_secs)?;
        }

        let mut map = self.sessions.write().await;
        let mut terminated = 0usize;
        map.retain(|_sid, entry| {
            let match_key = entry.lease.signature.signer_key_id == target_key_id;
            if match_key {
                let _ = entry.active_tx.send(false);
                terminated += 1;
            }
            !match_key
        });
        Ok(terminated)
    }

    async fn replace_credential(
        &self,
        old_key_id: &str,
        new_proposal: CredentialEnrollment,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        {
            let mut registry = self.trust_registry.write().await;
            registry.replace_credential(
                old_key_id,
                new_proposal,
                governance_auth,
                now_epoch_secs,
            )?;
        }

        let mut map = self.sessions.write().await;
        let mut terminated = 0usize;
        map.retain(|_sid, entry| {
            let match_key = entry.lease.signature.signer_key_id == old_key_id;
            if match_key {
                let _ = entry.active_tx.send(false);
                terminated += 1;
            }
            !match_key
        });
        Ok(terminated)
    }

    async fn advance_epoch(
        &self,
        new_epoch: u64,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        {
            let mut registry = self.trust_registry.write().await;
            registry.advance_epoch(new_epoch, governance_auth, now_epoch_secs)?;
        }

        let mut map = self.sessions.write().await;
        let mut terminated = 0usize;
        map.retain(|_sid, entry| {
            let stale = entry.lease.claims.authorization_epoch != new_epoch;
            if stale {
                let _ = entry.active_tx.send(false);
                terminated += 1;
            }
            !stale
        });
        Ok(terminated)
    }

    async fn authorize_and_connect(
        &self,
        session_id: &str,
        channel_token: &str,
        protocol: Protocol,
        destination: &str,
        connect_timeout: Duration,
    ) -> std::result::Result<
        (ProtectedGatewaySessionEntry, TcpStream, SocketAddr, u64),
        ProtectedRejection,
    > {
        let entry = {
            let map = self.sessions.read().await;
            map.get(session_id)
                .cloned()
                .ok_or_else(|| ProtectedRejection::Auth("unknown protected session_id".into()))?
        };

        let provided_hash = sha3_256_bytes(channel_token.as_bytes());
        if provided_hash != entry.channel_token_hash {
            return Err(ProtectedRejection::Auth(
                "invalid bound channel token for protected session".into(),
            ));
        }

        let now = now_unix_secs();
        let _ = validate_protected_entry_live(&entry, &self.trust_registry, now)
            .await
            .map_err(|e| ProtectedRejection::Auth(e.to_string()))?;

        if !entry.lease.claims.allowed_protocols.contains(&protocol) {
            return Err(ProtectedRejection::Policy(format!(
                "protocol {:?} not permitted by protected session lease",
                protocol
            )));
        }

        let parsed = entry
            .structured_policy
            .validate_destination(protocol, destination)
            .map_err(|e| {
                ProtectedRejection::Policy(format!("structured policy denied destination: {e}"))
            })?;

        let timeout_bounded = self
            .connect_timeout_override
            .unwrap_or(connect_timeout)
            .max(Duration::from_millis(5));
        let resolved_addrs: Vec<SocketAddr> = match parsed.host {
            EndpointHost::Ip(ip) => vec![SocketAddr::new(ip, parsed.port)],
            EndpointHost::Domain(_) => {
                match tokio::time::timeout(
                    timeout_bounded,
                    self.resolver.resolve(&parsed.socket_target()),
                )
                .await
                {
                    Ok(Ok(addrs)) => addrs,
                    Ok(Err(e)) => {
                        return Err(ProtectedRejection::Upstream(format!(
                            "DNS lookup failed for {}: {e}",
                            parsed.socket_target()
                        )));
                    }
                    Err(_) => {
                        return Err(ProtectedRejection::Timeout(format!(
                            "DNS resolution timed out for {}",
                            parsed.socket_target()
                        )));
                    }
                }
            }
        };

        let safe_addrs = entry
            .structured_policy
            .validate_resolved_addrs(&parsed, &resolved_addrs)
            .map_err(|e| {
                ProtectedRejection::Policy(format!("resolved address denied by policy: {e}"))
            })?;

        // Re-verify live session state, credential revocation, and lease expiry AFTER resolution
        // and BEFORE every numeric SocketAddr outbound connection attempt.
        let mut last_err: Option<(bool, String)> = None;
        for target_addr in safe_addrs {
            let live_entry = {
                let map = self.sessions.read().await;
                map.get(session_id).cloned().ok_or_else(|| {
                    ProtectedRejection::Auth(
                        "protected session revoked during resolution/connect".into(),
                    )
                })?
            };
            if !*live_entry.active_tx.borrow() {
                return Err(ProtectedRejection::Auth(
                    "protected session deactivated before outbound connect".into(),
                ));
            }
            let remaining_ttl =
                validate_protected_entry_live(&live_entry, &self.trust_registry, now_unix_secs())
                    .await
                    .map_err(|e| ProtectedRejection::Auth(e.to_string()))?;

            match tokio::time::timeout(timeout_bounded, self.connector.connect(target_addr)).await {
                Ok(Ok(stream)) => {
                    return Ok((live_entry, stream, target_addr, remaining_ttl));
                }
                Ok(Err(e)) => {
                    last_err = Some((
                        false,
                        format!("upstream connect to {target_addr} failed: {e}"),
                    ));
                }
                Err(_) => {
                    last_err = Some((true, format!("upstream connect to {target_addr} timed out")));
                }
            }
        }

        match last_err {
            Some((true, msg)) => Err(ProtectedRejection::Timeout(msg)),
            Some((false, msg)) => Err(ProtectedRejection::Upstream(msg)),
            None => Err(ProtectedRejection::Policy(
                "no authorized socket addresses available".into(),
            )),
        }
    }
}

#[derive(Debug)]
enum ProtectedRejection {
    Auth(String),
    Policy(String),
    Upstream(String),
    Timeout(String),
}

#[derive(Debug, Clone)]
pub struct DataPlaneGateway {
    config: GatewayConfig,
    mode: GatewaySecurityMode,
    sessions: Arc<RwLock<HashMap<String, GatewaySession>>>,
    protected_store: Option<ProtectedSessionStore>,
}

#[derive(Debug, Serialize, Deserialize)]
struct HandshakeRequest {
    session_id: String,
    session_token: String,
    destination: String,
}

impl DataPlaneGateway {
    /// Construct a legacy compatibility gateway (explicitly isolated from protected mode).
    pub fn new(config: GatewayConfig, sessions: Vec<GatewaySession>) -> Self {
        let map = sessions
            .into_iter()
            .map(|session| (session.session_id.clone(), session))
            .collect();
        Self {
            config,
            mode: GatewaySecurityMode::LegacyCompatibility,
            sessions: Arc::new(RwLock::new(map)),
            protected_store: None,
        }
    }

    /// Construct a Phase 4B protected gateway backed by a governed [`TrustRegistry`].
    ///
    /// Legacy bearer-token-only sessions are rejected in this mode.
    pub fn new_protected(
        config: GatewayConfig,
        gateway_id: impl Into<String>,
        trust_registry: Arc<RwLock<TrustRegistry>>,
    ) -> Self {
        Self {
            config,
            mode: GatewaySecurityMode::ProtectedHybridPq,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            protected_store: Some(ProtectedSessionStore::new(
                gateway_id.into(),
                trust_registry,
            )),
        }
    }

    pub fn security_mode(&self) -> GatewaySecurityMode {
        self.mode
    }

    /// Attach custom resolver/connector seams for deterministic protected enforcement verification.
    pub fn with_network_seams(
        mut self,
        resolver: Arc<dyn OutboundResolver>,
        connector: Arc<dyn OutboundConnector>,
        connect_timeout_override: Option<Duration>,
    ) -> Self {
        let store = self
            .protected_store
            .take()
            .expect("with_network_seams requires ProtectedHybridPq gateway mode");
        self.protected_store =
            Some(store.with_seams(resolver, connector, connect_timeout_override));
        self
    }

    pub async fn from_sessions_file(
        config: GatewayConfig,
        sessions_file: impl AsRef<Path>,
    ) -> Result<Self> {
        let data = tokio::fs::read_to_string(sessions_file)
            .await
            .context("failed to read gateway sessions file")?;
        let sessions: Vec<GatewaySession> =
            serde_json::from_str(&data).context("failed to parse gateway sessions JSON")?;
        Ok(Self::new(config, sessions))
    }

    /// Provision a legacy session into the gateway's live session store.
    ///
    /// In [`GatewaySecurityMode::ProtectedHybridPq`] mode this is a fail-closed no-op:
    /// legacy bearer sessions cannot obtain protected connectivity.
    pub async fn add_session(&self, session: GatewaySession) {
        if self.mode == GatewaySecurityMode::ProtectedHybridPq {
            warn!(
                session_id = %session.session_id,
                "refusing legacy bearer-only session in ProtectedHybridPq gateway mode"
            );
            return;
        }
        let mut sessions = self.sessions.write().await;
        sessions.insert(session.session_id.clone(), session);
    }

    /// Admit a protected hybrid PQ session after validating its lease against [`TrustRegistry`],
    /// binding `audience`, `channel_token`, and `structured_policy.canonical_digest()`.
    pub async fn add_protected_session(
        &self,
        session: ProtectedGatewaySession,
        now_epoch_secs: u64,
    ) -> Result<()> {
        let store = self
            .protected_store
            .as_ref()
            .context("gateway is not configured for ProtectedHybridPq mode")?;
        store.admit_session(session, now_epoch_secs).await
    }

    /// Remove a session from the gateway's live session store and immediately terminate
    /// any already-active relay streams bound to it.
    pub async fn revoke_session(&self, session_id: &str) -> bool {
        let legacy_removed = {
            let mut sessions = self.sessions.write().await;
            sessions.remove(session_id).is_some()
        };
        let protected_removed = match &self.protected_store {
            Some(store) => store.revoke_session(session_id).await,
            None => false,
        };
        legacy_removed || protected_removed
    }

    /// Revoke a signing credential under governance authorization and immediately terminate
    /// all active protected relay streams authorized by that credential.
    pub async fn revoke_credential(
        &self,
        target_key_id: &str,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        let store = self
            .protected_store
            .as_ref()
            .context("gateway is not configured for ProtectedHybridPq mode")?;
        store
            .revoke_credential(target_key_id, governance_auth, now_epoch_secs)
            .await
    }

    /// Replace a signing credential under governance authorization and immediately terminate
    /// all active protected relay streams authorized by the retired credential.
    pub async fn replace_credential(
        &self,
        old_key_id: &str,
        new_proposal: CredentialEnrollment,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        let store = self
            .protected_store
            .as_ref()
            .context("gateway is not configured for ProtectedHybridPq mode")?;
        store
            .replace_credential(old_key_id, new_proposal, governance_auth, now_epoch_secs)
            .await
    }

    /// Advance the gateway's authorization epoch under governance and immediately terminate
    /// all active streams from prior epochs.
    pub async fn advance_epoch(
        &self,
        new_epoch: u64,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        let store = self
            .protected_store
            .as_ref()
            .context("gateway is not configured for ProtectedHybridPq mode")?;
        store
            .advance_epoch(new_epoch, governance_auth, now_epoch_secs)
            .await
    }

    pub async fn run(self) -> Result<()> {
        let listener = TcpListener::bind(&self.config.listen_addr)
            .await
            .with_context(|| {
                format!(
                    "failed to bind gateway listener on {}",
                    self.config.listen_addr
                )
            })?;

        info!(listen_addr = %self.config.listen_addr, "data-plane gateway listening");

        loop {
            let (stream, peer_addr) = listener.accept().await?;
            let gateway = self.clone();
            tokio::spawn(async move {
                if let Err(err) = gateway.handle_connection(stream, peer_addr).await {
                    warn!(%peer_addr, "gateway connection terminated: {err:#}");
                }
            });
        }
    }

    async fn handle_connection(&self, mut stream: TcpStream, peer_addr: SocketAddr) -> Result<()> {
        let idle_timeout = Duration::from_secs(self.config.idle_timeout_seconds);

        let mut reader = BufReader::new(&mut stream);
        let mut handshake_line = String::new();

        let bytes_read = tokio::time::timeout(
            idle_timeout,
            (&mut reader)
                .take(MAX_GATEWAY_HANDSHAKE_BYTES + 1)
                .read_line(&mut handshake_line),
        )
        .await
        .context("handshake timeout")?
        .context("failed to read handshake")?;
        if bytes_read as u64 > MAX_GATEWAY_HANDSHAKE_BYTES || !handshake_line.ends_with('\n') {
            anyhow::bail!("gateway handshake exceeded maximum allowed size or missing newline");
        }

        let handshake: HandshakeRequest =
            serde_json::from_str(handshake_line.trim()).context("invalid handshake JSON")?;

        if self.mode == GatewaySecurityMode::ProtectedHybridPq {
            return self
                .handle_protected_connection(stream, peer_addr, handshake)
                .await;
        }

        let session = {
            let sessions = self.sessions.read().await;
            sessions
                .get(&handshake.session_id)
                .cloned()
                .context("unknown session_id")?
        };

        validate_session(&session, &handshake.session_token)?;
        validate_destination(&session, &handshake.destination)?;

        let destination = handshake.destination.clone();
        let mut upstream = tokio::time::timeout(
            Duration::from_secs(self.config.connect_timeout_seconds),
            TcpStream::connect(&destination),
        )
        .await
        .context("upstream connect timeout")?
        .with_context(|| format!("failed to connect upstream destination {destination}"))?;

        stream
            .write_all(b"OK\n")
            .await
            .context("failed to send handshake ack")?;

        let bytes_relayed = tokio::time::timeout(
            idle_timeout,
            tokio::io::copy_bidirectional(&mut stream, &mut upstream),
        )
        .await
        .context("relay idle timeout")?
        .context("relay I/O failure")?;

        info!(
            %peer_addr,
            session_id = %session.session_id,
            destination = %destination,
            from_client_bytes = bytes_relayed.0,
            from_upstream_bytes = bytes_relayed.1,
            "relay session completed"
        );

        Ok(())
    }

    async fn handle_protected_connection(
        &self,
        mut stream: TcpStream,
        peer_addr: SocketAddr,
        handshake: HandshakeRequest,
    ) -> Result<()> {
        let store = self
            .protected_store
            .as_ref()
            .context("missing protected store")?;
        let idle_timeout = Duration::from_secs(self.config.idle_timeout_seconds);
        let (entry, upstream, target_addr, remaining_ttl) = store
            .authorize_and_connect(
                &handshake.session_id,
                &handshake.session_token,
                Protocol::Tcp,
                &handshake.destination,
                Duration::from_secs(self.config.connect_timeout_seconds),
            )
            .await
            .map_err(|err| match err {
                ProtectedRejection::Auth(msg)
                | ProtectedRejection::Policy(msg)
                | ProtectedRejection::Upstream(msg)
                | ProtectedRejection::Timeout(msg) => anyhow::anyhow!("{msg}"),
            })?;

        stream
            .write_all(b"OK\n")
            .await
            .context("failed to send handshake ack")?;

        relay_protected_stream(
            stream,
            upstream,
            idle_timeout,
            remaining_ttl,
            entry.active_tx.subscribe(),
            "gateway",
            peer_addr,
            &entry.lease.claims.session_id,
            target_addr,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
async fn relay_protected_stream(
    mut client_stream: TcpStream,
    mut upstream: TcpStream,
    idle_timeout: Duration,
    remaining_ttl: u64,
    mut active_rx: watch::Receiver<bool>,
    boundary: &str,
    peer_addr: SocketAddr,
    session_id: &str,
    target_addr: SocketAddr,
) -> Result<()> {
    let session_ttl_sleep = tokio::time::sleep(Duration::from_secs(remaining_ttl));
    tokio::pin!(session_ttl_sleep);

    tokio::select! {
        relay_res = tokio::time::timeout(idle_timeout, tokio::io::copy_bidirectional(&mut client_stream, &mut upstream)) => {
            let bytes_relayed = relay_res
                .context("relay idle timeout")?
                .context("relay I/O failure")?;
            info!(
                %peer_addr,
                boundary,
                %session_id,
                destination = %target_addr,
                from_client_bytes = bytes_relayed.0,
                from_upstream_bytes = bytes_relayed.1,
                "protected relay session completed"
            );
        }
        _ = async {
            while *active_rx.borrow() {
                if active_rx.changed().await.is_err() {
                    break;
                }
            }
        } => {
            warn!(%peer_addr, boundary, %session_id, "active protected relay terminated immediately due to revocation or epoch transition");
            let _ = client_stream.shutdown().await;
            let _ = upstream.shutdown().await;
            anyhow::bail!("protected session revoked while stream was active");
        }
        _ = &mut session_ttl_sleep => {
            warn!(%peer_addr, boundary, %session_id, "active protected relay terminated due to lease/freshness expiration");
            let _ = client_stream.shutdown().await;
            let _ = upstream.shutdown().await;
            anyhow::bail!("protected session expired while stream was active");
        }
    }

    Ok(())
}

async fn validate_protected_entry_live(
    entry: &ProtectedGatewaySessionEntry,
    registry_lock: &Arc<RwLock<TrustRegistry>>,
    now: u64,
) -> Result<u64> {
    if now >= entry.lease.claims.expires_at {
        anyhow::bail!("protected session lease expired");
    }
    if now >= entry.lease.claims.offline_freshness_deadline {
        anyhow::bail!("protected session offline freshness window expired");
    }
    let registry = registry_lock.read().await;
    if !registry.is_credential_active_in_epoch(
        &entry.lease.signature.signer_key_id,
        entry.lease.claims.authorization_epoch,
    ) {
        anyhow::bail!("protected session signer credential revoked or epoch superseded");
    }
    let deadline = entry
        .lease
        .claims
        .expires_at
        .min(entry.lease.claims.offline_freshness_deadline);
    Ok(deadline.saturating_sub(now))
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time after epoch")
        .as_secs()
}

/// Configuration for the NCSI (Network Connectivity Status Indicator) spoof server.
///
/// When a VCP node provides internet access to connected endpoints, the endpoint's
/// OS may incorrectly report `ERR_INTERNET_DISCONNECTED` because its NCSI probes
/// travel via the broken direct internet path rather than through the VCP tunnel.
///
/// This server listens on a local address and returns valid NCSI-compatible HTTP
/// responses so that OS connectivity checks succeed when routed through the VCP
/// node, preventing false `ERR_INTERNET_DISCONNECTED` errors for connected clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NcsiSpoofConfig {
    /// Address and port to listen on for NCSI HTTP probes.
    pub listen_addr: String,
    /// Whether the NCSI spoof server is enabled.
    pub enabled: bool,
}

impl Default for NcsiSpoofConfig {
    fn default() -> Self {
        Self {
            listen_addr: "0.0.0.0:80".to_string(),
            enabled: false,
        }
    }
}

/// Lightweight HTTP server that serves NCSI-compatible responses to prevent
/// false `ERR_INTERNET_DISCONNECTED` errors on clients using this node as their
/// internet gateway.
///
/// Handles the following OS connectivity-check endpoints:
/// - **Windows NCSI**: `GET /connecttest.txt` → `"Microsoft Connect Test"` (HTTP 200)
/// - **Linux NetworkManager/GNOME**: `GET /check_network_status.txt` → `"NetworkManager is online\n"` (HTTP 200)
/// - **Generic / Ubuntu / Apple captive-portal checks**: any other path → HTTP 204 No Content
pub struct NcsiSpoofServer {
    config: NcsiSpoofConfig,
}

impl NcsiSpoofServer {
    pub fn new(config: NcsiSpoofConfig) -> Self {
        Self { config }
    }

    /// Start the NCSI spoof server.  Returns immediately when `config.enabled` is `false`.
    pub async fn run(self) -> Result<()> {
        if !self.config.enabled {
            return Ok(());
        }

        let listener = TcpListener::bind(&self.config.listen_addr)
            .await
            .with_context(|| {
                format!(
                    "failed to bind NCSI spoof server on {}",
                    self.config.listen_addr
                )
            })?;

        info!(listen_addr = %self.config.listen_addr, "NCSI spoof server listening");

        loop {
            let (stream, peer_addr) = listener.accept().await?;
            tokio::spawn(async move {
                if let Err(err) = handle_ncsi_connection(stream).await {
                    warn!(%peer_addr, "NCSI spoof connection error: {err:#}");
                }
            });
        }
    }
}

/// Returns `(HTTP status line, response body)` for a given NCSI request path.
///
/// Covers the main OS connectivity-probe endpoints:
/// - `/connecttest.txt` — Windows NCSI expects the exact string `"Microsoft Connect Test"`
/// - `/check_network_status.txt` — Linux NetworkManager/GNOME connectivity check
/// - all other paths — return HTTP 204 No Content (Ubuntu, Apple captive-portal, etc.)
fn ncsi_response_for_path(path: &str) -> (&'static str, &'static str) {
    match path {
        "/connecttest.txt" => ("200 OK", "Microsoft Connect Test"),
        "/check_network_status.txt" => ("200 OK", "NetworkManager is online\n"),
        _ => ("204 No Content", ""),
    }
}

/// Handle a single NCSI HTTP probe connection.
///
/// Reads the HTTP request line, drains the remaining headers, then writes a
/// minimal HTTP response that satisfies the OS connectivity check.
async fn handle_ncsi_connection(stream: TcpStream) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut request_line = String::new();

    // Read the HTTP request line with a short timeout so stale connections do
    // not hold resources indefinitely.
    match tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut request_line)).await {
        Err(_) => {
            debug!("NCSI request timed out; closing connection");
            return Ok(());
        }
        Ok(Err(e)) => {
            debug!("NCSI request read error: {e}; closing connection");
            return Ok(());
        }
        Ok(Ok(0)) => return Ok(()), // EOF before any data
        Ok(Ok(_)) => {}
    }

    // Drain all remaining request headers before sending the response so the
    // HTTP exchange is well-formed and the client reads the full response.
    loop {
        let mut header_line = String::new();
        match tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut header_line)).await
        {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Err(e)) => {
                debug!("NCSI header drain error: {e}");
                break;
            }
            Ok(Ok(_)) if header_line == "\r\n" || header_line == "\n" => break,
            _ => {}
        }
    }

    // Extract the request path from the first line, e.g. "GET /connecttest.txt HTTP/1.1"
    let path = request_line.split_whitespace().nth(1).unwrap_or("/");

    let (status, body) = ncsi_response_for_path(path);
    let len = body.len();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {len}\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{body}",
    );

    write_half
        .write_all(response.as_bytes())
        .await
        .context("failed to write NCSI response")?;

    Ok(())
}

/// Configuration for the HTTP CONNECT proxy that allows browsers on offline nodes
/// to route their traffic through a connected relay node, preventing
/// `ERR_INTERNET_DISCONNECTED` errors.
///
/// Configure the browser (or OS) to use `<node-ip>:<listen_port>` as its HTTP
/// proxy.  The browser will issue `CONNECT host:port HTTP/1.1` requests and
/// this server tunnels the underlying TCP stream to the real destination.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpConnectProxyConfig {
    /// Address and port for the proxy to listen on.
    pub listen_addr: String,
    /// Session bearer token required in the `Proxy-Authorization: Bearer <token>`
    /// request header. Set to an empty string to disable authentication
    /// (not recommended outside development).
    pub session_token: String,
    /// Whether the HTTP CONNECT proxy is enabled.
    pub enabled: bool,
    /// Seconds to wait when establishing a connection to the upstream destination.
    pub connect_timeout_secs: u64,
    /// Maximum idle seconds before an established tunnel is torn down.
    pub idle_timeout_secs: u64,
}

impl Default for HttpConnectProxyConfig {
    fn default() -> Self {
        Self {
            listen_addr: "0.0.0.0:3128".to_string(),
            session_token: String::new(),
            enabled: false,
            connect_timeout_secs: 10,
            idle_timeout_secs: 300,
        }
    }
}

/// HTTP CONNECT proxy that enables browsers on offline nodes to tunnel their
/// HTTPS traffic through a connected relay node.
///
/// ## How it works
///
/// 1. The disconnected device's browser is configured to use the relay node as
///    its HTTP proxy (e.g. `Settings → Network → Manual proxy → <relay-ip>:3128`).
/// 2. When the browser opens an HTTPS connection it sends:
///    ```text
///    CONNECT api.example.com:443 HTTP/1.1
///    Proxy-Authorization: Bearer <session_token>
///    ```
/// 3. This server validates the token, opens a TCP connection to
///    `api.example.com:443`, and replies with `200 Connection Established`.
/// 4. Bidirectional I/O is relayed between the browser and the destination so
///    the browser's TLS handshake and all subsequent encrypted traffic pass
///    through unchanged, preventing `ERR_INTERNET_DISCONNECTED`.
///
/// Only the `CONNECT` method is supported.  Unauthenticated plain-HTTP
/// proxying (`GET http://...`) is intentionally not implemented to avoid open
/// relay abuse.
#[derive(Clone)]
pub struct HttpConnectProxy {
    config: HttpConnectProxyConfig,
    mode: GatewaySecurityMode,
    protected_store: Option<ProtectedSessionStore>,
}

impl HttpConnectProxy {
    /// Construct a legacy compatibility HTTP CONNECT proxy.
    pub fn new(config: HttpConnectProxyConfig) -> Self {
        Self {
            config,
            mode: GatewaySecurityMode::LegacyCompatibility,
            protected_store: None,
        }
    }

    /// Construct a Phase 4B protected HTTP CONNECT proxy backed by a governed [`TrustRegistry`].
    ///
    /// Legacy static `session_token` authentication alone is never accepted in this mode: callers
    /// must authenticate with an admitted [`ProtectedGatewaySession`] via either:
    /// - `X-Ambient-Session-Id: <session_id>` + `Proxy-Authorization: Bearer <channel_token>`, or
    /// - `Proxy-Authorization: Bearer <session_id>:<channel_token>`.
    pub fn new_protected(
        config: HttpConnectProxyConfig,
        proxy_id: impl Into<String>,
        trust_registry: Arc<RwLock<TrustRegistry>>,
    ) -> Self {
        Self {
            config,
            mode: GatewaySecurityMode::ProtectedHybridPq,
            protected_store: Some(ProtectedSessionStore::new(proxy_id.into(), trust_registry)),
        }
    }

    pub fn security_mode(&self) -> GatewaySecurityMode {
        self.mode
    }

    /// Attach custom resolver/connector seams for deterministic protected enforcement verification.
    pub fn with_network_seams(
        mut self,
        resolver: Arc<dyn OutboundResolver>,
        connector: Arc<dyn OutboundConnector>,
        connect_timeout_override: Option<Duration>,
    ) -> Self {
        let store = self
            .protected_store
            .take()
            .expect("with_network_seams requires ProtectedHybridPq HTTP CONNECT proxy mode");
        self.protected_store =
            Some(store.with_seams(resolver, connector, connect_timeout_override));
        self
    }

    pub async fn add_protected_session(
        &self,
        session: ProtectedGatewaySession,
        now_epoch_secs: u64,
    ) -> Result<()> {
        let store = self
            .protected_store
            .as_ref()
            .context("HTTP CONNECT proxy is not configured for ProtectedHybridPq mode")?;
        store.admit_session(session, now_epoch_secs).await
    }

    pub async fn revoke_session(&self, session_id: &str) -> bool {
        match &self.protected_store {
            Some(store) => store.revoke_session(session_id).await,
            None => false,
        }
    }

    pub async fn revoke_credential(
        &self,
        target_key_id: &str,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        let store = self
            .protected_store
            .as_ref()
            .context("HTTP CONNECT proxy is not configured for ProtectedHybridPq mode")?;
        store
            .revoke_credential(target_key_id, governance_auth, now_epoch_secs)
            .await
    }

    pub async fn replace_credential(
        &self,
        old_key_id: &str,
        new_proposal: CredentialEnrollment,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        let store = self
            .protected_store
            .as_ref()
            .context("HTTP CONNECT proxy is not configured for ProtectedHybridPq mode")?;
        store
            .replace_credential(old_key_id, new_proposal, governance_auth, now_epoch_secs)
            .await
    }

    pub async fn advance_epoch(
        &self,
        new_epoch: u64,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<usize> {
        let store = self
            .protected_store
            .as_ref()
            .context("HTTP CONNECT proxy is not configured for ProtectedHybridPq mode")?;
        store
            .advance_epoch(new_epoch, governance_auth, now_epoch_secs)
            .await
    }

    /// Start the HTTP CONNECT proxy.  Returns immediately when
    /// `config.enabled` is `false`.
    pub async fn run(self) -> Result<()> {
        if !self.config.enabled {
            return Ok(());
        }

        let listener = TcpListener::bind(&self.config.listen_addr)
            .await
            .with_context(|| {
                format!(
                    "failed to bind HTTP CONNECT proxy on {}",
                    self.config.listen_addr
                )
            })?;

        info!(
            listen_addr = %self.config.listen_addr,
            mode = ?self.mode,
            "HTTP CONNECT proxy listening"
        );

        let config = Arc::new(self.config);
        let protected_store = self.protected_store.clone();
        loop {
            let (stream, peer_addr) = listener.accept().await?;
            let cfg = config.clone();
            let store = protected_store.clone();
            let mode = self.mode;
            tokio::spawn(async move {
                if let Err(err) = handle_connect_proxy(stream, peer_addr, cfg, mode, store).await {
                    warn!(%peer_addr, "HTTP CONNECT proxy connection error: {err:#}");
                }
            });
        }
    }
}

/// Parse an HTTP header line case-insensitively on the field name while preserving value case.
fn parse_header_ci<'a>(line: &'a str, header_name: &str) -> Option<&'a str> {
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    let (name, value) = trimmed.split_once(':')?;
    if name.trim().eq_ignore_ascii_case(header_name) {
        Some(value.trim())
    } else {
        None
    }
}

/// Extract a Bearer token case-insensitively on the scheme name while preserving token case.
fn extract_bearer_token(header_val: &str) -> Option<&str> {
    let (scheme, token) = header_val.trim().split_once(char::is_whitespace)?;
    if scheme.eq_ignore_ascii_case("bearer") {
        let t = token.trim();
        if !t.is_empty() {
            return Some(t);
        }
    }
    None
}

/// Handle one browser connection to the HTTP CONNECT proxy.
async fn handle_connect_proxy(
    stream: TcpStream,
    peer_addr: SocketAddr,
    config: Arc<HttpConnectProxyConfig>,
    mode: GatewaySecurityMode,
    protected_store: Option<ProtectedSessionStore>,
) -> Result<()> {
    let idle_timeout = Duration::from_secs(config.idle_timeout_secs);
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    // Read the HTTP request line, e.g. "CONNECT api.example.com:443 HTTP/1.1\r\n"
    let mut request_line = String::new();
    match tokio::time::timeout(
        idle_timeout,
        (&mut reader)
            .take((MAX_CONNECT_HEADER_BYTES + 1) as u64)
            .read_line(&mut request_line),
    )
    .await
    {
        Err(_) => {
            debug!("HTTP CONNECT request line timed out; closing connection");
            return Ok(());
        }
        Ok(Err(e)) => {
            debug!("HTTP CONNECT request line read error: {e}; closing connection");
            return Ok(());
        }
        Ok(Ok(0)) => return Ok(()), // EOF before any data
        Ok(Ok(n)) if n > MAX_CONNECT_HEADER_BYTES => {
            write_half
                .write_all(
                    b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            return Ok(());
        }
        Ok(Ok(_)) => {}
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("").to_string();

    // Only the CONNECT method is supported.
    if method != "CONNECT" {
        write_half
            .write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
        return Ok(());
    }

    if target.is_empty() {
        write_half
            .write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
        return Ok(());
    }

    // Drain remaining request headers; capture Proxy-Authorization and optional X-Ambient-Session-Id.
    let mut proxy_auth: Option<String> = None;
    let mut header_session_id: Option<String> = None;
    let mut header_count = 0usize;
    loop {
        if header_count >= MAX_CONNECT_HEADER_COUNT {
            write_half
                .write_all(
                    b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            return Ok(());
        }
        let mut header = String::new();
        match tokio::time::timeout(
            idle_timeout,
            (&mut reader)
                .take((MAX_CONNECT_HEADER_BYTES + 1) as u64)
                .read_line(&mut header),
        )
        .await
        {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Err(e)) => {
                debug!("HTTP CONNECT header drain error: {e}");
                break;
            }
            Ok(Ok(n)) if n > MAX_CONNECT_HEADER_BYTES => {
                write_half
                    .write_all(
                        b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                return Ok(());
            }
            Ok(Ok(_)) if header == "\r\n" || header == "\n" => break,
            Ok(Ok(_)) => {
                header_count += 1;
                if let Some(val) = parse_header_ci(&header, "proxy-authorization") {
                    proxy_auth = Some(val.to_string());
                } else if let Some(val) = parse_header_ci(&header, "x-ambient-session-id") {
                    header_session_id = Some(val.to_string());
                }
            }
        }
    }

    if mode == GatewaySecurityMode::ProtectedHybridPq {
        let store = match protected_store.as_ref() {
            Some(s) => s,
            None => {
                write_half
                    .write_all(
                        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                return Ok(());
            }
        };

        let bearer = match proxy_auth.as_deref().and_then(extract_bearer_token) {
            Some(b) => b,
            None => {
                write_half
                    .write_all(
                        b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Bearer\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                return Ok(());
            }
        };

        let (session_id, channel_token) = if let Some(sid) = header_session_id.as_deref() {
            (sid, bearer)
        } else if let Some((sid, tok)) = bearer.split_once(':') {
            (sid, tok)
        } else {
            write_half
                .write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Bearer\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            return Ok(());
        };

        let (entry, upstream, target_addr, remaining_ttl) = match store
            .authorize_and_connect(
                session_id,
                channel_token,
                Protocol::Tcp,
                &target,
                Duration::from_secs(config.connect_timeout_secs),
            )
            .await
        {
            Ok(v) => v,
            Err(ProtectedRejection::Auth(msg)) => {
                warn!(%peer_addr, target = %target, "protected CONNECT auth rejected: {msg}");
                write_half
                    .write_all(
                        b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Bearer\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                return Ok(());
            }
            Err(ProtectedRejection::Policy(msg)) => {
                warn!(%peer_addr, target = %target, "protected CONNECT policy denied: {msg}");
                write_half
                    .write_all(
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                return Ok(());
            }
            Err(ProtectedRejection::Upstream(msg)) => {
                warn!(%peer_addr, target = %target, "protected CONNECT upstream failed: {msg}");
                write_half
                    .write_all(
                        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                return Ok(());
            }
            Err(ProtectedRejection::Timeout(msg)) => {
                warn!(%peer_addr, target = %target, "protected CONNECT timed out: {msg}");
                write_half
                    .write_all(
                        b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await?;
                return Ok(());
            }
        };

        write_half
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .context("failed to send 200 Connection Established")?;

        let client_stream = reader
            .into_inner()
            .reunite(write_half)
            .context("failed to reunite TCP stream halves")?;

        return relay_protected_stream(
            client_stream,
            upstream,
            idle_timeout,
            remaining_ttl,
            entry.active_tx.subscribe(),
            "http_connect",
            peer_addr,
            &entry.lease.claims.session_id,
            target_addr,
        )
        .await;
    }

    // Legacy compatibility mode: validate static bearer token when configured.
    if !config.session_token.is_empty() {
        let provided = proxy_auth
            .as_deref()
            .and_then(extract_bearer_token)
            .unwrap_or("");
        if provided != config.session_token {
            write_half
                .write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Bearer\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            return Ok(());
        }
    }

    // Connect to the upstream destination.
    let mut upstream = match tokio::time::timeout(
        Duration::from_secs(config.connect_timeout_secs),
        TcpStream::connect(&target),
    )
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            warn!(target = %target, "HTTP CONNECT upstream connect failed: {e}");
            write_half
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            return Ok(());
        }
        Err(_) => {
            write_half
                .write_all(
                    b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await?;
            return Ok(());
        }
    };

    // Inform the browser that the tunnel is established.
    write_half
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .context("failed to send 200 Connection Established")?;

    // Reunite the split halves and relay bidirectionally.
    let mut client_stream = reader
        .into_inner()
        .reunite(write_half)
        .context("failed to reunite TCP stream halves")?;

    let bytes_relayed = tokio::time::timeout(
        idle_timeout,
        tokio::io::copy_bidirectional(&mut client_stream, &mut upstream),
    )
    .await
    .context("HTTP CONNECT relay idle timeout")?
    .context("HTTP CONNECT relay I/O failure")?;

    debug!(
        target = %target,
        from_client_bytes = bytes_relayed.0,
        from_upstream_bytes = bytes_relayed.1,
        "HTTP CONNECT tunnel closed"
    );

    Ok(())
}

fn validate_session(session: &GatewaySession, provided_token: &str) -> Result<()> {
    if session.session_token != provided_token {
        anyhow::bail!("invalid session token");
    }

    let now = now_unix_secs();
    if now >= session.expires_at_epoch_seconds {
        anyhow::bail!("session expired");
    }

    Ok(())
}

fn validate_destination(session: &GatewaySession, destination: &str) -> Result<()> {
    let (host, _port) = split_host_port(destination)?;

    if matches!(session.egress_profile.as_str(), "allowlist_domains") {
        let allowed = session
            .allowed_destinations
            .iter()
            .any(|rule| host_matches_rule(&host, rule));

        if !allowed {
            anyhow::bail!(
                "destination {} is not allowed by policy {}",
                destination,
                session.destination_policy_id
            );
        }
    }

    if host.parse::<IpAddr>().is_ok() && session.egress_profile == "protocol_limited" {
        anyhow::bail!("protocol_limited profile requires DNS hostname destination");
    }

    Ok(())
}

fn split_host_port(destination: &str) -> Result<(String, u16)> {
    if let Ok(socket_addr) = SocketAddr::from_str(destination) {
        return Ok((socket_addr.ip().to_string(), socket_addr.port()));
    }

    let (host, port_str) = destination
        .rsplit_once(':')
        .context("destination must be host:port")?;

    let host = host.trim().to_lowercase();
    if host.is_empty() {
        anyhow::bail!("destination host cannot be empty");
    }

    let port = port_str
        .parse::<u16>()
        .context("destination port must be numeric")?;
    if port == 0 {
        anyhow::bail!("destination port must be > 0");
    }

    Ok((host, port))
}

fn host_matches_rule(host: &str, rule: &str) -> bool {
    let rule = rule.trim().to_lowercase();
    if rule.is_empty() {
        return false;
    }

    if let Some(suffix) = rule.strip_prefix("*.") {
        return host == suffix || host.ends_with(&format!(".{suffix}"));
    }

    host == rule
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn sample_session() -> GatewaySession {
        GatewaySession {
            session_id: "sess_123".to_string(),
            session_token: "cs_token".to_string(),
            egress_profile: "allowlist_domains".to_string(),
            destination_policy_id: "policy_web_basic_v1".to_string(),
            allowed_destinations: vec!["127.0.0.1".to_string(), "*.example.com".to_string()],
            expires_at_epoch_seconds: now_unix_secs() + 300,
        }
    }

    #[tokio::test]
    async fn add_session_allows_relay() {
        let gateway = DataPlaneGateway::new(GatewayConfig::default(), vec![]);

        // No sessions initially – unknown session_id should cause a relay failure.
        let sessions_before = gateway.sessions.read().await;
        assert!(sessions_before.is_empty());
        drop(sessions_before);

        // After adding a session the gateway can look it up.
        let session = sample_session();
        gateway.add_session(session.clone()).await;

        let sessions_after = gateway.sessions.read().await;
        assert!(sessions_after.contains_key(&session.session_id));
    }

    #[tokio::test]
    async fn revoke_session_removes_existing() {
        let session = sample_session();
        let gateway = DataPlaneGateway::new(GatewayConfig::default(), vec![session.clone()]);

        // Session present before revocation.
        let before = gateway.sessions.read().await;
        assert!(before.contains_key(&session.session_id));
        drop(before);

        // Revoke returns true and session is gone.
        let removed = gateway.revoke_session(&session.session_id).await;
        assert!(removed);

        let after = gateway.sessions.read().await;
        assert!(!after.contains_key(&session.session_id));
    }

    #[tokio::test]
    async fn revoke_session_returns_false_when_not_present() {
        let gateway = DataPlaneGateway::new(GatewayConfig::default(), vec![]);
        let removed = gateway.revoke_session("nonexistent_session").await;
        assert!(!removed);
    }

    #[tokio::test]
    async fn revoke_session_prevents_relay_after_endpoint_disconnects() {
        // Simulate the lifecycle: session added when endpoint connects, revoked when it leaves.
        let session = sample_session();
        let gateway = DataPlaneGateway::new(GatewayConfig::default(), vec![]);

        gateway.add_session(session.clone()).await;
        assert!(gateway
            .sessions
            .read()
            .await
            .contains_key(&session.session_id));

        // Endpoint disconnects → revoke so the node no longer relays for it.
        let removed = gateway.revoke_session(&session.session_id).await;
        assert!(removed);
        assert!(gateway.sessions.read().await.is_empty());
    }

    #[test]
    fn validates_allowlist_destinations() {
        let session = sample_session();
        assert!(validate_destination(&session, "127.0.0.1:8080").is_ok());
        assert!(validate_destination(&session, "api.example.com:443").is_ok());
        assert!(validate_destination(&session, "evil.com:443").is_err());
    }

    #[tokio::test]
    async fn relays_traffic_end_to_end() {
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo_listener.local_addr().unwrap();

        tokio::spawn(async move {
            if let Ok((mut socket, _)) = echo_listener.accept().await {
                let mut buf = [0u8; 1024];
                let n = socket.read(&mut buf).await.unwrap();
                socket.write_all(&buf[..n]).await.unwrap();
            }
        });

        let mut session = sample_session();
        session.allowed_destinations = vec!["127.0.0.1".to_string()];

        let gateway = DataPlaneGateway::new(
            GatewayConfig {
                listen_addr: "127.0.0.1:0".to_string(),
                connect_timeout_seconds: 5,
                idle_timeout_seconds: 30,
            },
            vec![session],
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway_addr = listener.local_addr().unwrap();
        drop(listener);

        let run_gateway = DataPlaneGateway {
            config: GatewayConfig {
                listen_addr: gateway_addr.to_string(),
                connect_timeout_seconds: 5,
                idle_timeout_seconds: 30,
            },
            mode: GatewaySecurityMode::LegacyCompatibility,
            sessions: gateway.sessions.clone(),
            protected_store: None,
        };

        tokio::spawn(async move {
            if let Err(err) = run_gateway.run().await {
                tracing::error!("gateway terminated in test: {err:#}");
            }
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

        let mut client = TcpStream::connect(gateway_addr).await.unwrap();
        let handshake = serde_json::json!({
            "session_id": "sess_123",
            "session_token": "cs_token",
            "destination": format!("127.0.0.1:{}", echo_addr.port()),
        })
        .to_string();

        client.write_all(handshake.as_bytes()).await.unwrap();
        client.write_all(b"\n").await.unwrap();

        let mut ack = [0u8; 3];
        client.read_exact(&mut ack).await.unwrap();
        assert_eq!(&ack, b"OK\n");

        client.write_all(b"hello relay").await.unwrap();
        let mut echoed = vec![0u8; 11];
        client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"hello relay");
    }

    // -----------------------------------------------------------------------
    // NCSI spoof server tests
    // -----------------------------------------------------------------------

    #[test]
    fn ncsi_response_windows_connecttest() {
        let (status, body) = ncsi_response_for_path("/connecttest.txt");
        assert_eq!(status, "200 OK");
        assert_eq!(body, "Microsoft Connect Test");
    }

    #[test]
    fn ncsi_response_networkmanager_check() {
        let (status, body) = ncsi_response_for_path("/check_network_status.txt");
        assert_eq!(status, "200 OK");
        assert_eq!(body, "NetworkManager is online\n");
    }

    #[test]
    fn ncsi_response_unknown_path_returns_no_content() {
        let (status, body) = ncsi_response_for_path("/");
        assert_eq!(status, "204 No Content");
        assert_eq!(body, "");

        let (status2, body2) = ncsi_response_for_path("/generate_204");
        assert_eq!(status2, "204 No Content");
        assert_eq!(body2, "");
    }

    #[tokio::test]
    async fn ncsi_spoof_server_disabled_exits_immediately() {
        let config = NcsiSpoofConfig {
            listen_addr: "127.0.0.1:0".to_string(),
            enabled: false,
        };
        let server = NcsiSpoofServer::new(config);
        let result = server.run().await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn ncsi_spoof_server_serves_windows_ncsi_response() {
        use tokio::io::AsyncReadExt;

        // Bind an ephemeral port to find a free address, then release it so
        // NcsiSpoofServer can bind to it.
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        let config = NcsiSpoofConfig {
            listen_addr: addr.to_string(),
            enabled: true,
        };

        let server = NcsiSpoofServer::new(config);
        tokio::spawn(async move {
            let _ = server.run().await;
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

        let mut client = TcpStream::connect(addr).await.unwrap();
        let request = b"GET /connecttest.txt HTTP/1.1\r\nHost: www.msftconnecttest.com\r\nConnection: close\r\n\r\n";
        client.write_all(request).await.unwrap();

        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let response_str = std::str::from_utf8(&response).unwrap();

        assert!(
            response_str.contains("200 OK"),
            "expected HTTP 200, got: {response_str}"
        );
        assert!(
            response_str.contains("Microsoft Connect Test"),
            "expected NCSI body, got: {response_str}"
        );
    }

    #[tokio::test]
    async fn ncsi_spoof_server_serves_networkmanager_response() {
        use tokio::io::AsyncReadExt;

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        let config = NcsiSpoofConfig {
            listen_addr: addr.to_string(),
            enabled: true,
        };

        let server = NcsiSpoofServer::new(config);
        tokio::spawn(async move {
            let _ = server.run().await;
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

        let mut client = TcpStream::connect(addr).await.unwrap();
        let request = b"GET /check_network_status.txt HTTP/1.1\r\nHost: nmcheck.gnome.org\r\nConnection: close\r\n\r\n";
        client.write_all(request).await.unwrap();

        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let response_str = std::str::from_utf8(&response).unwrap();

        assert!(
            response_str.contains("200 OK"),
            "expected HTTP 200, got: {response_str}"
        );
        assert!(
            response_str.contains("NetworkManager is online"),
            "expected NM body, got: {response_str}"
        );
    }

    #[tokio::test]
    async fn ncsi_spoof_server_serves_generic_no_content() {
        use tokio::io::AsyncReadExt;

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        let config = NcsiSpoofConfig {
            listen_addr: addr.to_string(),
            enabled: true,
        };

        let server = NcsiSpoofServer::new(config);
        tokio::spawn(async move {
            let _ = server.run().await;
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

        let mut client = TcpStream::connect(addr).await.unwrap();
        let request =
            b"GET / HTTP/1.1\r\nHost: connectivity-check.ubuntu.com\r\nConnection: close\r\n\r\n";
        client.write_all(request).await.unwrap();

        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let response_str = std::str::from_utf8(&response).unwrap();

        assert!(
            response_str.contains("204 No Content"),
            "expected HTTP 204, got: {response_str}"
        );
    }

    // -----------------------------------------------------------------------
    // HTTP CONNECT proxy tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn http_connect_proxy_disabled_exits_immediately() {
        let config = HttpConnectProxyConfig {
            listen_addr: "127.0.0.1:0".to_string(),
            session_token: String::new(),
            enabled: false,
            connect_timeout_secs: 5,
            idle_timeout_secs: 30,
        };
        let proxy = HttpConnectProxy::new(config);
        let result = proxy.run().await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn http_connect_proxy_rejects_non_connect_method() {
        use tokio::io::AsyncReadExt;

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        let config = HttpConnectProxyConfig {
            listen_addr: addr.to_string(),
            session_token: String::new(),
            enabled: true,
            connect_timeout_secs: 5,
            idle_timeout_secs: 30,
        };
        let proxy = HttpConnectProxy::new(config);
        tokio::spawn(async move {
            let _ = proxy.run().await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();

        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let response_str = std::str::from_utf8(&response).unwrap();

        assert!(
            response_str.contains("405 Method Not Allowed"),
            "expected 405, got: {response_str}"
        );
    }

    #[tokio::test]
    async fn http_connect_proxy_rejects_missing_auth_token() {
        use tokio::io::AsyncReadExt;

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        let config = HttpConnectProxyConfig {
            listen_addr: addr.to_string(),
            session_token: "secret-token".to_string(),
            enabled: true,
            connect_timeout_secs: 5,
            idle_timeout_secs: 30,
        };
        let proxy = HttpConnectProxy::new(config);
        tokio::spawn(async move {
            let _ = proxy.run().await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let mut client = TcpStream::connect(addr).await.unwrap();
        // Send CONNECT without a Proxy-Authorization header.
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();

        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let response_str = std::str::from_utf8(&response).unwrap();

        assert!(
            response_str.contains("407 Proxy Authentication Required"),
            "expected 407, got: {response_str}"
        );
    }

    #[tokio::test]
    async fn http_connect_proxy_rejects_wrong_auth_token() {
        use tokio::io::AsyncReadExt;

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        let config = HttpConnectProxyConfig {
            listen_addr: addr.to_string(),
            session_token: "secret-token".to_string(),
            enabled: true,
            connect_timeout_secs: 5,
            idle_timeout_secs: 30,
        };
        let proxy = HttpConnectProxy::new(config);
        tokio::spawn(async move {
            let _ = proxy.run().await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nProxy-Authorization: Bearer wrong-token\r\n\r\n")
            .await
            .unwrap();

        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let response_str = std::str::from_utf8(&response).unwrap();

        assert!(
            response_str.contains("407 Proxy Authentication Required"),
            "expected 407, got: {response_str}"
        );
    }

    #[tokio::test]
    async fn http_connect_proxy_tunnels_traffic_end_to_end() {
        use tokio::io::AsyncReadExt;

        // Spawn a simple echo server to act as the upstream destination.
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = echo_listener.accept().await {
                let mut buf = [0u8; 1024];
                let n = socket.read(&mut buf).await.unwrap();
                socket.write_all(&buf[..n]).await.unwrap();
            }
        });

        // Spawn the HTTP CONNECT proxy.
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = probe.local_addr().unwrap();
        drop(probe);

        let config = HttpConnectProxyConfig {
            listen_addr: proxy_addr.to_string(),
            session_token: "proxy-token".to_string(),
            enabled: true,
            connect_timeout_secs: 5,
            idle_timeout_secs: 30,
        };
        let proxy = HttpConnectProxy::new(config);
        tokio::spawn(async move {
            let _ = proxy.run().await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Connect as a browser would.
        let mut client = TcpStream::connect(proxy_addr).await.unwrap();
        let connect_request = format!(
            "CONNECT 127.0.0.1:{} HTTP/1.1\r\nProxy-Authorization: Bearer proxy-token\r\nHost: 127.0.0.1\r\n\r\n",
            echo_addr.port()
        );
        client.write_all(connect_request.as_bytes()).await.unwrap();

        // Read the 200 Connection Established response.
        let mut header_buf = [0u8; 256];
        let n = client.read(&mut header_buf).await.unwrap();
        let header_str = std::str::from_utf8(&header_buf[..n]).unwrap();
        assert!(
            header_str.contains("200 Connection Established"),
            "expected 200, got: {header_str}"
        );

        // Send data through the established tunnel and verify the echo.
        client.write_all(b"hello proxy").await.unwrap();
        let mut echoed = vec![0u8; 11];
        client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"hello proxy");
    }

    #[tokio::test]
    async fn http_connect_proxy_no_auth_required_when_token_empty() {
        use tokio::io::AsyncReadExt;

        // Echo server.
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = echo_listener.accept().await {
                let mut buf = [0u8; 64];
                let n = socket.read(&mut buf).await.unwrap();
                socket.write_all(&buf[..n]).await.unwrap();
            }
        });

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = probe.local_addr().unwrap();
        drop(probe);

        // session_token is empty → no auth check.
        let config = HttpConnectProxyConfig {
            listen_addr: proxy_addr.to_string(),
            session_token: String::new(),
            enabled: true,
            connect_timeout_secs: 5,
            idle_timeout_secs: 30,
        };
        let proxy = HttpConnectProxy::new(config);
        tokio::spawn(async move {
            let _ = proxy.run().await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;

        let mut client = TcpStream::connect(proxy_addr).await.unwrap();
        let connect_request = format!(
            "CONNECT 127.0.0.1:{} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            echo_addr.port()
        );
        client.write_all(connect_request.as_bytes()).await.unwrap();

        let mut header_buf = [0u8; 256];
        let n = client.read(&mut header_buf).await.unwrap();
        let header_str = std::str::from_utf8(&header_buf[..n]).unwrap();
        assert!(
            header_str.contains("200 Connection Established"),
            "expected 200 without auth, got: {header_str}"
        );

        client.write_all(b"no-auth").await.unwrap();
        let mut echoed = vec![0u8; 7];
        client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"no-auth");
    }
}
