// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use mesh_coordinator::{
    MeshCoordinator, Task, TaskAssignmentStrategy, TaskRequirements, TaskResult,
};
use trust_governance::{
    max_permissions_for_role, AuthorityRole, CredentialEnrollment, ExecutionIntegrityClaim,
    HybridKeyPair, TrustRegistry,
};
use wasm_engine::WasmCall;
use zk_prover::{
    test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
    EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, GROTH16_BN254_PROOF_SYSTEM,
};

fn kp(ed_tag: u8, pq_tag: u8) -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds([ed_tag; 32], [pq_tag; 32]).unwrap()
}

fn setup_coordinator_with_authorized_task(
    task_id: &str,
    inputs: Vec<u8>,
    epoch: u64,
) -> (
    MeshCoordinator,
    trust_governance::CanonicalTaskContext,
    TrustRegistry,
    HybridKeyPair,
    CommitmentConsistencyProver,
    String,
) {
    let root_kp = kp(1, 2);
    let coord_kp = kp(9, 10);
    let mut registry =
        TrustRegistry::new(epoch, "root-1", root_kp.public_key(), "root-domain").unwrap();

    let enroll = CredentialEnrollment {
        key_id: "coord-1".into(),
        role: AuthorityRole::TaskCoordinator,
        permissions: max_permissions_for_role(AuthorityRole::TaskCoordinator),
        public_key: coord_kp.public_key(),
        trust_root_id: "coord-domain".into(),
        valid_from_epoch: epoch,
        valid_until_epoch: None,
    };
    let root_auth = root_kp
        .sign_protected(
            "root-1",
            epoch,
            "admit-coord",
            10_000,
            &enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    registry.admit_credential(enroll, &root_auth, 100).unwrap();

    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4B01);
    let prover = CommitmentConsistencyProver::new(pk, vk.clone()).unwrap();

    let task = Task {
        id: task_id.into(),
        wasm_call: WasmCall {
            module_path: "wasm-modules/sample.wasm".into(),
            function_name: "compute".into(),
            inputs,
        },
        requirements: TaskRequirements::default(),
        reward_amount: 10.0,
    };

    let policy = "strict-wasm-v1";
    let payload =
        MeshCoordinator::canonical_task_authorization_payload(&task, policy, epoch, &vk_fp);
    let coord_auth = coord_kp
        .sign_protected(
            "coord-1",
            epoch,
            format!("auth-{task_id}"),
            10_000,
            &payload,
        )
        .unwrap();

    let mut coordinator =
        MeshCoordinator::new("cluster-phase4a".into(), TaskAssignmentStrategy::Weighted)
            .with_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
            .unwrap();
    let ctx = coordinator
        .authorize_protected_task(
            &task,
            policy,
            epoch,
            &vk_fp,
            &coord_auth,
            &mut registry,
            100,
        )
        .unwrap();

    (coordinator, ctx, registry, coord_kp, prover, vk_fp)
}

#[test]
fn coordinator_accepts_legitimate_context_bound_execution() {
    let (coordinator, ctx, _reg, _kp, prover, _vk_fp) =
        setup_coordinator_with_authorized_task("task-legit", vec![1, 2, 3], 1);
    let output = b"legitimate-output".to_vec();
    let commitment = ctx.commit_with_result(&output);
    let proof = prover.generate_proof(&commitment, 25).unwrap();

    let result = TaskResult {
        task_id: "task-legit".into(),
        node_id: "node-1".into(),
        output,
        execution_time_ms: 25,
        proof: Some(proof.proof_data.clone()),
    };

    let accepted = coordinator
        .verify_protected_result(
            &result,
            Some(&proof),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly,
        )
        .unwrap();
    assert_eq!(accepted, commitment);
}

#[test]
fn coordinator_rejects_unrelated_task_proof_substitution() {
    let (mut coordinator, ctx_a, mut reg, coord_kp, prover, vk_fp) =
        setup_coordinator_with_authorized_task("task-a", vec![1, 2, 3], 1);

    let task_b = Task {
        id: "task-b".into(),
        wasm_call: WasmCall {
            module_path: "wasm-modules/sample.wasm".into(),
            function_name: "compute".into(),
            inputs: vec![4, 5, 6],
        },
        requirements: TaskRequirements::default(),
        reward_amount: 10.0,
    };
    let payload_b =
        MeshCoordinator::canonical_task_authorization_payload(&task_b, "strict-wasm-v1", 1, &vk_fp);
    let auth_b = coord_kp
        .sign_protected("coord-1", 1, "auth-task-b", 10_000, &payload_b)
        .unwrap();
    coordinator
        .authorize_protected_task(&task_b, "strict-wasm-v1", 1, &vk_fp, &auth_b, &mut reg, 100)
        .unwrap();

    // Generate valid proof for task-a
    let output = b"shared-output".to_vec();
    let commitment_a = ctx_a.commit_with_result(&output);
    let proof_a = prover.generate_proof(&commitment_a, 20).unwrap();

    // Submit proof_a as if it were for task-b -> MUST BE REJECTED
    let substituted = TaskResult {
        task_id: "task-b".into(),
        node_id: "node-1".into(),
        output,
        execution_time_ms: 20,
        proof: Some(proof_a.proof_data.clone()),
    };
    assert!(coordinator
        .verify_protected_result(
            &substituted,
            Some(&proof_a),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly
        )
        .is_err());
}

