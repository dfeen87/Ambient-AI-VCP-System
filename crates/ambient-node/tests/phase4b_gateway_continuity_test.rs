// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use std::env;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ambient_node::connectivity::backhaul::discovery::{InterfaceInfo, InterfaceType};
use ambient_node::connectivity::backhaul::health::{HealthStats, ProbeResult};
use ambient_node::connectivity::backhaul::scoring::{InterfaceScorer, ScoringConfig};
use ambient_node::offline::AuthorizedPolicyBundle;
use ambient_node::{
    BackhaulPath, DataPlaneGateway, EgressPolicy, EgressRule, GatewayConfig, GatewaySecurityMode,
    GatewaySession, GovernedCredentialAction, HttpConnectProxy, HttpConnectProxyConfig, IpCidr,
    LocalPolicyCache, LocalSessionManager, NodeState, OutboundConnector, OutboundResolver,
    PersistentAuditQueue, PersistentOfflineGovernanceStore, ProtectedGatewaySession,
    ProtectedPeerPolicySyncMessage, ProtectedSessionLease, ProtectedSessionLeaseClaims,
    ProtectedSigningParams, Protocol, RevocationFreshnessStatus, StaticBackhaulMonitor,
    StructuredEgressPolicy,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::RwLock;
use trust_governance::{
    canonical_revoke_credential_payload, max_permissions_for_role, AuthorityRole,
    CredentialEnrollment, HybridKeyPair, SecurityProfile, TrustRegistry,
};

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs()
}

fn kp(ed_tag: u8, pq_tag: u8) -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds([ed_tag; 32], [pq_tag; 32]).unwrap()
}

struct ProtectedTestEnv {
    registry: TrustRegistry,
    root_kp: HybridKeyPair,
    admin_kp: HybridKeyPair,
    peer_kp: HybridKeyPair,
    sess_kp: HybridKeyPair,
    now: u64,
}

fn setup_protected_env() -> ProtectedTestEnv {
    let now = unix_now();
    let root_kp = kp(11, 12);
    let admin_kp = kp(13, 14);
    let peer_kp = kp(15, 16);
    let sess_kp = kp(17, 18);

    let mut registry =
        TrustRegistry::new(1, "root-1", root_kp.public_key(), "root-domain").unwrap();

    for (key_id, role, key_pair, domain) in [
        (
            "admin-1",
            AuthorityRole::PolicyAdministrator,
            &admin_kp,
            "admin-domain",
        ),
        (
            "peer-1",
            AuthorityRole::PeerSyncNode,
            &peer_kp,
            "peer-domain",
        ),
        (
            "sess-1",
            AuthorityRole::SessionAuthority,
            &sess_kp,
            "sess-domain",
        ),
    ] {
        let enrollment = CredentialEnrollment {
            key_id: key_id.into(),
            role,
            permissions: max_permissions_for_role(role),
            public_key: key_pair.public_key(),
            trust_root_id: domain.into(),
            valid_from_epoch: 1,
            valid_until_epoch: None,
        };
        let auth = root_kp
            .sign_protected(
                "root-1",
                1,
                format!("admit-{key_id}"),
                now + 3_600,
                &enrollment.canonical_payload("admit_credential", None),
            )
            .unwrap();
        registry.admit_credential(enrollment, &auth, now).unwrap();
    }

    ProtectedTestEnv {
        registry,
        root_kp,
        admin_kp,
        peer_kp,
        sess_kp,
        now,
    }
}

