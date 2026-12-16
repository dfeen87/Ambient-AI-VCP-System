// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Canonical task commitments, authenticated worker execution receipts, and explicit
//! proof-soundness boundary declarations.

use crate::governance::{GovernanceError, Permission, TrustRegistry};
use crate::hybrid_auth::{
    CanonicalEncoder, HybridAuthError, HybridKeyPair, HybridSignatureBundle, SecurityProfile,
    DOMAIN_TASK_COMMITMENT_V1,
};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};

pub const DOMAIN_WORKER_RECEIPT_V1: &[u8] = b"AMBIENT-VCP-V4-WORKER-RECEIPT-V1";

/// Compute canonical SHA3-256 digest of arbitrary bytes.
pub fn sha3_256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha3_256::new();
    hasher.update(data);
    hasher.finalize().into()
}

pub fn hex_encode_32(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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

/// Authoritative task context established by the coordinator/API server at task
/// authorization time (BEFORE any worker executes or submits a result).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalTaskContext {
    pub task_id: String,
    pub security_profile: SecurityProfile,
    pub workload_digest: [u8; 32],
    pub input_digest: [u8; 32],
    pub execution_policy: String,
    pub authorization_epoch: u64,
    pub proof_system: String,
    pub circuit_id: String,
    pub verification_key_fingerprint: String,
}

impl CanonicalTaskContext {
    /// Canonical SHA3-256 digest over the pre-execution authorized task context.
    pub fn context_digest(&self) -> [u8; 32] {
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-TASK-CTX-V2");
        enc.push_str(&self.task_id);
        enc.push_str(match self.security_profile {
            SecurityProfile::LegacyClassical => "legacy_classical",
            SecurityProfile::ProtectedHybridPq => "protected_hybrid_pq",
        });
        enc.push_bytes(&self.workload_digest);
        enc.push_bytes(&self.input_digest);
        enc.push_str(&self.execution_policy);
        enc.push_u64(self.authorization_epoch);
        enc.push_str(&self.proof_system);
        enc.push_str(&self.circuit_id);
        enc.push_str(&self.verification_key_fingerprint);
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

/// Full canonical commitment covering task identity, security profile, workload/module digest,
/// input digest, execution policy, authorization epoch, result digest,
/// proof-system identifier, circuit identifier, and verification-key fingerprint.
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
        enc.push_str(match context.security_profile {
            SecurityProfile::LegacyClassical => "legacy_classical",
            SecurityProfile::ProtectedHybridPq => "protected_hybrid_pq",
        });
        enc.push_bytes(&context.workload_digest);
        enc.push_bytes(&context.input_digest);
        enc.push_str(&context.execution_policy);
        enc.push_u64(context.authorization_epoch);
        enc.push_bytes(&result_digest);
        enc.push_str(&context.proof_system);
        enc.push_str(&context.circuit_id);
        enc.push_str(&context.verification_key_fingerprint);
        let commitment_digest = enc.sha3_256();
        Self {
            context,
            result_digest,
            commitment_digest,
        }
    }

    pub fn commitment_hex(&self) -> String {
        hex_encode_32(&self.commitment_digest)
    }
}

/// Authenticated worker execution receipt binding worker identity, task identity,
/// input commitment, result commitment, and authorization epoch via hybrid PQ signature.
///
/// # Explicit Limitation (Phase 4B Gate F2/F3)
/// A [`WorkerExecutionReceipt`] establishes **authenticated worker attribution** only;
/// it does **NOT** constitute independent cryptographic proof of computational correctness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerExecutionReceipt {
    pub task_id: String,
    pub worker_node_id: String,
    pub input_digest: [u8; 32],
    pub result_digest: [u8; 32],
    pub authorization_epoch: u64,
    pub signature: HybridSignatureBundle,
}

impl WorkerExecutionReceipt {
    pub fn canonical_payload_for(
        task_id: &str,
        worker_node_id: &str,
        input_digest: &[u8; 32],
        result_digest: &[u8; 32],
        authorization_epoch: u64,
    ) -> Vec<u8> {
        let mut enc = CanonicalEncoder::new(DOMAIN_WORKER_RECEIPT_V1);
        enc.push_str(task_id);
        enc.push_str(worker_node_id);
        enc.push_bytes(input_digest);
        enc.push_bytes(result_digest);
        enc.push_u64(authorization_epoch);
        enc.finish()
    }

