// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use api_server::models::ProofVerificationRequest;
use api_server::state::{
    build_api_task_context, verify_task_result_proof_against_context, AppState,
    TaskProofVerificationInput,
};
use base64::Engine;
use trust_governance::{canonical_json_bytes, ExecutionIntegrityClaim, SecurityProfile};
use uuid::Uuid;
use zk_prover::{
    test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
    TrustedVerificationKeyStore, EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
};

#[test]
fn api_context_bound_proof_verification_enforces_task_and_result_binding() {
    let task_id = Uuid::new_v4();
    let other_task_id = Uuid::new_v4();
    let task_type = "wasm_execution";
    let wasm_module = Some("base64wasmmodule==");
    let task_inputs = serde_json::json!({"x": 42, "mode": "eval"});
    let result_json = serde_json::json!({"answer": 84});

    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4B11);
    let mut vk_store = TrustedVerificationKeyStore::new();
    vk_store
        .register_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
        .unwrap();
    let trusted_verifier = vk_store
        .get(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk_fp)
        .unwrap();
    let prover = CommitmentConsistencyProver::new(pk, vk).unwrap();

    let ctx = build_api_task_context(
        task_id,
        SecurityProfile::ProtectedHybridPq,
        task_type,
        wasm_module,
        &task_inputs,
        true,
        1,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
        &vk_fp,
    );
    let commitment = ctx.commit_with_json_result(&result_json);
    let proof = prover.generate_proof(&commitment, 15).unwrap();

    // 1. Legitimate submission succeeds with explicitly trusted VK
    let valid_input = TaskProofVerificationInput {
        task_id,
        security_profile: SecurityProfile::ProtectedHybridPq,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: result_json.clone(),
        proof_bytes: proof.proof_data.clone(),
        supplied_public_inputs: proof.public_inputs.clone(),
        circuit_id: EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string(),
        verification_key_fingerprint: vk_fp.clone(),
        authorization_epoch: 1,
        expected_current_epoch: 1,
        claim: ExecutionIntegrityClaim::CommitmentConsistencyOnly,
    };
    assert!(verify_task_result_proof_against_context(&valid_input, Some(trusted_verifier)).is_ok());

    // 1b. Fails closed when no trusted verifier is provided
    assert!(verify_task_result_proof_against_context(&valid_input, None).is_err());

    // 2. Unrelated task substitution rejected
    let unrelated_task_input = TaskProofVerificationInput {
        task_id: other_task_id,
        security_profile: SecurityProfile::ProtectedHybridPq,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: result_json.clone(),
        proof_bytes: proof.proof_data.clone(),
        supplied_public_inputs: proof.public_inputs.clone(),
        circuit_id: EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string(),
        verification_key_fingerprint: vk_fp.clone(),
        authorization_epoch: 1,
        expected_current_epoch: 1,
        claim: ExecutionIntegrityClaim::CommitmentConsistencyOnly,
    };
    assert!(verify_task_result_proof_against_context(
        &unrelated_task_input,
        Some(trusted_verifier)
    )
    .is_err());

    // 3. Modified execution result with unchanged proof rejected
    let modified_result_input = TaskProofVerificationInput {
        task_id,
        security_profile: SecurityProfile::ProtectedHybridPq,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: serde_json::json!({"answer": 999}),
        proof_bytes: proof.proof_data.clone(),
        supplied_public_inputs: proof.public_inputs.clone(),
        circuit_id: EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string(),
        verification_key_fingerprint: vk_fp.clone(),
        authorization_epoch: 1,
        expected_current_epoch: 1,
        claim: ExecutionIntegrityClaim::CommitmentConsistencyOnly,
    };
    assert!(verify_task_result_proof_against_context(
        &modified_result_input,
        Some(trusted_verifier)
    )
    .is_err());

    // 4. Epoch replay rejected
    let wrong_epoch_input = TaskProofVerificationInput {
        task_id,
        security_profile: SecurityProfile::ProtectedHybridPq,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: result_json.clone(),
        proof_bytes: proof.proof_data.clone(),
        supplied_public_inputs: proof.public_inputs.clone(),
        circuit_id: EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string(),
        verification_key_fingerprint: vk_fp.clone(),
        authorization_epoch: 1,
        expected_current_epoch: 2,
        claim: ExecutionIntegrityClaim::CommitmentConsistencyOnly,
    };
    assert!(
        verify_task_result_proof_against_context(&wrong_epoch_input, Some(trusted_verifier))
            .is_err()
    );

    // 5. Legacy circuit selection under ProtectedHybridPq profile MUST be rejected (no downgrade)
    let legacy_prover = zk_prover::ZKProver::default();
    let legacy_trace = zk_prover::ExecutionTrace {
        module_hash: "other-module".to_string(),
        function_name: "compute".to_string(),
        inputs: canonical_json_bytes(&serde_json::json!({"x": 999})),
        outputs: vec![1],
        execution_time_ms: 10,
        gas_used: 100,
        timestamp: 1,
    };
    let unrelated_legacy_proof = legacy_prover.generate_proof(legacy_trace).unwrap();
    let legacy_downgrade = TaskProofVerificationInput {
        task_id,
        security_profile: SecurityProfile::ProtectedHybridPq,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: result_json,
        proof_bytes: unrelated_legacy_proof.proof_data,
        supplied_public_inputs: unrelated_legacy_proof.public_inputs,
        circuit_id: "default".to_string(),
        verification_key_fingerprint: vk_fp.clone(),
        authorization_epoch: 1,
        expected_current_epoch: 1,
        claim: ExecutionIntegrityClaim::CommitmentConsistencyOnly,
    };
    assert!(
        verify_task_result_proof_against_context(&legacy_downgrade, Some(trusted_verifier))
            .is_err()
    );

    // 6. Unsupported integrity claims rejected
    let unsupported_claim = TaskProofVerificationInput {
        task_id,
        security_profile: SecurityProfile::ProtectedHybridPq,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs,
        require_proof: true,
        submitted_result: serde_json::json!({"answer": 84}),
        proof_bytes: proof.proof_data,
        supplied_public_inputs: proof.public_inputs,
        circuit_id: EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string(),
        verification_key_fingerprint: vk_fp,
        authorization_epoch: 1,
        expected_current_epoch: 1,
        claim: ExecutionIntegrityClaim::FullWasmExecution,
    };
    assert!(
        verify_task_result_proof_against_context(&unsupported_claim, Some(trusted_verifier))
            .is_err()
    );
}

#[tokio::test]
async fn api_verify_proof_rejects_when_no_task_context_store_configured() {
    let state = AppState::new(None);
    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4B12);
    let prover = CommitmentConsistencyProver::new(pk, vk).unwrap();
    let ctx = build_api_task_context(
        Uuid::new_v4(),
        SecurityProfile::ProtectedHybridPq,
        "computation",
        None,
        &serde_json::json!({"k": "v"}),
        true,
        1,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
        &vk_fp,
    );
    let commitment = ctx.commit_with_json_result(&serde_json::json!({"ok": true}));
    let proof = prover.generate_proof(&commitment, 10).unwrap();

    let req = ProofVerificationRequest {
        task_id: ctx.task_id,
        proof_data: base64::engine::general_purpose::STANDARD.encode(&proof.proof_data),
        public_inputs: base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs),
        circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
    };

    let resp = state.verify_proof(req).await.unwrap();
    assert!(!resp.valid);
    assert!(resp.error_message.is_some());
}