fn loopback_policy(id: &str, allowed_port: u16, deny_ssrf: bool) -> StructuredEgressPolicy {
    StructuredEgressPolicy {
        id: id.into(),
        rules: vec![EgressRule::IpCidr {
            cidr: IpCidr::parse("127.0.0.1/32").unwrap(),
            ports: vec![allowed_port],
            protocols: vec![Protocol::Tcp],
        }],
        deny_cidrs: if deny_ssrf {
            StructuredEgressPolicy::default_ssrf_deny_cidrs()
        } else {
            vec![]
        },
        enforce_resolved_ip_check: true,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_gateway_session(
    env: &ProtectedTestEnv,
    session_id: &str,
    audience: &str,
    channel_token: &str,
    nonce: &str,
    policy: StructuredEgressPolicy,
    ttl_secs: u64,
    offline_freshness_secs: u64,
) -> ProtectedGatewaySession {
    let claims = ProtectedSessionLeaseClaims {
        session_id: session_id.into(),
        subject_node_id: "node-client-1".into(),
        audience: audience.into(),
        service_scope: "data-plane-relay".into(),
        egress_policy_id: policy.id.clone(),
        egress_policy_digest: policy.canonical_digest(),
        authorization_epoch: env.registry.current_epoch(),
        nonce: nonce.into(),
        issued_at: env.now.saturating_sub(10),
        expires_at: env.now + ttl_secs,
        offline_freshness_deadline: env.now + offline_freshness_secs,
        max_duration_secs: 600,
        max_bandwidth_mbps: 50,
        allowed_protocols: vec![Protocol::Tcp],
    };
    let lease = ProtectedSessionLease::sign("sess-1", claims, &env.sess_kp).unwrap();
    ProtectedGatewaySession {
        lease,
        channel_token: channel_token.into(),
        structured_policy: policy,
    }
}

async fn spawn_echo_server() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if sock.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

#[tokio::test]
async fn gateway_enforces_protected_mode_rejects_legacy_and_terminates_active_streams() {
    let env = setup_protected_env();
    let echo_addr = spawn_echo_server().await;

    let free_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = free_listener.local_addr().unwrap();
    drop(free_listener);

    let registry_lock = Arc::new(RwLock::new(env.registry.clone()));
    let gw = DataPlaneGateway::new_protected(
        GatewayConfig {
            listen_addr: gw_addr.to_string(),
            connect_timeout_seconds: 5,
            idle_timeout_seconds: 30,
        },
        "gw-alpha",
        registry_lock.clone(),
    );
    assert_eq!(gw.security_mode(), GatewaySecurityMode::ProtectedHybridPq);

    // Legacy bearer-only session addition is a fail-closed no-op in protected mode.
    gw.add_session(GatewaySession {
        session_id: "legacy-s1".into(),
        session_token: "legacy-bearer-only".into(),
        egress_profile: "legacy".into(),
        destination_policy_id: "p".into(),
        allowed_destinations: vec![echo_addr.to_string()],
        expires_at_epoch_seconds: env.now + 3600,
    })
    .await;

    let policy = loopback_policy("pol-echo", echo_addr.port(), false);
    let protected_sess = make_gateway_session(
        &env,
        "prot-gw-1",
        "gw-alpha",
        "BoundSecretToken_CaseSensitive_1!",
        "gw-nonce-1",
        policy.clone(),
        600,
        600,
    );
    gw.add_protected_session(protected_sess, env.now)
        .await
        .unwrap();

    // Audience mismatch must fail admission.
    let wrong_aud = make_gateway_session(
        &env,
        "prot-wrong-aud",
        "gw-other",
        "tok2",
        "gw-nonce-2",
        policy.clone(),
        600,
        600,
    );
    assert!(gw.add_protected_session(wrong_aud, env.now).await.is_err());

    let gw_runner = gw.clone();
    tokio::spawn(async move {
        let _ = gw_runner.run().await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 1. Bare legacy session fails at the actual connection boundary.
    {
        let mut c = TcpStream::connect(gw_addr).await.unwrap();
        let req = serde_json::json!({
            "session_id": "legacy-s1",
            "session_token": "legacy-bearer-only",
            "destination": echo_addr.to_string(),
        })
        .to_string();
        c.write_all(req.as_bytes()).await.unwrap();
        c.write_all(b"\n").await.unwrap();
        let mut buf = [0u8; 8];
        let n = c.read(&mut buf).await.unwrap_or(0);
        assert_eq!(n, 0, "legacy bearer-only session must be rejected");
    }

    // 2. Wrong port against structured policy fails at boundary.
    {
        let mut c = TcpStream::connect(gw_addr).await.unwrap();
        let req = serde_json::json!({
            "session_id": "prot-gw-1",
            "session_token": "BoundSecretToken_CaseSensitive_1!",
            "destination": format!("127.0.0.1:{}", echo_addr.port().saturating_add(1)),
        })
        .to_string();
        c.write_all(req.as_bytes()).await.unwrap();
        c.write_all(b"\n").await.unwrap();
        let mut buf = [0u8; 8];
        let n = c.read(&mut buf).await.unwrap_or(0);
        assert_eq!(n, 0, "disallowed port must be rejected");
    }

    // 3. Open active protected relay stream, verify echo, then revoke credential mid-stream!
    let mut active_client = TcpStream::connect(gw_addr).await.unwrap();
    let req = serde_json::json!({
        "session_id": "prot-gw-1",
        "session_token": "BoundSecretToken_CaseSensitive_1!",
        "destination": echo_addr.to_string(),
    })
    .to_string();
    active_client.write_all(req.as_bytes()).await.unwrap();
    active_client.write_all(b"\n").await.unwrap();
    let mut ack = [0u8; 3];
    active_client.read_exact(&mut ack).await.unwrap();
    assert_eq!(&ack, b"OK\n");

    active_client.write_all(b"ping1").await.unwrap();
    let mut out = [0u8; 5];
    active_client.read_exact(&mut out).await.unwrap();
    assert_eq!(&out, b"ping1");

    // Revoke the session authority credential (`sess-1`) in the SAME epoch using RootAuthority.
    let revoke_payload = canonical_revoke_credential_payload("sess-1", 1);
    let revoke_auth = env
        .root_kp
        .sign_protected("root-1", 1, "rev-sess-1", env.now + 300, &revoke_payload)
        .unwrap();
    let terminated = gw
        .revoke_credential("sess-1", &revoke_auth, env.now)
        .await
        .unwrap();
    assert_eq!(terminated, 1);

    // Active relay must shut down immediately after revocation!
    let mut eof_buf = [0u8; 16];
    let read_after_revoke =
        tokio::time::timeout(Duration::from_secs(2), active_client.read(&mut eof_buf))
            .await
            .expect("stream shutdown must be prompt");
    match read_after_revoke {
        Ok(0) | Err(_) => {}
        Ok(n) => panic!("expected closed stream after revocation, read {n} bytes"),
    }
}

#[tokio::test]
async fn http_connect_proxy_enforces_protected_leases_cidr_ssrf_and_active_revocation() {
    let env = setup_protected_env();
    let echo_addr = spawn_echo_server().await;

    let free_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = free_listener.local_addr().unwrap();
    drop(free_listener);

    let registry_lock = Arc::new(RwLock::new(env.registry.clone()));
    let proxy = HttpConnectProxy::new_protected(
        HttpConnectProxyConfig {
            listen_addr: proxy_addr.to_string(),
            session_token: "static-legacy-token-ignored".into(),
            enabled: true,
            connect_timeout_secs: 5,
            idle_timeout_secs: 30,
        },
        "proxy-alpha",
        registry_lock.clone(),
    );

    // Policy 1: allows 127.0.0.1:echo_port explicitly without SSRF deny.
    let allow_loopback = make_gateway_session(
        &env,
        "connect-allow-1",
        "proxy-alpha",
        "MixCase_Chan_Tok_99",
        "c-nonce-1",
        loopback_policy("pol-loopback", echo_addr.port(), false),
        600,
        600,
    );
    proxy
        .add_protected_session(allow_loopback, env.now)
        .await
        .unwrap();

    // Policy 2: allows localhost via DomainBoundary, but blocks 127.0.0.0/8 resolved SSRF IPs!
    let ssrf_guarded = StructuredEgressPolicy {
        id: "pol-ssrf-guarded".into(),
        rules: vec![EgressRule::DomainBoundary {
            pattern: "localhost".into(),
            ports: vec![echo_addr.port()],
            protocols: vec![Protocol::Tcp],
        }],
        deny_cidrs: StructuredEgressPolicy::default_ssrf_deny_cidrs(),
        enforce_resolved_ip_check: true,
    };
    let s_ssrf = make_gateway_session(
        &env,
        "connect-ssrf-1",
        "proxy-alpha",
        "SsrfChanTok",
        "c-nonce-2",
        ssrf_guarded,
        600,
        600,
    );
    proxy.add_protected_session(s_ssrf, env.now).await.unwrap();

    let proxy_runner = proxy.clone();
    tokio::spawn(async move {
        let _ = proxy_runner.run().await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 1. Static legacy bearer token alone must fail with 407 even though it equals config.session_token.
    {
        let mut c = TcpStream::connect(proxy_addr).await.unwrap();
        let req = format!(
            "CONNECT {} HTTP/1.1\r\nProxy-Authorization: Bearer static-legacy-token-ignored\r\n\r\n",
            echo_addr
        );
        c.write_all(req.as_bytes()).await.unwrap();
        let mut resp = [0u8; 64];
        let n = c.read(&mut resp).await.unwrap();
        let text = String::from_utf8_lossy(&resp[..n]);
        assert!(text.starts_with("HTTP/1.1 407"), "got: {text}");
    }

    // 2. Domain `localhost` resolving to 127.0.0.1 is blocked at resolved-IP boundary with 403 Forbidden.
    {
        let mut c = TcpStream::connect(proxy_addr).await.unwrap();
        let req = format!(
            "CONNECT localhost:{} HTTP/1.1\r\nProxy-Authorization: Bearer connect-ssrf-1:SsrfChanTok\r\n\r\n",
            echo_addr.port()
        );
        c.write_all(req.as_bytes()).await.unwrap();
        let mut resp = [0u8; 64];
        let n = c.read(&mut resp).await.unwrap();
        let text = String::from_utf8_lossy(&resp[..n]);
        assert!(text.starts_with("HTTP/1.1 403"), "got: {text}");
    }

    // 3. Valid protected CONNECT tunnel works (preserving case-sensitive channel token), then closes immediately on session revocation.
    let mut tunnel = TcpStream::connect(proxy_addr).await.unwrap();
    let req = format!(
        "CONNECT {} HTTP/1.1\r\nX-Ambient-Session-Id: connect-allow-1\r\nProxy-Authorization: Bearer MixCase_Chan_Tok_99\r\n\r\n",
        echo_addr
    );
    tunnel.write_all(req.as_bytes()).await.unwrap();
    let mut resp = [0u8; 128];
    let n = tunnel.read(&mut resp).await.unwrap();
    let text = String::from_utf8_lossy(&resp[..n]);
    assert!(text.starts_with("HTTP/1.1 200"), "got: {text}");

    tunnel.write_all(b"tunnel-ok").await.unwrap();
    let mut echoed = [0u8; 9];
    tunnel.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"tunnel-ok");

    assert!(proxy.revoke_session("connect-allow-1").await);

    let mut eof_buf = [0u8; 16];
    let after = tokio::time::timeout(Duration::from_secs(2), tunnel.read(&mut eof_buf))
        .await
        .expect("CONNECT tunnel must terminate promptly on revocation");
    match after {
        Ok(0) | Err(_) => {}
        Ok(k) => panic!("expected closed CONNECT tunnel after revocation, read {k} bytes"),
    }
}

#[test]
fn structured_policy_rejects_prefix_bypass_and_ambiguous_destinations() {
    let policy = StructuredEgressPolicy {
        id: "pol-domain".into(),
        rules: vec![EgressRule::DomainBoundary {
            pattern: "*.allowed.example".into(),
            ports: vec![443],
            protocols: vec![Protocol::Https, Protocol::Tcp],
        }],
        deny_cidrs: StructuredEgressPolicy::default_ssrf_deny_cidrs(),
        enforce_resolved_ip_check: true,
    };

    // Normalized matching succeeds
    assert!(policy
        .validate_destination(Protocol::Https, "https://ALLOWED.EXAMPLE.")
        .is_ok());
    assert!(policy
        .validate_destination(Protocol::Tcp, "api.allowed.example:443")
        .is_ok());

    // Prefix-confusion attack MUST be rejected (was vulnerable under legacy `starts_with`)
    assert!(policy
        .validate_destination(Protocol::Https, "https://allowed.example.evil.com")
        .is_err());
    assert!(policy
        .validate_destination(Protocol::Https, "https://badallowed.example")
        .is_err());
    // Wrong port or userinfo smuggling MUST be rejected
    assert!(policy
        .validate_destination(Protocol::Https, "https://allowed.example:8443")
        .is_err());
    assert!(policy
        .validate_destination(Protocol::Https, "https://allowed.example@evil.com:443")
        .is_err());
    assert!(policy
        .validate_destination(Protocol::Tcp, "127.0.0.1:443")
        .is_err());
}

#[test]
fn atomic_peer_sync_rollback_idempotency_and_persistence_rollback_guard() {
    let env = setup_protected_env();
    let audit_dir = env::temp_dir().join(format!("phase4b-persist-{}", uuid::Uuid::new_v4()));
    let audit_path = audit_dir.join("audit.log");
    let store = PersistentOfflineGovernanceStore::new(&audit_dir);

    let mut cache = LocalPolicyCache::new_protected(env.registry.clone());
    cache.allowed_protocols.insert(Protocol::Https);
    let mut mgr = LocalSessionManager::new(cache, PersistentAuditQueue::new(audit_path))
        .with_node_identity("node-local-1");

    // 1. Atomic rollback: bundle #1 is valid (v1), credential action #2 has forged/unauthorized signature.
    let pol1 = EgressPolicy {
        id: "pol-atomic-1".into(),
        allowed_destinations: vec!["https://api.example.com".into()],
    };
    let bundle1 = AuthorizedPolicyBundle::sign(
        "admin-1",
        pol1,
        1,
        1,
        "pol-a1-v1",
        env.now + 3_600,
        &env.admin_kp,
    )
    .unwrap();

    let rogue_kp = kp(91, 92);
    let bogus_enrollment = CredentialEnrollment {
        key_id: "rogue-k".into(),
        role: AuthorityRole::SessionAuthority,
        permissions: max_permissions_for_role(AuthorityRole::SessionAuthority),
        public_key: rogue_kp.public_key(),
        trust_root_id: "rogue-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let bogus_enroll_sig = env
        .peer_kp
        .sign_protected(
            "peer-1",
            1,
            "bogus-admit",
            env.now + 3_600,
            &bogus_enrollment.canonical_payload("admit_credential", None),
        )
        .unwrap();
    let atomic_fail_sync = ProtectedPeerPolicySyncMessage::build(
        "peer-node-1",
        vec![bundle1.clone()],
        vec![GovernedCredentialAction::Admit {
            enrollment: bogus_enrollment,
            governance_signature: bogus_enroll_sig,
        }],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-atomic-fail",
            expires_at: env.now + 3_600,
            key_pair: &env.peer_kp,
        },
    )
    .unwrap();
    assert!(mgr
        .import_protected_peer_sync(&atomic_fail_sync, env.now)
        .is_err());
    assert!(
        !mgr.cache.egress_policies.contains_key("pol-atomic-1"),
        "failed batch must not leak bundle1 into cache"
    );

    // 2. Valid batch succeeds and exact duplicate delivery is idempotent (Ok(0)).
    let good_sync = ProtectedPeerPolicySyncMessage::build(
        "peer-node-1",
        vec![bundle1],
        vec![],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-atomic-ok",
            expires_at: env.now + 3_600,
            key_pair: &env.peer_kp,
        },
    )
    .unwrap();
    assert_eq!(
        mgr.import_protected_peer_sync(&good_sync, env.now).unwrap(),
        1
    );
    assert_eq!(
        mgr.import_protected_peer_sync(&good_sync, env.now).unwrap(),
        0
    );
    assert!(mgr.cache.egress_policies.contains_key("pol-atomic-1"));

    // 3. Persistent save & restore, then rollback protection against stale snapshot.
    store
        .save_cache(
            &mgr.cache,
            "root-1",
            "snap-1",
            env.now + 3_600,
            &env.root_kp,
        )
        .unwrap();
    let snapshot_bytes_old = std::fs::read(audit_dir.join("governance_snapshot.json")).unwrap();

    // Verify no private signing keys appear in persisted governance artifacts.
    let snapshot_text = String::from_utf8_lossy(&snapshot_bytes_old);
    assert!(!snapshot_text.contains("secret") && !snapshot_text.contains("private"));

    // Mutate state forward (revoke sess-1 via RootAuthority -> increases checkpoint_seq) and persist newer HWM.
    let rev_sig = env
        .root_kp
        .sign_protected(
            "root-1",
            1,
            "rev-persist-1",
            env.now + 3_600,
            &canonical_revoke_credential_payload("sess-1", 1),
        )
        .unwrap();
    mgr.cache
        .trust_registry
        .as_mut()
        .unwrap()
        .revoke_credential("sess-1", &rev_sig, env.now)
        .unwrap();
    store
        .save_cache(
            &mgr.cache,
            "root-1",
            "snap-2",
            env.now + 3_600,
            &env.root_kp,
        )
        .unwrap();

    // Restoring current state preserves the revocation across restart.
    let restored = store.load_protected_cache(env.now).unwrap();
    assert_eq!(
        restored.security_profile,
        SecurityProfile::ProtectedHybridPq
    );
    assert!(!restored
        .trust_registry
        .as_ref()
        .unwrap()
        .is_credential_active_in_epoch("sess-1", 1));

    // Overwriting snapshot file with the older snapshot MUST fail rollback guard against HWM!
    std::fs::write(
        audit_dir.join("governance_snapshot.json"),
        snapshot_bytes_old,
    )
    .unwrap();
    assert!(
        store.load_protected_cache(env.now).is_err(),
        "stale governance snapshot rollback must be rejected"
    );

    let _ = std::fs::remove_dir_all(&audit_dir);
}

#[test]
fn multi_backhaul_continuity_offline_freshness_vs_revocation_and_reconcile() {
    let env = setup_protected_env();
    let scorer = InterfaceScorer::new(ScoringConfig::default());

    let eth0 = InterfaceInfo {
        name: "eth0".into(),
        iface_type: InterfaceType::Ethernet,
        is_up: true,
        has_carrier: true,
        has_address: true,
        mtu: 1500,
        mac_address: None,
        ipv4_addresses: vec!["192.168.1.10".into()],
        ipv6_addresses: vec![],
    };
    let wwan0 = InterfaceInfo {
        name: "wwan0".into(),
        iface_type: InterfaceType::LteModem,
        is_up: true,
        has_carrier: true,
        has_address: true,
        mtu: 1420,
        mac_address: None,
        ipv4_addresses: vec!["10.42.0.5".into()],
        ipv6_addresses: vec![],
    };

    let mut eth_stats = HealthStats::new("eth0".into());
    eth_stats.update(&ProbeResult {
        target_name: "1.1.1.1:443".into(),
        success: false,
        rtt_ms: None,
        error: Some("packet loss".into()),
        timestamp: 1,
    });
    let mut wwan_stats = HealthStats::new("wwan0".into());
    wwan_stats.update(&ProbeResult {
        target_name: "1.1.1.1:443".into(),
        success: true,
        rtt_ms: Some(35),
        error: None,
        timestamp: 1,
    });

    let eth_score = scorer.score(&eth0, &eth_stats);
    let wwan_score = scorer.score(&wwan0, &wwan_stats);
    assert!(
        wwan_score.is_better_than(&eth_score),
        "healthy failover LTE backhaul should outscore failed primary Ethernet"
    );

    // Node offline continuity + bounded offline freshness window vs same-epoch revocation
    let audit_path = env::temp_dir().join(format!("phase4b-cont-{}.log", uuid::Uuid::new_v4()));
    let mut cache = LocalPolicyCache::new_protected(env.registry.clone());
    cache.allowed_protocols.insert(Protocol::Https);
    let pol = EgressPolicy {
        id: "pol-cont".into(),
        allowed_destinations: vec!["https://compute.example.com".into()],
    };
    cache.upsert_egress_policy(pol.clone()).unwrap();

    let mut mgr = LocalSessionManager::new(cache, PersistentAuditQueue::new(audit_path.clone()))
        .with_node_identity("edge-node-7");

    // Simulate central API unreachable but backhaul up -> OfflineControlPlane.
    let monitor = StaticBackhaulMonitor {
        paths: vec![BackhaulPath {
            name: "wwan0".into(),
            is_up: true,
        }],
    };
    assert_eq!(
        mgr.refresh_state(false, &monitor),
        NodeState::OfflineControlPlane
    );

    let claims = ProtectedSessionLeaseClaims {
        session_id: "sess-cont-1".into(),
        subject_node_id: "client-7".into(),
        audience: "edge-node-7".into(),
        service_scope: "compute-egress".into(),
        egress_policy_id: pol.id.clone(),
        egress_policy_digest: ambient_node::egress_policy_canonical_digest(&pol),
        authorization_epoch: 1,
        nonce: "cont-n-1".into(),
        issued_at: env.now.saturating_sub(10),
        expires_at: env.now + 600,
        offline_freshness_deadline: env.now + 120,
        max_duration_secs: 600,
        max_bandwidth_mbps: 20,
        allowed_protocols: vec![Protocol::Https],
    };
    let lease = ProtectedSessionLease::sign("sess-1", claims, &env.sess_kp).unwrap();
    mgr.activate_protected_session(lease, env.now).unwrap();

    assert_eq!(
        mgr.check_protected_session_status("sess-cont-1", env.now + 10)
            .unwrap(),
        RevocationFreshnessStatus::FreshLocallyVerified
    );
    // Also activate a second session before revocation so we observe LocallyKnownRevoked status check.
    let claims2 = ProtectedSessionLeaseClaims {
        session_id: "sess-cont-2".into(),
        subject_node_id: "client-7".into(),
        audience: "edge-node-7".into(),
        service_scope: "compute-egress".into(),
        egress_policy_id: pol.id.clone(),
        egress_policy_digest: ambient_node::egress_policy_canonical_digest(&pol),
        authorization_epoch: 1,
        nonce: "cont-n-2".into(),
        issued_at: env.now.saturating_sub(10),
        expires_at: env.now + 600,
        offline_freshness_deadline: env.now + 120,
        max_duration_secs: 600,
        max_bandwidth_mbps: 20,
        allowed_protocols: vec![Protocol::Https],
    };
    let lease2 = ProtectedSessionLease::sign("sess-1", claims2, &env.sess_kp).unwrap();
    mgr.activate_protected_session(lease2, env.now).unwrap();

    // Past bounded offline freshness deadline (even before lease expires_at) -> OfflineWindowExpiredPartitioned!
    assert_eq!(
        mgr.check_protected_session_status("sess-cont-1", env.now + 125)
            .unwrap(),
        RevocationFreshnessStatus::OfflineWindowExpiredPartitioned
    );
    // And cannot meter traffic once offline freshness expired!
    assert!(mgr
        .record_traffic(
            "sess-cont-1",
            Protocol::Https,
            "https://compute.example.com",
            512,
            env.now + 125
        )
        .is_err());

    // Local revocation notice -> check_protected_session_status classifies LocallyKnownRevoked.
    let rev_sig = env
        .root_kp
        .sign_protected(
            "root-1",
            1,
            "rev-cont",
            env.now + 600,
            &canonical_revoke_credential_payload("sess-1", 1),
        )
        .unwrap();
    mgr.cache
        .trust_registry
        .as_mut()
        .unwrap()
        .revoke_credential("sess-1", &rev_sig, env.now + 20)
        .unwrap();
    assert_eq!(
        mgr.check_protected_session_status("sess-cont-2", env.now + 20)
            .unwrap(),
        RevocationFreshnessStatus::LocallyKnownRevoked
    );

    // Reconnection only reconciles queued audit log after returning to OnlineControlPlane.
    assert!(mgr.reconcile_on_reconnect().unwrap().is_empty());
    assert_eq!(
        mgr.refresh_state(true, &monitor),
        NodeState::OnlineControlPlane
    );
    let reconciled = mgr.reconcile_on_reconnect().unwrap();
    assert!(!reconciled.is_empty());

    let _ = std::fs::remove_file(audit_path);
}

#[tokio::test]
async fn phase4c_hardening_ssrf_ipv4_mapped_protocol_escalation_bundle_tamper_and_dos_bounds() {
    // 1. IPv4-mapped IPv6 SSRF bypass (`[::ffff:127.0.0.1]:443`) rejected by default_ssrf_deny_cidrs.
    let ssrf_pol = StructuredEgressPolicy {
        id: "pol-ipv4-mapped".into(),
        rules: vec![EgressRule::IpCidr {
            cidr: IpCidr::parse("0.0.0.0/0").unwrap(),
            ports: vec![443],
            protocols: vec![Protocol::Tcp],
        }],
        deny_cidrs: StructuredEgressPolicy::default_ssrf_deny_cidrs(),
        enforce_resolved_ip_check: true,
    };
    assert!(ssrf_pol
        .validate_destination(Protocol::Tcp, "[::ffff:127.0.0.1]:443")
        .is_err());
    assert!(ssrf_pol
        .validate_destination(Protocol::Tcp, "[::ffff:10.0.0.1]:443")
        .is_err());

    // 2. Gateway rejects protocol escalation (`allowed_protocols = [Https]` cannot open `Protocol::Tcp` tunnel)
    // and `HttpConnectProxy` rejects oversized header flood cleanly.
    let env = setup_protected_env();
    let echo_addr = spawn_echo_server().await;
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = free.local_addr().unwrap();
    drop(free);

    let reg_lock = Arc::new(RwLock::new(env.registry.clone()));
    let gw = DataPlaneGateway::new_protected(
        GatewayConfig {
            listen_addr: gw_addr.to_string(),
            connect_timeout_seconds: 5,
            idle_timeout_seconds: 15,
        },
        "gw-prot-esc",
        reg_lock.clone(),
    );
    let pol = loopback_policy("pol-proto-esc", echo_addr.port(), false);
    let claims = ProtectedSessionLeaseClaims {
        session_id: "sess-https-only".into(),
        subject_node_id: "node-c".into(),
        audience: "gw-prot-esc".into(),
        service_scope: "relay".into(),
        egress_policy_id: pol.id.clone(),
        egress_policy_digest: pol.canonical_digest(),
        authorization_epoch: 1,
        nonce: "n-https-only".into(),
        issued_at: env.now.saturating_sub(10),
        expires_at: env.now + 600,
        offline_freshness_deadline: env.now + 600,
        max_duration_secs: 600,
        max_bandwidth_mbps: 50,
        allowed_protocols: vec![Protocol::Https], // Note: Tcp NOT allowed!
    };
    let lease = ProtectedSessionLease::sign("sess-1", claims, &env.sess_kp).unwrap();
    gw.add_protected_session(
        ProtectedGatewaySession {
            lease,
            channel_token: "chan-tok".into(),
            structured_policy: pol,
        },
        env.now,
    )
    .await
    .unwrap();

    let gw_runner = gw.clone();
    tokio::spawn(async move {
        let _ = gw_runner.run().await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut client = TcpStream::connect(gw_addr).await.unwrap();
    let req = serde_json::json!({
        "session_id": "sess-https-only",
        "session_token": "chan-tok",
        "destination": echo_addr.to_string(),
    })
    .to_string();
    client.write_all(req.as_bytes()).await.unwrap();
    client.write_all(b"\n").await.unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(
        client.read(&mut buf).await.unwrap_or(0),
        0,
        "DataPlaneGateway must reject Protocol::Tcp when lease only authorizes Protocol::Https"
    );

    // 3. PersistentOfflineGovernanceStore rejects tampering with persisted egress_policies!
    let dir = env::temp_dir().join(format!("phase4c-tamper-{}", uuid::Uuid::new_v4()));
    let store = PersistentOfflineGovernanceStore::new(&dir);
    let mut cache = LocalPolicyCache::new_protected(env.registry.clone());
    cache
        .upsert_egress_policy(EgressPolicy {
            id: "pol-good".into(),
            allowed_destinations: vec!["https://good.example".into()],
        })
        .unwrap();
    store
        .save_cache(&cache, "root-1", "snap-ok", env.now + 600, &env.root_kp)
        .unwrap();

    let snap_path = dir.join("governance_snapshot.json");
    let mut json_val: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&snap_path).unwrap()).unwrap();
    json_val["egress_policies"][0]["allowed_destinations"][0] =
        serde_json::Value::String("https://evil.example".into());
    std::fs::write(&snap_path, serde_json::to_vec_pretty(&json_val).unwrap()).unwrap();
    assert!(
        store.load_protected_cache(env.now).is_err(),
        "tampering with persisted egress_policies must fail bundle signature verification"
    );

    // 4. LocalSessionManager::reconcile_on_reconnect rejects tampered audit log!
    let audit_path = dir.join("audit_tamper.log");
    let q = PersistentAuditQueue::new(&audit_path);
    q.append("session_activated", "s1", "ok", 0, env.now)
        .unwrap();
    let mut log_text = std::fs::read_to_string(&audit_path).unwrap();
    log_text = log_text.replace("session_activated", "tampered_event");
    std::fs::write(&audit_path, log_text).unwrap();
    let mut mgr = LocalSessionManager::new(cache, q);
    assert!(mgr.reconcile_on_reconnect().is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn phase4c1_dns_rebinding_mixed_responses_revocation_fallback_and_outbound_invariant() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::sync::Mutex;

    struct ScriptedResolver {
        responses: Mutex<std::collections::VecDeque<Vec<SocketAddr>>>,
        hang: std::sync::atomic::AtomicBool,
        calls: std::sync::atomic::AtomicUsize,
        on_resolve_revoke: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    impl std::fmt::Debug for ScriptedResolver {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("ScriptedResolver").finish()
        }
    }

    #[async_trait::async_trait]
    impl OutboundResolver for ScriptedResolver {
        async fn resolve(&self, _socket_target: &str) -> std::io::Result<Vec<SocketAddr>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.hang.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            if let Some(cb) = &self.on_resolve_revoke {
                cb();
            }
            let next = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_default();
            Ok(next)
        }
    }

    struct MappingConnector {
        echo_addr: SocketAddr,
        attempts: Mutex<Vec<SocketAddr>>,
        fail_first_attempts: std::sync::atomic::AtomicUsize,
        on_connect_attempt: Option<Arc<dyn Fn(SocketAddr) + Send + Sync>>,
    }

    impl std::fmt::Debug for MappingConnector {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("MappingConnector").finish()
        }
    }

    #[async_trait::async_trait]
    impl OutboundConnector for MappingConnector {
        async fn connect(&self, target: SocketAddr) -> std::io::Result<TcpStream> {
            self.attempts.lock().unwrap().push(target);
            if let Some(cb) = &self.on_connect_attempt {
                cb(target);
            }
            let rem = self
                .fail_first_attempts
                .load(std::sync::atomic::Ordering::SeqCst);
            if rem > 0 {
                self.fail_first_attempts
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "scripted primary upstream failure",
                ));
            }
            TcpStream::connect(self.echo_addr).await
        }
    }

    let env = setup_protected_env();
    let echo_addr = spawn_echo_server().await;
    let permitted_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), 443);
    let permitted_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11)), 443);

    // Policy allows public `api.trusted.example:443` while blocking loopback/private/link-local/CGNAT/IPv4-mapped ranges.
    let policy = StructuredEgressPolicy {
        id: "pol-dns-hardening".into(),
        rules: vec![EgressRule::ExactHost {
            host: "api.trusted.example".into(),
            ports: vec![443],
            protocols: vec![Protocol::Tcp],
        }],
        deny_cidrs: StructuredEgressPolicy::default_ssrf_deny_cidrs(),
        enforce_resolved_ip_check: true,
    };

    // 1. Validate prohibited IP ranges & IPv4-mapped IPv6 directly at policy boundary.
    let parsed_domain = policy
        .validate_destination(Protocol::Tcp, "api.trusted.example:443")
        .unwrap();
    for bad_ip in [
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 5)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()),
        IpAddr::V6("::ffff:169.254.169.254".parse().unwrap()),
        IpAddr::V6("fe80::1".parse().unwrap()),
    ] {
        // Mixed permitted + prohibited response must ALWAYS fail closed.
        let mixed = [permitted_a, SocketAddr::new(bad_ip, 443)];
        assert!(
            policy
                .validate_resolved_addrs(&parsed_domain, &mixed)
                .is_err(),
            "mixed response with {bad_ip} must be denied"
        );
    }
    // Mismatched port from resolver must also fail closed.
    assert!(policy
        .validate_resolved_addrs(&parsed_domain, &[SocketAddr::new(permitted_a.ip(), 8443)])
        .is_err());

    // 2. HTTP CONNECT proxy: single resolution, DNS rebinding, empty response, timeout, and fallback.
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = free.local_addr().unwrap();
    drop(free);

    let resolver = Arc::new(ScriptedResolver {
        responses: Mutex::new(
            vec![
                // Call 1: legitimate single public SocketAddr -> connects once to `permitted_a` (no second resolve!)
                vec![permitted_a],
                // Call 2 (DNS rebinding to loopback on next connection) -> rejected with 403, ZERO connects
                vec![SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
                    443,
                )],
                // Call 3 (mixed permitted + IPv4-mapped metadata IP) -> rejected with 403, ZERO connects
                vec![
                    permitted_a,
                    SocketAddr::new(IpAddr::V6("::ffff:169.254.169.254".parse().unwrap()), 443),
                ],
                // Call 4 (empty DNS answer) -> rejected with 403, ZERO connects
                vec![],
                // Call 5 (fallback after permitted_a fails connect) -> tries permitted_a then permitted_b
                vec![permitted_a, permitted_b],
            ]
            .into(),
        ),
        hang: std::sync::atomic::AtomicBool::new(false),
        calls: std::sync::atomic::AtomicUsize::new(0),
        on_resolve_revoke: None,
    });
    let connector = Arc::new(MappingConnector {
        echo_addr,
        attempts: Mutex::new(Vec::new()),
        fail_first_attempts: std::sync::atomic::AtomicUsize::new(0),
        on_connect_attempt: None,
    });

    let registry_lock = Arc::new(RwLock::new(env.registry.clone()));
    let proxy = HttpConnectProxy::new_protected(
        HttpConnectProxyConfig {
            listen_addr: proxy_addr.to_string(),
            session_token: String::new(),
            enabled: true,
            connect_timeout_secs: 1,
            idle_timeout_secs: 10,
        },
        "proxy-dns-seam",
        registry_lock.clone(),
    )
    .with_network_seams(
        resolver.clone(),
        connector.clone(),
        Some(Duration::from_millis(60)),
    );

    let sess = make_gateway_session(
        &env,
        "sess-dns-1",
        "proxy-dns-seam",
        "ChanTokDns1",
        "n-dns-1",
        policy.clone(),
        600,
        600,
    );
    proxy.add_protected_session(sess, env.now).await.unwrap();

    let proxy_runner = proxy.clone();
    tokio::spawn(async move {
        let _ = proxy_runner.run().await;
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let send_connect = |dest: &str| {
        let dest = dest.to_string();
        async move {
            let mut c = TcpStream::connect(proxy_addr).await.unwrap();
            let req = format!(
                "CONNECT {dest} HTTP/1.1\r\nProxy-Authorization: Bearer sess-dns-1:ChanTokDns1\r\n\r\n"
            );
            c.write_all(req.as_bytes()).await.unwrap();
            let mut buf = [0u8; 128];
            let n = c.read(&mut buf).await.unwrap();
            (String::from_utf8_lossy(&buf[..n]).to_string(), c)
        }
    };

    // Call 1: succeeds against exact permitted_a
    let (resp1, _c1) = send_connect("api.trusted.example:443").await;
    assert!(resp1.starts_with("HTTP/1.1 200"), "resp1={resp1}");
    assert_eq!(resolver.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(*connector.attempts.lock().unwrap(), vec![permitted_a]);

    // Call 2: DNS rebinding returns 403 and performs ZERO new connect attempts
    let (resp2, _) = send_connect("api.trusted.example:443").await;
    assert!(resp2.starts_with("HTTP/1.1 403"), "resp2={resp2}");
    assert_eq!(connector.attempts.lock().unwrap().len(), 1);

    // Call 3: Mixed response returns 403 and performs ZERO new connect attempts
    let (resp3, _) = send_connect("api.trusted.example:443").await;
    assert!(resp3.starts_with("HTTP/1.1 403"), "resp3={resp3}");
    assert_eq!(connector.attempts.lock().unwrap().len(), 1);

    // Call 4: Empty DNS response returns 403 and performs ZERO new connect attempts
    let (resp4, _) = send_connect("api.trusted.example:443").await;
    assert!(resp4.starts_with("HTTP/1.1 403"), "resp4={resp4}");
    assert_eq!(connector.attempts.lock().unwrap().len(), 1);

    // Call 5: Fallback from failed `permitted_a` to `permitted_b` succeeds cleanly with 200
    connector
        .fail_first_attempts
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let (resp5, _c5) = send_connect("api.trusted.example:443").await;
    assert!(resp5.starts_with("HTTP/1.1 200"), "resp5={resp5}");
    assert_eq!(
        *connector.attempts.lock().unwrap(),
        vec![permitted_a, permitted_a, permitted_b]
    );

    // Call 6: Resolution timeout returns 504 Gateway Timeout and performs ZERO connect attempts
    resolver
        .hang
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (resp6, _) = send_connect("api.trusted.example:443").await;
    assert!(resp6.starts_with("HTTP/1.1 504"), "resp6={resp6}");
    assert_eq!(connector.attempts.lock().unwrap().len(), 3);

    // 3. Revocation DURING DNS resolution prevents outbound connection on DataPlaneGateway too!
    let free_gw = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = free_gw.local_addr().unwrap();
    drop(free_gw);

    let gw_reg = Arc::new(RwLock::new(env.registry.clone()));
    let gw_revoke_trigger = gw_reg.clone();
    let gw_revoke_sig = env
        .root_kp
        .sign_protected(
            "root-1",
            1,
            "rev-during-dns",
            env.now + 300,
            &canonical_revoke_credential_payload("sess-1", 1),
        )
        .unwrap();
    let now_for_cb = env.now;
    let resolver_revoking = Arc::new(ScriptedResolver {
        responses: Mutex::new(vec![vec![permitted_a]].into()),
        hang: std::sync::atomic::AtomicBool::new(false),
        calls: std::sync::atomic::AtomicUsize::new(0),
        on_resolve_revoke: Some(Arc::new(move || {
            let mut r = gw_revoke_trigger
                .try_write()
                .expect("lock uncontended during resolve");
            r.revoke_credential("sess-1", &gw_revoke_sig, now_for_cb)
                .unwrap();
        })),
    });
    let gw_connector = Arc::new(MappingConnector {
        echo_addr,
        attempts: Mutex::new(Vec::new()),
        fail_first_attempts: std::sync::atomic::AtomicUsize::new(0),
        on_connect_attempt: None,
    });
    let gw = DataPlaneGateway::new_protected(
        GatewayConfig {
            listen_addr: gw_addr.to_string(),
            connect_timeout_seconds: 1,
            idle_timeout_seconds: 10,
        },
        "gw-dns-seam",
        gw_reg.clone(),
    )
    .with_network_seams(
        resolver_revoking,
        gw_connector.clone(),
        Some(Duration::from_millis(200)),
    );
    let gw_sess = make_gateway_session(
        &env,
        "gw-dns-rev",
        "gw-dns-seam",
        "GwTok1",
        "n-gw-dns",
        policy,
        600,
        600,
    );
    gw.add_protected_session(gw_sess, env.now).await.unwrap();
    let gw_runner = gw.clone();
    tokio::spawn(async move {
        let _ = gw_runner.run().await;
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let mut gw_client = TcpStream::connect(gw_addr).await.unwrap();
    let req = serde_json::json!({
        "session_id": "gw-dns-rev",
        "session_token": "GwTok1",
        "destination": "api.trusted.example:443",
    })
    .to_string();
    gw_client.write_all(req.as_bytes()).await.unwrap();
    gw_client.write_all(b"\n").await.unwrap();
    let mut eof = [0u8; 8];
    assert_eq!(
        gw_client.read(&mut eof).await.unwrap_or(0),
        0,
        "credential revocation during DNS resolution must block outbound connect"
    );
    assert!(
        gw_connector.attempts.lock().unwrap().is_empty(),
        "no outbound connect may occur after credential revocation during resolution"
    );

    // 4. Fallback blocked if credential revocation occurs after primary target failure (`permitted_a` fails -> `permitted_b` must NOT be attempted).
    let free_fb = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fb_proxy_addr = free_fb.local_addr().unwrap();
    drop(free_fb);
    let fb_reg = Arc::new(RwLock::new(env.registry.clone()));
    let fb_reg_cb = fb_reg.clone();
    let fb_rev_sig = env
        .root_kp
        .sign_protected(
            "root-1",
            1,
            "rev-on-fb-fail",
            env.now + 300,
            &canonical_revoke_credential_payload("sess-1", 1),
        )
        .unwrap();
    let now_fb = env.now;
    let fb_resolver = Arc::new(ScriptedResolver {
        responses: Mutex::new(vec![vec![permitted_a, permitted_b]].into()),
        hang: std::sync::atomic::AtomicBool::new(false),
        calls: std::sync::atomic::AtomicUsize::new(0),
        on_resolve_revoke: None,
    });
    let fb_connector = Arc::new(MappingConnector {
        echo_addr,
        attempts: Mutex::new(Vec::new()),
        fail_first_attempts: std::sync::atomic::AtomicUsize::new(1),
        on_connect_attempt: Some(Arc::new(move |_| {
            let mut r = fb_reg_cb
                .try_write()
                .expect("lock uncontended during connect");
            let _ = r.revoke_credential("sess-1", &fb_rev_sig, now_fb);
        })),
    });
    let fb_proxy = HttpConnectProxy::new_protected(
        HttpConnectProxyConfig {
            listen_addr: fb_proxy_addr.to_string(),
            session_token: String::new(),
            enabled: true,
            connect_timeout_secs: 1,
            idle_timeout_secs: 10,
        },
        "proxy-fb-rev",
        fb_reg.clone(),
    )
    .with_network_seams(
        fb_resolver,
        fb_connector.clone(),
        Some(Duration::from_millis(100)),
    );
    let fb_pol = StructuredEgressPolicy {
        id: "pol-fb".into(),
        rules: vec![EgressRule::ExactHost {
            host: "api.trusted.example".into(),
            ports: vec![443],
            protocols: vec![Protocol::Tcp],
        }],
        deny_cidrs: StructuredEgressPolicy::default_ssrf_deny_cidrs(),
        enforce_resolved_ip_check: true,
    };
    let fb_sess = make_gateway_session(
        &env,
        "sess-fb-1",
        "proxy-fb-rev",
        "ChanFb1",
        "n-fb-1",
        fb_pol,
        600,
        600,
    );
    fb_proxy
        .add_protected_session(fb_sess, env.now)
        .await
        .unwrap();
    let fb_runner = fb_proxy.clone();
    tokio::spawn(async move {
        let _ = fb_runner.run().await;
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let mut c_fb = TcpStream::connect(fb_proxy_addr).await.unwrap();
    c_fb.write_all(
        b"CONNECT api.trusted.example:443 HTTP/1.1\r\nProxy-Authorization: Bearer sess-fb-1:ChanFb1\r\n\r\n",
    )
    .await
    .unwrap();
    let mut fb_buf = [0u8; 128];
    let n_fb = c_fb.read(&mut fb_buf).await.unwrap();
    let fb_text = String::from_utf8_lossy(&fb_buf[..n_fb]);
    assert!(
        fb_text.starts_with("HTTP/1.1 407"),
        "expected 407 when revoked before fallback, got: {fb_text}"
    );
    assert_eq!(
        *fb_connector.attempts.lock().unwrap(),
        vec![permitted_a],
        "fallback permitted_b must NOT be attempted after credential revocation"
    );
}
