// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Bounded security mutation-sensitivity tests (Phase 4B Addendum Section 5).
//!
//! Verifies that mutating or dropping individual security-critical guards flips
//! verified acceptances into hard rejections (establishing non-vacuity of the checks).

use trust_governance::{
    canonical_epoch_advance_payload, evaluate_byzantine_quorum, max_permissions_for_role,
    sha3_256_bytes, AuthorityRole, ByzantineQuorumParams, CanonicalTaskContext,
    CredentialEnrollment, DependencyGraph, HybridKeyPair, SecurityProfile, TrustRegistry,
    WorkerExecutionReceipt,
};

fn kp(ed_tag: u8, pq_tag: u8) -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds([ed_tag; 32], [pq_tag; 32]).unwrap()
}

fn fixture() -> (TrustRegistry, HybridKeyPair, HybridKeyPair, HybridKeyPair) {
    let root_kp = kp(51, 52);
    let coord_kp = kp(53, 54);
    let worker_kp = kp(55, 56);
    let mut reg = TrustRegistry::new(1, "root-m", root_kp.public_key(), "root-m").unwrap();
    for (id, role, key_pair, domain) in [
        ("coord-m", AuthorityRole::TaskCoordinator, &coord_kp, "d-c"),
        (
            "worker-m",
            AuthorityRole::ExecutionWorker,
            &worker_kp,
            "d-w",
        ),
    ] {
        let enroll = CredentialEnrollment {
            key_id: id.into(),
            role,
            permissions: max_permissions_for_role(role),
            public_key: key_pair.public_key(),
            trust_root_id: domain.into(),
            valid_from_epoch: 1,
            valid_until_epoch: None,
        };
        let auth = root_kp
            .sign_protected(
                "root-m",
                1,
                format!("admit-{id}"),
                10_000,
                &enroll.canonical_payload("admit_credential", None),
            )
            .unwrap();
        reg.admit_credential(enroll, &auth, 100).unwrap();
    }
    (reg, root_kp, coord_kp, worker_kp)
}

#[test]
fn mutation_sensitivity_of_pq_witness_replay_receipt_quorum_and_dependency_guards() {
    let (mut reg, root_kp, _coord_kp, worker_kp) = fixture();

    let ctx = CanonicalTaskContext {
        task_id: "task-mut-1".into(),
        security_profile: SecurityProfile::ProtectedHybridPq,
        workload_digest: sha3_256_bytes(b"wasm-mod"),
        input_digest: sha3_256_bytes(b"inputs"),
        execution_policy: "strict".into(),
        authorization_epoch: 1,
        proof_system: "groth16-bn254".into(),
        circuit_id: "experimental_commitment_consistency_groth16_v1".into(),
        verification_key_fingerprint: "fp-mut-1".into(),
    };
    let result_digest = sha3_256_bytes(b"output");

    // Control baseline: valid WorkerExecutionReceipt succeeds once.
    let valid_rcpt = WorkerExecutionReceipt::sign(
        "worker-m",
        "task-mut-1",
        "node-w1",
        ctx.input_digest,
        result_digest,
        1,
        "rcpt-mut-1",
        5000,
        &worker_kp,
    )
    .unwrap();
    let mut reg_ok = reg.clone();
    assert!(valid_rcpt
        .verify_against_context(&ctx, "node-w1", &result_digest, &mut reg_ok, 150)
        .is_ok());

    // Mutation 1: Strip or corrupt ML-DSA-65 witness -> MUST reject.
    let mut no_pq = valid_rcpt.clone();
    no_pq.signature.mldsa65_sig = None;
    let mut reg_m1 = reg.clone();
    assert!(no_pq
        .verify_against_context(&ctx, "node-w1", &result_digest, &mut reg_m1, 150)
        .is_err());

    let mut flipped_pq = valid_rcpt.clone();
    if let Some(ref mut sig) = flipped_pq.signature.mldsa65_sig {
        sig[7] ^= 0x01;
    }
    let mut reg_m2 = reg.clone();
    assert!(flipped_pq
        .verify_against_context(&ctx, "node-w1", &result_digest, &mut reg_m2, 150)
        .is_err());

    // Mutation 2: Reuse identical nonce (replay guard) -> MUST reject on 2nd verification.
    assert!(valid_rcpt
        .verify_against_context(&ctx, "node-w1", &result_digest, &mut reg_ok, 151)
        .is_err());

    // Mutation 3: Mutate expected worker node identity -> MUST reject.
    let mut reg_m3 = reg.clone();
    assert!(valid_rcpt
        .verify_against_context(&ctx, "node-wrong", &result_digest, &mut reg_m3, 150)
        .is_err());

    // Mutation 4: Mutate epoch ahead of receipt -> MUST reject cross-epoch receipt.
    let adv_sig = root_kp
        .sign_protected(
            "root-m",
            1,
            "adv-ep2",
            5000,
            &canonical_epoch_advance_payload(1, 2),
        )
        .unwrap();
    reg.advance_epoch(2, &adv_sig, 160).unwrap();
    let mut ctx_ep2 = ctx.clone();
    ctx_ep2.authorization_epoch = 2;
    assert!(valid_rcpt
        .verify_against_context(&ctx_ep2, "node-w1", &result_digest, &mut reg, 165)
        .is_err());

    // Mutation 5: Byzantine quorum exact boundary 3c + 2f < n (n=7).
    assert!(evaluate_byzantine_quorum(ByzantineQuorumParams { n: 7, c: 1, f: 1 }).is_ok());
    assert!(evaluate_byzantine_quorum(ByzantineQuorumParams { n: 7, c: 1, f: 2 }).is_err());
    assert!(evaluate_byzantine_quorum(ByzantineQuorumParams { n: 7, c: 2, f: 1 }).is_err());

    // Mutation 6: Shared transitive root edge flips closure-disjointness from true -> false.
    let mut dg = DependencyGraph::new();
    dg.add_dependency("root-ed", "hsm-a");
    dg.add_dependency("root-pq", "hsm-b");
    assert!(
        dg.analyze_shared_roots(&["root-ed"], &["root-pq"])
            .closure_disjoint
    );
    dg.add_dependency("hsm-b", "shared-supply-chain-lib");
    dg.add_dependency("hsm-a", "shared-supply-chain-lib");
    assert!(
        !dg.analyze_shared_roots(&["root-ed"], &["root-pq"])
            .closure_disjoint
    );
}
