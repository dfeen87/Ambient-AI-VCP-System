// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use ambient_node::offline::{
    egress_policy_canonical_digest, AuthorizedPolicyBundle, EgressPolicy, GovernedCredentialAction,
    LocalPolicyCache, LocalSessionManager, PersistentAuditQueue, ProtectedPeerPolicySyncMessage,
    ProtectedSessionLease, ProtectedSessionLeaseClaims, ProtectedSigningParams, Protocol,
    SessionLease, SessionLeaseClaims,
};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::env;
use trust_governance::{
    canonical_epoch_advance_payload, max_permissions_for_role, AuthorityRole, CredentialEnrollment,
    CryptoAlgorithmId, HybridKeyPair, SecurityProfile, TrustRegistry,
};

fn kp(ed_tag: u8, pq_tag: u8) -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds([ed_tag; 32], [pq_tag; 32]).unwrap()
}

struct ProtectedFixture {
    mgr: LocalSessionManager,
    root_kp: HybridKeyPair,
    admin_kp: HybridKeyPair,
    peer_kp: HybridKeyPair,
    sess_kp: HybridKeyPair,
    policy: EgressPolicy,
}

fn setup_protected_node() -> ProtectedFixture {
    let root_kp = kp(1, 2);
    let admin_kp = kp(3, 4);
    let peer_kp = kp(5, 6);
    let sess_kp = kp(7, 8);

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
                10_000,
                &enrollment.canonical_payload("admit_credential", None),
            )
            .unwrap();
        registry.admit_credential(enrollment, &auth, 100).unwrap();
    }

    let policy = EgressPolicy {
        id: "policy-protected-1".into(),
        allowed_destinations: vec!["https://allowed.example".into()],
    };

    let mut cache = LocalPolicyCache::new_protected(registry);
    cache
        .allowed_protocols
        .extend([Protocol::Tcp, Protocol::Https]);
    cache.upsert_egress_policy(policy.clone()).unwrap();

    let audit_path = env::temp_dir().join(format!("phase4a-audit-{}.log", uuid::Uuid::new_v4()));
    let mgr = LocalSessionManager::new(cache, PersistentAuditQueue::new(audit_path));

    ProtectedFixture {
        mgr,
        root_kp,
        admin_kp,
        peer_kp,
        sess_kp,
        policy,
    }
}

fn make_protected_lease(
    fx: &ProtectedFixture,
    session_id: &str,
    epoch: u64,
    nonce: &str,
    expires_at: u64,
) -> ProtectedSessionLease {
    let claims = ProtectedSessionLeaseClaims {
        session_id: session_id.into(),
        subject_node_id: "node-local".into(),
        audience: "node-local".into(),
        service_scope: "offline-relay".into(),
        egress_policy_id: fx.policy.id.clone(),
        egress_policy_digest: egress_policy_canonical_digest(&fx.policy),
        authorization_epoch: epoch,
        nonce: nonce.into(),
        issued_at: 100,
        expires_at,
        offline_freshness_deadline: expires_at,
        max_duration_secs: 600,
        max_bandwidth_mbps: 20,
        allowed_protocols: vec![Protocol::Https],
    };
    ProtectedSessionLease::sign("sess-1", claims, &fx.sess_kp).unwrap()
}

