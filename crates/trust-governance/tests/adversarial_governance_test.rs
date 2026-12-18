// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use std::collections::BTreeSet;
use trust_governance::{
    canonical_epoch_advance_payload, evaluate_byzantine_quorum, evaluate_quorum_with_dependencies,
    max_permissions_for_role, verify_protected_signature, AuthorityRole, ByzantineQuorumParams,
    CanonicalEncoder, CredentialEnrollment, CryptoAlgorithmId, DependencyGraph, GovernanceError,
    HybridAuthError, HybridKeyPair, Permission, SecurityProfile, TrustRegistry,
};

fn seed(tag: u8) -> [u8; 32] {
    [tag; 32]
}

fn kp(ed_tag: u8, pq_tag: u8) -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds(seed(ed_tag), seed(pq_tag)).unwrap()
}

fn bootstrap_registry() -> (TrustRegistry, HybridKeyPair) {
    let root_kp = kp(1, 2);
    let registry = TrustRegistry::new(1, "root-1", root_kp.public_key(), "root-domain-a").unwrap();
    (registry, root_kp)
}

#[test]
fn classical_authorization_without_pq_witness_rejected() {
    let root_kp = kp(1, 2);
    let payload = b"protected-op-payload";
    // Simulate classical Ed25519 compromise/signing without ML-DSA-65 witness
    let mut bundle = root_kp.sign_classical_legacy_only("root-1", 1, "n-1", 500, payload);
    // Even if attacker tries to forge the algorithm header to Hybrid without PQ sig
    bundle.algorithm = CryptoAlgorithmId::HybridEd25519MlDsa65;

    let err = verify_protected_signature(
        SecurityProfile::ProtectedHybridPq,
        &root_kp.public_key(),
        &bundle,
        payload,
        1,
        100,
    )
    .unwrap_err();
    assert_eq!(err, HybridAuthError::MissingPostQuantumWitness);
}

#[test]
fn algorithm_downgrade_and_legacy_profile_rejected() {
    let root_kp = kp(1, 2);
    let payload = b"protected-op-payload";
    let legacy_bundle = root_kp.sign_classical_legacy_only("root-1", 1, "n-1", 500, payload);

    let err = verify_protected_signature(
        SecurityProfile::ProtectedHybridPq,
        &root_kp.public_key(),
        &legacy_bundle,
        payload,
        1,
        100,
    )
    .unwrap_err();
    assert_eq!(
        err,
        HybridAuthError::AlgorithmDowngradeRejected(CryptoAlgorithmId::ClassicalEd25519Legacy)
    );

    let hybrid_bundle = root_kp
        .sign_protected("root-1", 1, "n-2", 500, payload)
        .unwrap();
    let profile_err = verify_protected_signature(
        SecurityProfile::LegacyClassical,
        &root_kp.public_key(),
        &hybrid_bundle,
        payload,
        1,
        100,
    )
    .unwrap_err();
    assert_eq!(
        profile_err,
        HybridAuthError::LegacyProfileRejectedForProtectedOp
    );
}

#[test]
fn invalid_post_quantum_signature_rejected_even_with_valid_ed25519() {
    let root_kp = kp(1, 2);
    let payload = b"protected-op-payload";
    let mut bundle = root_kp
        .sign_protected("root-1", 1, "n-1", 500, payload)
        .unwrap();

    // Corrupt a byte inside the ML-DSA-65 signature while keeping Ed25519 intact.
    let pq_sig = bundle.mldsa65_sig.as_mut().unwrap();
    pq_sig[10] ^= 0xFF;

    let err = verify_protected_signature(
        SecurityProfile::ProtectedHybridPq,
        &root_kp.public_key(),
        &bundle,
        payload,
        1,
        100,
    )
    .unwrap_err();
    assert_eq!(err, HybridAuthError::InvalidPostQuantumSignature);
}