    pub fn canonical_payload(&self) -> Vec<u8> {
        Self::canonical_payload_for(
            &self.task_id,
            &self.worker_node_id,
            &self.input_digest,
            &self.result_digest,
            self.authorization_epoch,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        worker_key_id: impl Into<String>,
        task_id: impl Into<String>,
        worker_node_id: impl Into<String>,
        input_digest: [u8; 32],
        result_digest: [u8; 32],
        authorization_epoch: u64,
        nonce: impl Into<String>,
        expires_at: u64,
        worker_key_pair: &HybridKeyPair,
    ) -> Result<Self, HybridAuthError> {
        let task_id = task_id.into();
        let worker_node_id = worker_node_id.into();
        let payload = Self::canonical_payload_for(
            &task_id,
            &worker_node_id,
            &input_digest,
            &result_digest,
            authorization_epoch,
        );
        let signature = worker_key_pair.sign_protected(
            worker_key_id,
            authorization_epoch,
            nonce,
            expires_at,
            &payload,
        )?;
        Ok(Self {
            task_id,
            worker_node_id,
            input_digest,
            result_digest,
            authorization_epoch,
            signature,
        })
    }

    pub fn receipt_digest(&self) -> [u8; 32] {
        sha3_256_bytes(&self.canonical_payload())
    }

    /// Verify worker attribution against an active [`ExecutionWorker`](crate::AuthorityRole::ExecutionWorker)
    /// credential in `registry` and verify exact match with expected context and result digests.
    pub fn verify_against_context(
        &self,
        expected_context: &CanonicalTaskContext,
        expected_worker_node_id: &str,
        expected_result_digest: &[u8; 32],
        registry: &mut TrustRegistry,
        now_epoch_secs: u64,
    ) -> Result<(), GovernanceError> {
        if self.task_id != expected_context.task_id
            || self.worker_node_id != expected_worker_node_id
            || self.input_digest != expected_context.input_digest
            || self.result_digest != *expected_result_digest
            || self.authorization_epoch != expected_context.authorization_epoch
        {
            return Err(GovernanceError::Crypto(
                HybridAuthError::InvalidClassicalSignature,
            ));
        }

        let payload = self.canonical_payload();
        registry.verify_authorized_action(
            &self.signature,
            &payload,
            Permission::SubmitTaskResult,
            now_epoch_secs,
        )?;
        Ok(())
    }

    /// Verify worker attribution in read-only mode (checking replay guard without mutating it).
    /// Callers combining verification with a database transaction call this before `BEGIN`,
    /// claim `(authorization_epoch, signer_key_id, nonce)` atomically inside SQL, and then
    /// update `TrustRegistry::record_replay_nonce` after commit.
    pub fn verify_against_context_stateless(
        &self,
        expected_context: &CanonicalTaskContext,
        expected_worker_node_id: &str,
        expected_result_digest: &[u8; 32],
        registry: &TrustRegistry,
        now_epoch_secs: u64,
    ) -> Result<(), GovernanceError> {
        if self.task_id != expected_context.task_id
            || self.worker_node_id != expected_worker_node_id
            || self.input_digest != expected_context.input_digest
            || self.result_digest != *expected_result_digest
            || self.authorization_epoch != expected_context.authorization_epoch
        {
            return Err(GovernanceError::Crypto(
                HybridAuthError::InvalidClassicalSignature,
            ));
        }

        if registry.has_seen_replay(
            self.signature.epoch,
            &self.signature.signer_key_id,
            &self.signature.nonce,
        ) {
            return Err(GovernanceError::Crypto(HybridAuthError::ReplayDetected {
                epoch: self.signature.epoch,
                key_id: self.signature.signer_key_id.clone(),
                nonce: self.signature.nonce.clone(),
            }));
        }

        let payload = self.canonical_payload();
        registry.verify_authorized_action_stateless(
            &self.signature,
            &payload,
            Permission::SubmitTaskResult,
            now_epoch_secs,
        )?;
        Ok(())
    }
}

/// Explicit integrity claim requested by a verifier caller.
///
/// Phase 4B Gate F2 enforces strict honesty between:
/// - [`ExecutionIntegrityClaim::CommitmentConsistencyOnly`]: Experimental Groth16/BN254
///   demonstration checking algebraic consistency of the independently derived public
///   commitment digests `(workload_digest, input_digest, result_digest, commitment_digest)`.
///   Does **NOT** prove private witness knowledge, authentic execution, resource consumption,
///   or WASM correctness.
/// - [`ExecutionIntegrityClaim::AuthenticResourceConsumption`]: **UNSUPPORTED** (rejected).
/// - [`ExecutionIntegrityClaim::FullWasmExecution`]: **UNSUPPORTED** (rejected).
/// - [`ExecutionIntegrityClaim::PostQuantumProofSoundness`]: **UNSUPPORTED** (rejected).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionIntegrityClaim {
    CommitmentConsistencyOnly,
    AuthenticResourceConsumption,
    FullWasmExecution,
    PostQuantumProofSoundness,
}