#[test]
fn legitimate_protected_execution_succeeds_end_to_end() {
    let mut fx = setup_protected_node();

    // 1. Peer distributes an administratively authorized v2 policy update via ProtectedPeerPolicySyncMessage.
    let v2_policy = EgressPolicy {
        id: "policy-protected-2".into(),
        allowed_destinations: vec!["https://compute.example".into()],
    };
    let admin_bundle = AuthorizedPolicyBundle::sign(
        "admin-1",
        v2_policy.clone(),
        1,
        1,
        "pol-2-v1",
        10_000,
        &fx.admin_kp,
    )
    .unwrap();
    let sync_msg = ProtectedPeerPolicySyncMessage::build(
        "peer-node-1",
        vec![admin_bundle],
        vec![],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-1",
            expires_at: 10_000,
            key_pair: &fx.peer_kp,
        },
    )
    .unwrap();
    let applied = fx.mgr.import_protected_peer_sync(&sync_msg, 120).unwrap();
    assert_eq!(applied, 1);

    // 2. Activate protected session bound to policy-protected-2 and meter traffic.
    let claims = ProtectedSessionLeaseClaims {
        session_id: "prot-sess-1".into(),
        subject_node_id: "node-local".into(),
        audience: "node-local".into(),
        service_scope: "offline-relay".into(),
        egress_policy_id: v2_policy.id.clone(),
        egress_policy_digest: egress_policy_canonical_digest(&v2_policy),
        authorization_epoch: 1,
        nonce: "lease-1".into(),
        issued_at: 100,
        expires_at: 5_000,
        offline_freshness_deadline: 5_000,
        max_duration_secs: 600,
        max_bandwidth_mbps: 20,
        allowed_protocols: vec![Protocol::Https],
    };
    let lease = ProtectedSessionLease::sign("sess-1", claims, &fx.sess_kp).unwrap();
    fx.mgr.activate_protected_session(lease, 150).unwrap();
    assert_eq!(fx.mgr.active_sessions(), 1);

    fx.mgr
        .record_traffic(
            "prot-sess-1",
            Protocol::Https,
            "https://compute.example/job",
            2_048,
            160,
        )
        .unwrap();
}

#[test]
fn legacy_downgrade_into_protected_execution_rejected() {
    let mut fx = setup_protected_node();
    assert_eq!(
        fx.mgr.cache.security_profile,
        SecurityProfile::ProtectedHybridPq
    );

    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let legacy_kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();

    // Legacy key insertion rejected
    assert!(fx
        .mgr
        .cache
        .upsert_verification_key("legacy-k1", legacy_kp.public_key().as_ref().to_vec())
        .is_err());

    // Legacy SessionLease rejected in protected mode
    let legacy_lease = SessionLease::sign(
        "sess-1",
        SessionLeaseClaims {
            session_id: "legacy-s1".into(),
            egress_policy_id: fx.policy.id.clone(),
            issued_at: 100,
            expires_at: 5_000,
            max_duration_secs: 300,
            max_bandwidth_mbps: 10,
            allowed_protocols: vec![Protocol::Https],
        },
        &legacy_kp,
    );
    assert!(fx.mgr.activate_session(legacy_lease, 150).is_err());

    // Legacy PeerPolicySyncMessage rejected in protected mode
    let legacy_sync = fx.mgr.export_peer_sync("node-legacy", &legacy_kp);
    assert!(fx.mgr.import_peer_sync(&legacy_sync).is_err());
}

#[test]
fn classical_only_lease_without_pq_witness_rejected_even_with_valid_ed25519() {
    let mut fx = setup_protected_node();
    let claims = ProtectedSessionLeaseClaims {
        session_id: "classical-only-sess".into(),
        subject_node_id: "node-local".into(),
        audience: "node-local".into(),
        service_scope: "offline-relay".into(),
        egress_policy_id: fx.policy.id.clone(),
        egress_policy_digest: egress_policy_canonical_digest(&fx.policy),
        authorization_epoch: 1,
        nonce: "n-cls".into(),
        issued_at: 100,
        expires_at: 5_000,
        offline_freshness_deadline: 5_000,
        max_duration_secs: 600,
        max_bandwidth_mbps: 20,
        allowed_protocols: vec![Protocol::Https],
    };
    let payload = claims.canonical_payload();
    // Simulate compromised Ed25519 key signing classical-only bundle (no ML-DSA-65 witness)
    let classical_sig = fx
        .sess_kp
        .sign_classical_legacy_only("sess-1", 1, "n-cls", 5_000, &payload);
    let lease = ProtectedSessionLease {
        claims,
        signature: classical_sig,
    };
    assert!(fx.mgr.activate_protected_session(lease, 150).is_err());

    // Also reject if algorithm field claims HybridEd25519MlDsa65 with missing PQ witness
    let mut lease2 = make_protected_lease(&fx, "classical-only-2", 1, "n-cls-2", 5_000);
    lease2.signature.mldsa65_sig = None;
    lease2.signature.algorithm = CryptoAlgorithmId::HybridEd25519MlDsa65;
    assert!(fx.mgr.activate_protected_session(lease2, 150).is_err());
}

