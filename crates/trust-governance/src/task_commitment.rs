// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Canonical task commitments and explicit proof-soundness boundary declarations.

use crate::hybrid_auth::{CanonicalEncoder, DOMAIN_TASK_COMMITMENT_V1};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};

/// Compute canonical SHA3-256 digest of arbitrary bytes.
pub fn sha3_256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha3_256::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// Produce canonical JSON bytes with recursively sorted object keys.
pub fn canonical_json_bytes(value: &serde_json::Value) -> Vec<u8> {
    let canonical = canonicalize_json(value);
    serde_json::to_vec(&canonical).expect("canonical JSON serialization must succeed")
}

/// Compute canonical SHA3-256 digest of a `serde_json::Value` by canonicalizing object keys recursively.
pub fn canonical_json_digest(value: &serde_json::Value) -> [u8; 32] {
    sha3_256_bytes(&canonical_json_bytes(value))
}

fn canonicalize_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                out.insert(k.clone(), canonicalize_json(&map[k]));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(canonicalize_json).collect())
        }
        other => other.clone(),
    }
}

/// Independent task authorization context established by the coordinator/API server
/// BEFORE a worker executes or submits a proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalTaskContext {
    pub task_id: String,
    pub workload_digest: [u8; 32],
    pub input_digest: [u8; 32],
    pub execution_policy: String,
    pub authorization_epoch: u64,
    pub proof_system: String,
    pub circuit_id: String,
}

impl CanonicalTaskContext {
    /// Canonical SHA3-256 digest over the pre-execution authorized task context.
    pub fn context_digest(&self) -> [u8; 32] {
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-TASK-CTX-V1");
        enc.push_str(&self.task_id);
        enc.push_bytes(&self.workload_digest);
        enc.push_bytes(&self.input_digest);
        enc.push_str(&self.execution_policy);
        enc.push_u64(self.authorization_epoch);
        enc.push_str(&self.proof_system);
        enc.push_str(&self.circuit_id);
        enc.sha3_256()
    }

    /// Bind an execution result digest to this authorized context, producing a
    /// [`CanonicalTaskCommitment`].
    pub fn commit_with_result(&self, result_bytes: &[u8]) -> CanonicalTaskCommitment {
        let result_digest = sha3_256_bytes(result_bytes);
        CanonicalTaskCommitment::new(self.clone(), result_digest)
    }

    pub fn commit_with_json_result(&self, result: &serde_json::Value) -> CanonicalTaskCommitment {
        let result_digest = canonical_json_digest(result);
        CanonicalTaskCommitment::new(self.clone(), result_digest)
    }
}

/// Full canonical commitment covering task identity, workload/module digest,
/// input digest, execution policy, authorization epoch, result digest,
/// proof-system identifier, and circuit identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalTaskCommitment {
    pub context: CanonicalTaskContext,
    pub result_digest: [u8; 32],
    pub commitment_digest: [u8; 32],
}

impl CanonicalTaskCommitment {
    pub fn new(context: CanonicalTaskContext, result_digest: [u8; 32]) -> Self {
        let mut enc = CanonicalEncoder::new(DOMAIN_TASK_COMMITMENT_V1);
        enc.push_str(&context.task_id);
        enc.push_bytes(&context.workload_digest);
        enc.push_bytes(&context.input_digest);
        enc.push_str(&context.execution_policy);
        enc.push_u64(context.authorization_epoch);
        enc.push_bytes(&result_digest);
        enc.push_str(&context.proof_system);
        enc.push_str(&context.circuit_id);
        let commitment_digest = enc.sha3_256();
        Self {
            context,
            result_digest,
            commitment_digest,
        }
    }

    pub fn commitment_hex(&self) -> String {
        self.commitment_digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// Explicit integrity claim requested by a verifier caller.
///
/// Phase 4A distinguishes:
/// - [`ExecutionIntegrityClaim::ContextCommittedProof`]: Groth16/BN254 proof binds to the
///   independently derived `(module_hash, input_hash, output_hash, context_commitment)` public inputs.
/// - [`ExecutionIntegrityClaim::FullWasmExecution`]: Requests cryptographic proof that a WASM
///   VM executed every instruction deterministically. **UNSUPPORTED** by the current Groth16 circuit
///   and must be rejected rather than silently accepted via metadata binding alone.
/// - [`ExecutionIntegrityClaim::PostQuantumProofSoundness`]: Requests post-quantum ZK soundness.
///   **UNSUPPORTED** by Groth16/BN254 (classical ECDLP/pairing assumption) and must be rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionIntegrityClaim {
    ContextCommittedProof,
    FullWasmExecution,
    PostQuantumProofSoundness,
}