#[test]
fn untrusted_and_self_authorized_key_introduction_rejected() {
    let (mut registry, _root_kp) = bootstrap_registry();
    let rogue_kp = kp(11, 12);

    let proposal = CredentialEnrollment {
        key_id: "rogue-key".into(),
        role: AuthorityRole::SessionAuthority,
        permissions: max_permissions_for_role(AuthorityRole::SessionAuthority),
        public_key: rogue_kp.public_key(),
        trust_root_id: "rogue-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };

    // Self-signed admission attempt
    let payload = proposal.canonical_payload("admit_credential", None);
    let self_auth = rogue_kp
        .sign_protected("rogue-key", 1, "self-1", 500, &payload)
        .unwrap();

    let err = registry
        .admit_credential(proposal.clone(), &self_auth, 100)
        .unwrap_err();
    assert_eq!(
        err,
        GovernanceError::SelfAuthorizationRejected("rogue-key".into())
    );

    // Unknown signer admission attempt
    let unknown_auth = rogue_kp
        .sign_protected("unknown-root", 1, "unk-1", 500, &payload)
        .unwrap();
    let err2 = registry
        .admit_credential(proposal, &unknown_auth, 100)
        .unwrap_err();
    assert_eq!(
        err2,
        GovernanceError::UnknownCredential("unknown-root".into())
    );
}

#[test]
fn peer_and_policy_admin_authority_escalation_rejected() {
    let (mut registry, root_kp) = bootstrap_registry();

    // Enroll legitimate PolicyAdministrator and PeerSyncNode
    let admin_kp = kp(3, 4);
    let admin_enroll = CredentialEnrollment {
        key_id: "policy-admin-1".into(),
        role: AuthorityRole::PolicyAdministrator,
        permissions: max_permissions_for_role(AuthorityRole::PolicyAdministrator),
        public_key: admin_kp.public_key(),
        trust_root_id: "admin-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let root_auth_admin = root_kp
        .sign_protected(
            "root-1",
            1,
            "admit-admin",
            500,
            &admin_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    registry
        .admit_credential(admin_enroll, &root_auth_admin, 100)
        .unwrap();

    let peer_kp = kp(5, 6);
    let peer_enroll = CredentialEnrollment {
        key_id: "peer-1".into(),
        role: AuthorityRole::PeerSyncNode,
        permissions: max_permissions_for_role(AuthorityRole::PeerSyncNode),
        public_key: peer_kp.public_key(),
        trust_root_id: "peer-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let root_auth_peer = root_kp
        .sign_protected(
            "root-1",
            1,
            "admit-peer",
            500,
            &peer_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    registry
        .admit_credential(peer_enroll, &root_auth_peer, 100)
        .unwrap();

    // 1. PolicyAdministrator attempts to admit a new key -> MissingPermission(AdmitTrustRoot)
    let new_kp = kp(7, 8);
    let new_enroll = CredentialEnrollment {
        key_id: "sess-1".into(),
        role: AuthorityRole::SessionAuthority,
        permissions: max_permissions_for_role(AuthorityRole::SessionAuthority),
        public_key: new_kp.public_key(),
        trust_root_id: "sess-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let admin_try = admin_kp
        .sign_protected(
            "policy-admin-1",
            1,
            "esc-1",
            500,
            &new_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    let err_admin = registry
        .admit_credential(new_enroll.clone(), &admin_try, 100)
        .unwrap_err();
    assert!(matches!(
        err_admin,
        GovernanceError::MissingPermission {
            required: Permission::AdmitTrustRoot,
            ..
        }
    ));

    // 2. PeerSyncNode attempts to escalate a new PeerSyncNode with AdmitTrustRoot permission -> rejected
    let mut escalated_perms: BTreeSet<Permission> =
        max_permissions_for_role(AuthorityRole::PeerSyncNode);
    escalated_perms.insert(Permission::AdmitTrustRoot);
    let escalated_enroll = CredentialEnrollment {
        key_id: "peer-esc".into(),
        role: AuthorityRole::PeerSyncNode,
        permissions: escalated_perms,
        public_key: new_kp.public_key(),
        trust_root_id: "peer-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let root_try = root_kp
        .sign_protected(
            "root-1",
            1,
            "esc-2",
            500,
            &escalated_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    let err_esc = registry
        .admit_credential(escalated_enroll, &root_try, 100)
        .unwrap_err();
    assert_eq!(
        err_esc,
        GovernanceError::AuthorityExpansionRejected {
            role: AuthorityRole::PeerSyncNode,
            permission: Permission::AdmitTrustRoot
        }
    );

    // 3. PeerSyncNode attempts to advance epoch -> MissingPermission(AdvanceEpoch)
    let epoch_payload = canonical_epoch_advance_payload(1, 2);
    let peer_epoch_sig = peer_kp
        .sign_protected("peer-1", 1, "esc-3", 500, &epoch_payload)
        .unwrap();
    let err_epoch = registry.advance_epoch(2, &peer_epoch_sig, 100).unwrap_err();
    assert!(matches!(
        err_epoch,
        GovernanceError::MissingPermission {
            required: Permission::AdvanceEpoch,
            ..
        }
    ));
}

#[test]
fn shared_transitive_trust_root_detected_even_when_nominal_roots_disjoint() {
    let mut graph = DependencyGraph::new();
    // Nominal strands appear distinct: strand_a uses "signer-a", strand_b uses "signer-b"
    graph.add_dependency("signer-a", "hsm-vendor-x");
    graph.add_dependency("signer-b", "cloud-kms-y");
    graph.add_dependency("hsm-vendor-x", "shared-admin-ca");
    graph.add_dependency("cloud-kms-y", "shared-admin-ca");

    let analysis = graph.analyze_shared_roots(&["signer-a"], &["signer-b"]);
    assert!(analysis.nominal_disjoint);
    assert!(!analysis.closure_disjoint);
    assert!(analysis.transitive_intersection.contains("shared-admin-ca"));
    assert!(analysis.hidden_transitive_roots.contains("shared-admin-ca"));

    // Separate independent dependency topology has closure_disjoint == true
    let mut clean_graph = DependencyGraph::new();
    clean_graph.add_dependency("signer-a", "org-a-root");
    clean_graph.add_dependency("signer-b", "org-b-root");
    let clean = clean_graph.analyze_shared_roots(&["signer-a"], &["signer-b"]);
    assert!(clean.nominal_disjoint);
    assert!(clean.closure_disjoint);
}

#[test]
fn byzantine_quorum_governance_enforces_3c_plus_2f_lt_n_and_shared_root_collapse() {
    // n=4, c=1, f=0 => 3(1) + 2(0) = 3 < 4 -> feasible, q* = 4 - 1 - 0 = 3
    let q_ok = evaluate_byzantine_quorum(ByzantineQuorumParams { n: 4, c: 1, f: 0 }).unwrap();
    assert_eq!(q_ok.q_star, 3);
    assert_eq!(q_ok.guaranteed_honest_intersection_margin, 1);
    assert!(!q_ok.assumptions.is_byzantine_consensus_protocol);

    // n=6, c=1, f=1 => 3(1) + 2(1) = 5 < 6 -> feasible, q* = 6 - 1 - 1 = 4
    let q_ok2 = evaluate_byzantine_quorum(ByzantineQuorumParams { n: 6, c: 1, f: 1 }).unwrap();
    assert_eq!(q_ok2.q_star, 4);

    // Infeasible: n=4, c=1, f=1 => 3(1) + 2(1) = 5 >= 4
    let err = evaluate_byzantine_quorum(ByzantineQuorumParams { n: 4, c: 1, f: 1 }).unwrap_err();
    assert!(matches!(
        err,
        GovernanceError::InfeasibleByzantineQuorum {
            n: 4,
            c: 1,
            f: 1,
            lhs: 5
        }
    ));

    // Infeasible boundary: n=3, c=1, f=0 => 3(1) + 0 = 3 >= 3
    assert!(matches!(
        evaluate_byzantine_quorum(ByzantineQuorumParams { n: 3, c: 1, f: 0 }).unwrap_err(),
        GovernanceError::InfeasibleByzantineQuorum { .. }
    ));

    // Shared transitive root collapses an otherwise feasible n=4, c=1, f=0 committee
    let mut graph = DependencyGraph::new();
    graph.add_dependency("m1-key", "shared-kms");
    graph.add_dependency("m2-key", "shared-kms");
    graph.add_dependency("m3-key", "isolated-3");
    graph.add_dependency("m4-key", "isolated-4");

    let collapse_err = evaluate_quorum_with_dependencies(
        ByzantineQuorumParams { n: 4, c: 1, f: 0 },
        &[
            ("m1", "m1-key"),
            ("m2", "m2-key"),
            ("m3", "m3-key"),
            ("m4", "m4-key"),
        ],
        &["shared-kms"],
        &graph,
    )
    .unwrap_err();
    assert_eq!(
        collapse_err,
        GovernanceError::SharedRootQuorumCollapse {
            n: 4,
            effective_c: 2,
            f: 0
        }
    );
}

#[test]
fn governed_selective_replacement_preserves_other_roots_and_retires_old_key() {
    let (mut registry, root_kp) = bootstrap_registry();

    let sess1_kp = kp(21, 22);
    let sess1_enroll = CredentialEnrollment {
        key_id: "sess-1".into(),
        role: AuthorityRole::SessionAuthority,
        permissions: max_permissions_for_role(AuthorityRole::SessionAuthority),
        public_key: sess1_kp.public_key(),
        trust_root_id: "sess-domain-1".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let root_admit_sess1 = root_kp
        .sign_protected(
            "root-1",
            1,
            "admit-s1",
            500,
            &sess1_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    registry
        .admit_credential(sess1_enroll, &root_admit_sess1, 100)
        .unwrap();

    // Also enroll an independent TaskCoordinator that must remain valid after selective replacement
    let coord_kp = kp(31, 32);
    let coord_enroll = CredentialEnrollment {
        key_id: "coord-1".into(),
        role: AuthorityRole::TaskCoordinator,
        permissions: max_permissions_for_role(AuthorityRole::TaskCoordinator),
        public_key: coord_kp.public_key(),
        trust_root_id: "coord-domain-1".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let root_admit_coord = root_kp
        .sign_protected(
            "root-1",
            1,
            "admit-c1",
            500,
            &coord_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    registry
        .admit_credential(coord_enroll, &root_admit_coord, 100)
        .unwrap();

    // Unauthorized replacement by new key itself must be rejected
    let sess2_kp = kp(23, 24);
    let sess2_enroll = CredentialEnrollment {
        key_id: "sess-2".into(),
        role: AuthorityRole::SessionAuthority,
        permissions: max_permissions_for_role(AuthorityRole::SessionAuthority),
        public_key: sess2_kp.public_key(),
        trust_root_id: "sess-domain-2".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let self_replace_payload = sess2_enroll.canonical_payload("replace_credential", Some("sess-1"));
    let self_replace_auth = sess2_kp
        .sign_protected("sess-2", 1, "self-rep", 500, &self_replace_payload)
        .unwrap();
    assert_eq!(
        registry
            .replace_credential("sess-1", sess2_enroll.clone(), &self_replace_auth, 100)
            .unwrap_err(),
        GovernanceError::SelfAuthorizationRejected("sess-2".into())
    );

    // Legitimate TrustRootAuthority selective replacement succeeds
    let root_replace_auth = root_kp
        .sign_protected("root-1", 1, "rep-s1", 500, &self_replace_payload)
        .unwrap();
    registry
        .replace_credential("sess-1", sess2_enroll, &root_replace_auth, 100)
        .unwrap();

    // Retired key sess-1 is rejected; replacement sess-2 and untouched coord-1 succeed!
    let mut enc = CanonicalEncoder::new(b"TEST-OP");
    enc.push_str("ok");
    let test_payload = enc.finish();

    let old_sig = sess1_kp
        .sign_protected("sess-1", 1, "use-old", 500, &test_payload)
        .unwrap();
    assert_eq!(
        registry
            .verify_authorized_action(&old_sig, &test_payload, Permission::AuthorizeSession, 110)
            .unwrap_err(),
        GovernanceError::CredentialRevoked("sess-1".into())
    );

    let new_sig = sess2_kp
        .sign_protected("sess-2", 1, "use-new", 500, &test_payload)
        .unwrap();
    assert!(registry
        .verify_authorized_action(&new_sig, &test_payload, Permission::AuthorizeSession, 110)
        .is_ok());

    let coord_sig = coord_kp
        .sign_protected("coord-1", 1, "use-coord", 500, &test_payload)
        .unwrap();
    assert!(registry
        .verify_authorized_action(&coord_sig, &test_payload, Permission::AuthorizeTask, 110)
        .is_ok());
}

#[test]
fn expired_and_cross_epoch_replay_rejected() {
    let (mut registry, root_kp) = bootstrap_registry();
    let payload = b"epoch-bound-action";

    // Expired authorization
    let expired_sig = root_kp
        .sign_protected("root-1", 1, "exp-1", 100, payload)
        .unwrap();
    assert_eq!(
        registry
            .verify_authorized_action(&expired_sig, payload, Permission::DistributePolicy, 100)
            .unwrap_err(),
        GovernanceError::Crypto(HybridAuthError::AuthorizationExpired {
            now: 100,
            expires_at: 100
        })
    );

    // Valid in epoch 1
    let epoch1_sig = root_kp
        .sign_protected("root-1", 1, "ep1-1", 500, payload)
        .unwrap();
    let epoch1_sig_replay_later = root_kp
        .sign_protected("root-1", 1, "ep1-2", 500, payload)
        .unwrap();
    assert!(registry
        .verify_authorized_action(&epoch1_sig, payload, Permission::DistributePolicy, 110)
        .is_ok());

    // Replay of same nonce in same epoch rejected
    assert_eq!(
        registry
            .verify_authorized_action(&epoch1_sig, payload, Permission::DistributePolicy, 110)
            .unwrap_err(),
        GovernanceError::Crypto(HybridAuthError::ReplayDetected {
            epoch: 1,
            key_id: "root-1".into(),
            nonce: "ep1-1".into()
        })
    );

    // Advance epoch to 2
    let adv_payload = canonical_epoch_advance_payload(1, 2);
    let adv_sig = root_kp
        .sign_protected("root-1", 1, "adv-2", 500, &adv_payload)
        .unwrap();
    registry.advance_epoch(2, &adv_sig, 115).unwrap();
    assert_eq!(registry.current_epoch(), 2);

    // Epoch 1 signature replayed in epoch 2 rejected
    assert_eq!(
        registry
            .verify_authorized_action(
                &epoch1_sig_replay_later,
                payload,
                Permission::DistributePolicy,
                120
            )
            .unwrap_err(),
        GovernanceError::Crypto(HybridAuthError::EpochMismatch {
            expected: 2,
            actual: 1
        })
    );
}

#[test]
fn phase4c_hardening_quorum_dependency_cut_and_credential_bounds() {
    use std::collections::HashSet;

    // 1. TrustRegistry rejects epoch 0 and invalid credential bounds / double revocation.
    let root_kp = kp(71, 72);
    assert!(matches!(
        TrustRegistry::new(0, "root-1", root_kp.public_key(), "root-domain").unwrap_err(),
        GovernanceError::InvalidConfiguration(_)
    ));
    let mut reg = TrustRegistry::new(1, "root-1", root_kp.public_key(), "root-domain").unwrap();

    let sess_kp = kp(73, 74);
    let bad_interval = CredentialEnrollment {
        key_id: "sess-bad".into(),
        role: AuthorityRole::SessionAuthority,
        permissions: max_permissions_for_role(AuthorityRole::SessionAuthority),
        public_key: sess_kp.public_key(),
        trust_root_id: "sess-domain".into(),
        valid_from_epoch: 5,
        valid_until_epoch: Some(2),
    };
    let bad_sig = root_kp
        .sign_protected(
            "root-1",
            1,
            "admit-bad",
            500,
            &bad_interval.canonical_payload("admit_credential", None),
        )
        .unwrap();
    assert!(matches!(
        reg.admit_credential(bad_interval, &bad_sig, 100)
            .unwrap_err(),
        GovernanceError::InvalidConfiguration(_)
    ));

    // Admit valid credential, revoke once, second revoke rejected cleanly.
    let ok_enroll = CredentialEnrollment {
        key_id: "sess-ok".into(),
        role: AuthorityRole::SessionAuthority,
        permissions: max_permissions_for_role(AuthorityRole::SessionAuthority),
        public_key: sess_kp.public_key(),
        trust_root_id: "sess-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let ok_sig = root_kp
        .sign_protected(
            "root-1",
            1,
            "admit-ok",
            500,
            &ok_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    reg.admit_credential(ok_enroll, &ok_sig, 100).unwrap();

    let rev_payload = trust_governance::canonical_revoke_credential_payload("sess-ok", 1);
    let rev_sig1 = root_kp
        .sign_protected("root-1", 1, "rev-1", 500, &rev_payload)
        .unwrap();
    reg.revoke_credential("sess-ok", &rev_sig1, 110).unwrap();
    let rev_sig2 = root_kp
        .sign_protected("root-1", 1, "rev-2", 500, &rev_payload)
        .unwrap();
    assert_eq!(
        reg.revoke_credential("sess-ok", &rev_sig2, 111)
            .unwrap_err(),
        GovernanceError::CredentialRevoked("sess-ok".into())
    );

    // 2. Quorum with dependencies recomputes q_star when effective_c > c remains feasible!
    // n=10, c=1, f=1 => nominal q* = 8, but 1 compromised root hits 2 members -> effective_c = 2:
    // 3(2) + 2(1) = 8 < 10 still feasible, so q* MUST drop to 10 - 2 - 1 = 7!
    let mut dg = DependencyGraph::new();
    dg.add_dependency("m1-r", "shared-kms");
    dg.add_dependency("m2-r", "shared-kms");
    let res = evaluate_quorum_with_dependencies(
        ByzantineQuorumParams { n: 10, c: 1, f: 1 },
        &[
            ("m1", "m1-r"),
            ("m2", "m2-r"),
            ("m3", "r3"),
            ("m4", "r4"),
            ("m5", "r5"),
            ("m6", "r6"),
            ("m7", "r7"),
            ("m8", "r8"),
            ("m9", "r9"),
            ("m10", "r10"),
        ],
        &["shared-kms"],
        &dg,
    )
    .unwrap();
    assert_eq!(res.c, 2);
    assert_eq!(res.q_star, 7);
    assert_eq!(res.guaranteed_honest_intersection_margin, 2);

    // Mismatched member_roots length or duplicate member_id rejected.
    assert!(matches!(
        evaluate_quorum_with_dependencies(
            ByzantineQuorumParams { n: 4, c: 1, f: 0 },
            &[("m1", "r1"), ("m2", "r2")],
            &[],
            &dg,
        )
        .unwrap_err(),
        GovernanceError::InvalidConfiguration(_)
    ));

    // 3. Exact minimum initiating-root cut matches CRV-DEF-003.
    let mut cut_graph = DependencyGraph::new();
    cut_graph.add_dependency("ed-signer", "hsm-shared");
    cut_graph.add_dependency("pq-signer", "hsm-shared");
    let (cost_shared, witness_shared) = cut_graph
        .minimum_initiating_root_cut(&[&["ed-signer", "pq-signer"]], &HashSet::new(), None)
        .unwrap()
        .unwrap();
    assert_eq!(cost_shared, 1);
    assert!(witness_shared.contains("hsm-shared"));

    let mut disj_graph = DependencyGraph::new();
    disj_graph.add_dependency("ed-signer", "hsm-a");
    disj_graph.add_dependency("pq-signer", "hsm-b");
    let (cost_disj, _) = disj_graph
        .minimum_initiating_root_cut(&[&["ed-signer", "pq-signer"]], &HashSet::new(), None)
        .unwrap()
        .unwrap();
    assert_eq!(cost_disj, 2);
}