#[test]
fn invalid_pq_signature_and_expired_lease_rejected() {
    let mut fx = setup_protected_node();

    // Invalid PQ signature (valid Ed25519, corrupted ML-DSA-65)
    let mut bad_pq_lease = make_protected_lease(&fx, "bad-pq", 1, "n-badpq", 5_000);
    bad_pq_lease.signature.mldsa65_sig.as_mut().unwrap()[20] ^= 0x55;
    assert!(fx
        .mgr
        .activate_protected_session(bad_pq_lease, 150)
        .is_err());

    // Expired lease
    let expired_lease = make_protected_lease(&fx, "expired-s", 1, "n-exp", 200);
    assert!(fx
        .mgr
        .activate_protected_session(expired_lease, 200)
        .is_err());
}

#[test]
fn cross_epoch_replay_and_policy_digest_mismatch_rejected() {
    let mut fx = setup_protected_node();
    let epoch1_lease = make_protected_lease(&fx, "ep1-sess", 1, "n-ep1", 5_000);

    // Mismatched policy digest rejected
    let mut bad_policy_lease = make_protected_lease(&fx, "bad-pol-sess", 1, "n-badpol", 5_000);
    bad_policy_lease.claims.egress_policy_digest = [0xAA; 32];
    let bad_pol_resigned =
        ProtectedSessionLease::sign("sess-1", bad_policy_lease.claims, &fx.sess_kp).unwrap();
    assert!(fx
        .mgr
        .activate_protected_session(bad_pol_resigned, 150)
        .is_err());

    // Advance registry epoch to 2
    let adv_payload = canonical_epoch_advance_payload(1, 2);
    let adv_auth = fx
        .root_kp
        .sign_protected("root-1", 1, "adv-2", 5_000, &adv_payload)
        .unwrap();
    fx.mgr
        .cache
        .trust_registry
        .as_mut()
        .unwrap()
        .advance_epoch(2, &adv_auth, 150)
        .unwrap();

    // Epoch 1 lease cannot be activated in epoch 2
    assert!(fx
        .mgr
        .activate_protected_session(epoch1_lease, 160)
        .is_err());
}