#[test]
fn coordinator_rejects_modified_result_missing_proof_epoch_replay_and_vk_or_circuit_swap() {
    let (coordinator, ctx, _reg, _kp, prover, _vk_fp) =
        setup_coordinator_with_authorized_task("task-adv", vec![10, 20], 1);
    let original_output = b"original-output".to_vec();
    let commitment = ctx.commit_with_result(&original_output);
    let proof = prover.generate_proof(&commitment, 15).unwrap();

    // 1. Modified execution result with unchanged proof
    let modified_result = TaskResult {
        task_id: "task-adv".into(),
        node_id: "node-1".into(),
        output: b"modified-output".to_vec(),
        execution_time_ms: 15,
        proof: Some(proof.proof_data.clone()),
    };
    assert!(coordinator
        .verify_protected_result(
            &modified_result,
            Some(&proof),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly
        )
        .is_err());

    // 2. Missing required proof
    let valid_result = TaskResult {
        task_id: "task-adv".into(),
        node_id: "node-1".into(),
        output: original_output.clone(),
        execution_time_ms: 15,
        proof: None,
    };
    assert!(coordinator
        .verify_protected_result(
            &valid_result,
            None,
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly
        )
        .is_err());

    // 3. Replay across incompatible authorization epoch
    assert!(coordinator
        .verify_protected_result(
            &valid_result,
            Some(&proof),
            2,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly
        )
        .is_err());

    // 4. Circuit / proof-system substitution
    let mut wrong_circuit = proof.clone();
    wrong_circuit.circuit_id = "rogue-circuit".into();
    assert!(coordinator
        .verify_protected_result(
            &valid_result,
            Some(&wrong_circuit),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly
        )
        .is_err());

    let mut wrong_sys = proof.clone();
    wrong_sys.proof_system = "plonk-fake".into();
    assert!(coordinator
        .verify_protected_result(
            &valid_result,
            Some(&wrong_sys),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly
        )
        .is_err());

    // 5. Incorrect expected public inputs supplied
    let mut wrong_pi = proof.clone();
    wrong_pi.public_inputs = vec![0xDE; wrong_pi.public_inputs.len()];
    assert!(coordinator
        .verify_protected_result(
            &valid_result,
            Some(&wrong_pi),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly
        )
        .is_err());

    // 6. Unauthorized verification-key substitution (proof from a different Groth16 setup)
    let (_rogue_pk, rogue_vk, rogue_fp) = insecure_test_setup_with_seed(0x9999);
    let mut coordinator_with_alt_vk =
        MeshCoordinator::new("cluster-rogue".into(), TaskAssignmentStrategy::Weighted)
            .with_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &rogue_vk)
            .unwrap();
    // Register task on coordinator_with_alt_vk using same context
    let root_kp = kp(1, 2);
    let coord_kp = kp(9, 10);
    let mut reg2 = TrustRegistry::new(1, "root-1", root_kp.public_key(), "root-domain").unwrap();
    let enroll = CredentialEnrollment {
        key_id: "coord-1".into(),
        role: AuthorityRole::TaskCoordinator,
        permissions: max_permissions_for_role(AuthorityRole::TaskCoordinator),
        public_key: coord_kp.public_key(),
        trust_root_id: "coord-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let ra = root_kp
        .sign_protected(
            "root-1",
            1,
            "admit-c",
            10_000,
            &enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    reg2.admit_credential(enroll, &ra, 100).unwrap();
    let task_dup = Task {
        id: "task-adv".into(),
        wasm_call: WasmCall {
            module_path: "wasm-modules/sample.wasm".into(),
            function_name: "compute".into(),
            inputs: vec![10, 20],
        },
        requirements: TaskRequirements::default(),
        reward_amount: 10.0,
    };
    let p_dup = MeshCoordinator::canonical_task_authorization_payload(
        &task_dup,
        "strict-wasm-v1",
        1,
        &rogue_fp,
    );
    let a_dup = coord_kp
        .sign_protected("coord-1", 1, "auth-dup", 10_000, &p_dup)
        .unwrap();
    coordinator_with_alt_vk
        .authorize_protected_task(
            &task_dup,
            "strict-wasm-v1",
            1,
            &rogue_fp,
            &a_dup,
            &mut reg2,
            100,
        )
        .unwrap();

    // Proof generated under prover's PK fails verification under rogue/mismatched VK
    assert!(coordinator_with_alt_vk
        .verify_protected_result(
            &TaskResult {
                task_id: "task-adv".into(),
                node_id: "node-1".into(),
                output: original_output,
                execution_time_ms: 15,
                proof: Some(proof.proof_data.clone()),
            },
            Some(&proof),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly
        )
        .is_err());

    // 7. Unsupported execution-integrity claims rejected
    assert_eq!(proof.circuit_id, EXPERIMENTAL_COMMITMENT_CIRCUIT_ID);
    assert_eq!(proof.proof_system, GROTH16_BN254_PROOF_SYSTEM);
    assert!(coordinator
        .verify_protected_result(
            &TaskResult {
                task_id: "task-adv".into(),
                node_id: "node-1".into(),
                output: b"original-output".to_vec(),
                execution_time_ms: 15,
                proof: Some(proof.proof_data.clone()),
            },
            Some(&proof),
            1,
            ExecutionIntegrityClaim::FullWasmExecution,
        )
        .is_err());
}
