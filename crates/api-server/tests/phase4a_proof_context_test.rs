// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use api_server::models::ProofVerificationRequest;
use api_server::state::{
    build_api_task_context, verify_task_result_proof_against_context, AppState,
    TaskProofVerificationInput,
};
use base64::Engine;
use trust_governance::{canonical_json_bytes, ExecutionIntegrityClaim};
use uuid::Uuid;
use zk_prover::{ContextBoundProofProver, CONTEXT_BOUND_CIRCUIT_ID};

#[test]
fn api_context_bound_proof_verification_enforces_task_and_result_binding() {
    let task_id = Uuid::new_v4();
    let other_task_id = Uuid::new_v4();
    let task_type = "wasm_execution";
    let wasm_module = Some("base64wasmmodule==");
    let task_inputs = serde_json::json!({"x": 42, "mode": "eval"});
    let result_json = serde_json::json!({"answer": 84});

    let ctx = build_api_task_context(
        task_id,
        task_type,
        wasm_module,
        &task_inputs,
        true,
        1,
        CONTEXT_BOUND_CIRCUIT_ID,
    );
    let commitment = ctx.commit_with_json_result(&result_json);
    let prover = ContextBoundProofProver::default();
    let proof = prover.generate_proof(&commitment, 15, 300, 123).unwrap();

    // 1. Legitimate submission succeeds
    let valid_input = TaskProofVerificationInput {
        task_id,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: result_json.clone(),
        proof_bytes: proof.proof_data.clone(),
        supplied_public_inputs: proof.public_inputs.clone(),
        circuit_id: CONTEXT_BOUND_CIRCUIT_ID.to_string(),
        authorization_epoch: 1,
        claim: ExecutionIntegrityClaim::ContextCommittedProof,
    };
    assert!(verify_task_result_proof_against_context(&valid_input).is_ok());

    // 2. Unrelated task substitution rejected
    let unrelated_task_input = TaskProofVerificationInput {
        task_id: other_task_id,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: result_json.clone(),
        proof_bytes: proof.proof_data.clone(),
        supplied_public_inputs: proof.public_inputs.clone(),
        circuit_id: CONTEXT_BOUND_CIRCUIT_ID.to_string(),
        authorization_epoch: 1,
        claim: ExecutionIntegrityClaim::ContextCommittedProof,
    };
    assert!(verify_task_result_proof_against_context(&unrelated_task_input).is_err());

    // 3. Modified execution result with unchanged proof rejected
    let modified_result_input = TaskProofVerificationInput {
        task_id,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: serde_json::json!({"answer": 999}),
        proof_bytes: proof.proof_data.clone(),
        supplied_public_inputs: proof.public_inputs.clone(),
        circuit_id: CONTEXT_BOUND_CIRCUIT_ID.to_string(),
        authorization_epoch: 1,
        claim: ExecutionIntegrityClaim::ContextCommittedProof,
    };
    assert!(verify_task_result_proof_against_context(&modified_result_input).is_err());

    // 4. Epoch replay rejected
    let wrong_epoch_input = TaskProofVerificationInput {
        task_id,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: result_json.clone(),
        proof_bytes: proof.proof_data.clone(),
        supplied_public_inputs: proof.public_inputs.clone(),
        circuit_id: CONTEXT_BOUND_CIRCUIT_ID.to_string(),
        authorization_epoch: 2,
        claim: ExecutionIntegrityClaim::ContextCommittedProof,
    };
    assert!(verify_task_result_proof_against_context(&wrong_epoch_input).is_err());

    // 5. Legacy circuit with mismatched task inputs rejected (cannot substitute unrelated task's proof)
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
    let legacy_substitution = TaskProofVerificationInput {
        task_id,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs: task_inputs.clone(),
        require_proof: true,
        submitted_result: result_json,
        proof_bytes: unrelated_legacy_proof.proof_data,
        supplied_public_inputs: unrelated_legacy_proof.public_inputs,
        circuit_id: "default".to_string(),
        authorization_epoch: 1,
        claim: ExecutionIntegrityClaim::ContextCommittedProof,
    };
    assert!(verify_task_result_proof_against_context(&legacy_substitution).is_err());

    // 6. Unsupported integrity claims rejected
    let unsupported_claim = TaskProofVerificationInput {
        task_id,
        task_type: task_type.to_string(),
        wasm_module: wasm_module.map(str::to_string),
        task_inputs,
        require_proof: true,
        submitted_result: serde_json::json!({"answer": 84}),
        proof_bytes: proof.proof_data,
        supplied_public_inputs: proof.public_inputs,
        circuit_id: CONTEXT_BOUND_CIRCUIT_ID.to_string(),
        authorization_epoch: 1,
        claim: ExecutionIntegrityClaim::FullWasmExecution,
    };
    assert!(verify_task_result_proof_against_context(&unsupported_claim).is_err());
}

#[tokio::test]
async fn api_verify_proof_rejects_when_no_task_context_store_configured() {
    let state = AppState::new(None);
    let prover = ContextBoundProofProver::default();
    let ctx = build_api_task_context(
        Uuid::new_v4(),
        "computation",
        None,
        &serde_json::json!({"k": "v"}),
        true,
        1,
        CONTEXT_BOUND_CIRCUIT_ID,
    );
    let commitment = ctx.commit_with_json_result(&serde_json::json!({"ok": true}));
    let proof = prover.generate_proof(&commitment, 10, 100, 1).unwrap();

    let req = ProofVerificationRequest {
        task_id: ctx.task_id,
        proof_data: base64::engine::general_purpose::STANDARD.encode(&proof.proof_data),
        public_inputs: base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs),
        circuit_id: Some(CONTEXT_BOUND_CIRCUIT_ID.to_string()),
    };

    let resp = state.verify_proof(req).await.unwrap();
    assert!(!resp.valid);
    assert!(resp.error_message.is_some());
}