#[test]
fn peer_sync_cannot_introduce_untrusted_keys_or_stale_conflicting_policies() {
    let mut fx = setup_protected_node();

    // 1. Peer tries to inject raw verification_keys -> rejected
    let mut raw_key_sync = ProtectedPeerPolicySyncMessage::build(
        "peer-1",
        vec![],
        vec![],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-raw-key",
            expires_at: 10_000,
            key_pair: &fx.peer_kp,
        },
    )
    .unwrap();
    raw_key_sync
        .unapproved_verification_keys
        .insert("attacker-key".into(), vec![1; 32]);
    assert!(fx
        .mgr
        .import_protected_peer_sync(&raw_key_sync, 120)
        .is_err());

    // 2. Peer signs its own GovernedCredentialAction::Admit (peer authority escalation) -> rejected
    let rogue_kp = kp(41, 42);
    let rogue_enroll = CredentialEnrollment {
        key_id: "rogue-admin".into(),
        role: AuthorityRole::PolicyAdministrator,
        permissions: max_permissions_for_role(AuthorityRole::PolicyAdministrator),
        public_key: rogue_kp.public_key(),
        trust_root_id: "rogue-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let peer_forged_gov = fx
        .peer_kp
        .sign_protected(
            "peer-1",
            1,
            "peer-esc-admit",
            10_000,
            &rogue_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    let esc_sync = ProtectedPeerPolicySyncMessage::build(
        "peer-1",
        vec![],
        vec![GovernedCredentialAction::Admit {
            enrollment: rogue_enroll,
            governance_signature: peer_forged_gov,
        }],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-esc-1",
            expires_at: 10_000,
            key_pair: &fx.peer_kp,
        },
    )
    .unwrap();
    assert!(fx.mgr.import_protected_peer_sync(&esc_sync, 120).is_err());

    // 3. Peer signs policy bundle without independent PolicyAdministrator -> rejected
    let unauth_policy = EgressPolicy {
        id: "policy-unauth".into(),
        allowed_destinations: vec!["https://evil.example".into()],
    };
    let peer_as_admin = AuthorizedPolicyBundle::sign(
        "peer-1",
        unauth_policy,
        1,
        1,
        "pol-unauth",
        10_000,
        &fx.peer_kp,
    )
    .unwrap();
    let unauth_pol_sync = ProtectedPeerPolicySyncMessage::build(
        "peer-1",
        vec![peer_as_admin],
        vec![],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-unauth-pol",
            expires_at: 10_000,
            key_pair: &fx.peer_kp,
        },
    )
    .unwrap();
    assert!(fx
        .mgr
        .import_protected_peer_sync(&unauth_pol_sync, 120)
        .is_err());

    // 4. Stale and conflicting policy versions rejected; monotonic v2 accepted
    let p_v2 = EgressPolicy {
        id: fx.policy.id.clone(),
        allowed_destinations: vec!["https://v2.example".into()],
    };
    let bundle_v2 =
        AuthorizedPolicyBundle::sign("admin-1", p_v2.clone(), 2, 1, "p-v2", 10_000, &fx.admin_kp)
            .unwrap();
    let sync_v2 = ProtectedPeerPolicySyncMessage::build(
        "peer-1",
        vec![bundle_v2],
        vec![],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-v2",
            expires_at: 10_000,
            key_pair: &fx.peer_kp,
        },
    )
    .unwrap();
    assert_eq!(fx.mgr.import_protected_peer_sync(&sync_v2, 120).unwrap(), 1);

    // Stale version 1 < 2 rejected
    let bundle_v1_stale = AuthorizedPolicyBundle::sign(
        "admin-1",
        fx.policy.clone(),
        1,
        1,
        "p-v1-stale",
        10_000,
        &fx.admin_kp,
    )
    .unwrap();
    let sync_stale = ProtectedPeerPolicySyncMessage::build(
        "peer-1",
        vec![bundle_v1_stale],
        vec![],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-stale",
            expires_at: 10_000,
            key_pair: &fx.peer_kp,
        },
    )
    .unwrap();
    assert!(fx.mgr.import_protected_peer_sync(&sync_stale, 120).is_err());

    // Conflicting version 2 with different content rejected
    let p_v2_conflict = EgressPolicy {
        id: fx.policy.id.clone(),
        allowed_destinations: vec!["https://conflict.example".into()],
    };
    let bundle_v2_conflict = AuthorizedPolicyBundle::sign(
        "admin-1",
        p_v2_conflict,
        2,
        1,
        "p-v2-conflict",
        10_000,
        &fx.admin_kp,
    )
    .unwrap();
    let sync_conflict = ProtectedPeerPolicySyncMessage::build(
        "peer-1",
        vec![bundle_v2_conflict],
        vec![],
        ProtectedSigningParams {
            key_id: "peer-1",
            authorization_epoch: 1,
            nonce: "sync-conflict",
            expires_at: 10_000,
            key_pair: &fx.peer_kp,
        },
    )
    .unwrap();
    assert!(fx
        .mgr
        .import_protected_peer_sync(&sync_conflict, 120)
        .is_err());
}
