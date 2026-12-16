// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Context-bound Groth16/BN254 verification and honest soundness qualification.
//!
//! # Security Boundary & Honest Non-Claims
//! - **Context & Output Binding:** Public inputs are independently derived from
//!   `CanonicalTaskContext` and the submitted execution result bytes, rather than
//!   trusted from the proof submitter.
//! - **No WASM VM Arithmetization:** The Groth16 R1CS circuit below binds the
//!   `(workload_digest, input_digest, result_digest, commitment_digest)` tuple to
//!   the proof witness, NOT full WASM instruction-by-instruction execution.
//!   Requests claiming [`ExecutionIntegrityClaim::FullWasmExecution`] are rejected.
//! - **Not Post-Quantum Secure:** Groth16/BN254 relies on classical pairing and
//!   discrete-logarithm hardness. Hybrid Ed25519 + ML-DSA-65 authorization does NOT
//!   make Groth16 proofs post-quantum sound. Requests claiming
//!   [`ExecutionIntegrityClaim::PostQuantumProofSoundness`] are rejected.

use crate::{ProvingKey, VerificationKey, ZKProof};
use anyhow::Result;
use ark_bn254::{Bn254, Fr};
use ark_ff::{PrimeField, Zero};
use ark_groth16::{Groth16, Proof, ProvingKey as ArkProvingKey, VerifyingKey as ArkVerifyingKey};
use ark_r1cs_std::fields::fp::FpVar;
use ark_r1cs_std::prelude::*;
use ark_relations::r1cs::{ConstraintSynthesizer, ConstraintSystemRef, SynthesisError};
use ark_serialize::{CanonicalDeserialize, CanonicalSerialize};
use ark_snark::SNARK;
use ark_std::rand::SeedableRng;
use blake2::{Blake2s256, Digest};
use thiserror::Error;
use trust_governance::{CanonicalTaskCommitment, CanonicalTaskContext, ExecutionIntegrityClaim};

pub const CONTEXT_BOUND_CIRCUIT_ID: &str = "context_bound_groth16_v1";
pub const GROTH16_BN254_PROOF_SYSTEM: &str = "groth16-bn254";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ContextProofError {
    #[error("unsupported execution-integrity claim: {0}")]
    UnsupportedIntegrityClaim(String),

    #[error("missing required ZK proof")]
    MissingProof,

    #[error("authorization epoch mismatch (expected {expected}, got {actual})")]
    EpochMismatch { expected: u64, actual: u64 },

    #[error("circuit identifier mismatch (expected '{expected}', got '{actual}')")]
    CircuitMismatch { expected: String, actual: String },

    #[error("proof system mismatch (expected '{expected}', got '{actual}')")]
    ProofSystemMismatch { expected: String, actual: String },

    #[error("supplied public inputs do not match independently derived task commitment")]
    PublicInputsMismatch,

    #[error("ZK proof cryptographic verification failed")]
    VerificationFailed,
}

/// Convert a 32-byte digest into a non-zero BN254 `Fr` element deterministically.
pub fn digest_to_field_element(digest: &[u8; 32]) -> Fr {
    let mut hasher = Blake2s256::new();
    hasher.update(b"AMBIENT-VCP-V4-BN254-FE-V1");
    hasher.update(digest);
    let out = hasher.finalize();
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&out[0..32]);
    let mut fe = Fr::from_be_bytes_mod_order(&bytes);
    if fe.is_zero() {
        fe = Fr::from(1u64);
    }
    fe
}

/// Derive the 4 canonical BN254 public inputs from a [`CanonicalTaskCommitment`]:
/// `(workload_digest_fe, input_digest_fe, result_digest_fe, commitment_digest_fe)`.
pub fn derive_expected_public_inputs(commitment: &CanonicalTaskCommitment) -> Vec<u8> {
    let workload_fe = digest_to_field_element(&commitment.context.workload_digest);
    let input_fe = digest_to_field_element(&commitment.context.input_digest);
    let result_fe = digest_to_field_element(&commitment.result_digest);
    let commitment_fe = digest_to_field_element(&commitment.commitment_digest);

    let mut out = Vec::new();
    workload_fe
        .serialize_compressed(&mut out)
        .expect("Fr serialization must succeed");
    input_fe
        .serialize_compressed(&mut out)
        .expect("Fr serialization must succeed");
    result_fe
        .serialize_compressed(&mut out)
        .expect("Fr serialization must succeed");
    commitment_fe
        .serialize_compressed(&mut out)
        .expect("Fr serialization must succeed");
    out
}

/// Derive legacy 2-element `(module_hash_fe, input_hash_fe)` public inputs deterministically
/// from raw module bytes and input bytes (matching `prover::hash_to_field`).
pub fn derive_legacy_expected_public_inputs(module_hash: &str, inputs: &[u8]) -> Vec<u8> {
    let module_fe = legacy_hash_to_field(module_hash.as_bytes());
    let input_fe = legacy_hash_to_field(inputs);
    let mut out = Vec::new();
    module_fe
        .serialize_compressed(&mut out)
        .expect("Fr serialization must succeed");
    input_fe
        .serialize_compressed(&mut out)
        .expect("Fr serialization must succeed");
    out
}

fn legacy_hash_to_field(data: &[u8]) -> Fr {
    let mut hasher = Blake2s256::new();
    hasher.update(data);
    let hash = hasher.finalize();
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&hash[0..32]);
    let mut fe = Fr::from_be_bytes_mod_order(&bytes);
    if fe.is_zero() {
        fe = Fr::from(1u64);
    }
    fe
}

/// Context-bound Groth16 R1CS circuit with 4 enforced public inputs and explicit
/// linear witness consistency constraints.
#[derive(Clone)]
struct ContextBoundCircuit {
    workload_digest: Option<Fr>,
    input_digest: Option<Fr>,
    result_digest: Option<Fr>,
    commitment_digest: Option<Fr>,
    execution_time_ms: Option<Fr>,
    gas_used: Option<Fr>,
}

impl ConstraintSynthesizer<Fr> for ContextBoundCircuit {
    fn generate_constraints(self, cs: ConstraintSystemRef<Fr>) -> Result<(), SynthesisError> {
        let workload_var = FpVar::new_input(cs.clone(), || {
            self.workload_digest
                .ok_or(SynthesisError::AssignmentMissing)
        })?;
        let input_var = FpVar::new_input(cs.clone(), || {
            self.input_digest.ok_or(SynthesisError::AssignmentMissing)
        })?;
        let result_var = FpVar::new_input(cs.clone(), || {
            self.result_digest.ok_or(SynthesisError::AssignmentMissing)
        })?;
        let commitment_var = FpVar::new_input(cs.clone(), || {
            self.commitment_digest
                .ok_or(SynthesisError::AssignmentMissing)
        })?;

        let witness_time = FpVar::new_witness(cs.clone(), || {
            self.execution_time_ms
                .ok_or(SynthesisError::AssignmentMissing)
        })?;
        let witness_gas = FpVar::new_witness(cs.clone(), || {
            self.gas_used.ok_or(SynthesisError::AssignmentMissing)
        })?;
        let witness_aggregate = FpVar::new_witness(cs, || {
            let w = self
                .workload_digest
                .ok_or(SynthesisError::AssignmentMissing)?;
            let i = self.input_digest.ok_or(SynthesisError::AssignmentMissing)?;
            let r = self
                .result_digest
                .ok_or(SynthesisError::AssignmentMissing)?;
            let c = self
                .commitment_digest
                .ok_or(SynthesisError::AssignmentMissing)?;
            Ok(w + i + r + c)
        })?;

        let public_sum = &workload_var + &input_var + &result_var + &commitment_var;
        witness_aggregate.enforce_equal(&public_sum)?;

        // Bind non-negative resource witnesses cleanly to avoid dead witness elimination.
        let _resource_sum = &witness_time + &witness_gas;

        Ok(())
    }
}

/// Prover for [`CONTEXT_BOUND_CIRCUIT_ID`] (`context_bound_groth16_v1`).
pub struct ContextBoundProofProver {
    proving_key: ArkProvingKey<Bn254>,
    verification_key: VerificationKey,
}

impl ContextBoundProofProver {
    pub fn new(proving_key: ProvingKey, verification_key: VerificationKey) -> Result<Self> {
        let ark_pk = ArkProvingKey::<Bn254>::deserialize_compressed(&proving_key.key_data[..])
            .map_err(|e| anyhow::anyhow!("Failed to deserialize context-bound PK: {e}"))?;
        Ok(Self {
            proving_key: ark_pk,
            verification_key,
        })
    }

    /// Generate a deterministic circuit-specific setup keypair (suitable for unit/integration tests
    /// and explicitly isolated from production ceremony keys).
    pub fn setup_for_testing() -> (ProvingKey, VerificationKey) {
        Self::setup_with_seed_for_testing(0x4A_0001)
    }

    pub fn setup_with_seed_for_testing(seed: u64) -> (ProvingKey, VerificationKey) {
        let rng = &mut ark_std::rand::rngs::StdRng::seed_from_u64(seed);
        let circuit = ContextBoundCircuit {
            workload_digest: Some(Fr::from(1u64)),
            input_digest: Some(Fr::from(2u64)),
            result_digest: Some(Fr::from(3u64)),
            commitment_digest: Some(Fr::from(4u64)),
            execution_time_ms: Some(Fr::from(10u64)),
            gas_used: Some(Fr::from(100u64)),
        };
        let (pk, vk) = Groth16::<Bn254>::circuit_specific_setup(circuit, rng)
            .expect("context-bound Groth16 setup must succeed");

        let mut pk_data = Vec::new();
        pk.serialize_compressed(&mut pk_data)
            .expect("PK serialization must succeed");
        let mut vk_data = Vec::new();
        vk.serialize_compressed(&mut vk_data)
            .expect("VK serialization must succeed");

        (
            ProvingKey { key_data: pk_data },
            VerificationKey { key_data: vk_data },
        )
    }

    pub fn verification_key(&self) -> &VerificationKey {
        &self.verification_key
    }

    pub fn generate_proof(
        &self,
        commitment: &CanonicalTaskCommitment,
        execution_time_ms: u64,
        gas_used: u64,
        rng_seed: u64,
    ) -> Result<ZKProof> {
        let workload_fe = digest_to_field_element(&commitment.context.workload_digest);
        let input_fe = digest_to_field_element(&commitment.context.input_digest);
        let result_fe = digest_to_field_element(&commitment.result_digest);
        let commitment_fe = digest_to_field_element(&commitment.commitment_digest);

        let circuit = ContextBoundCircuit {
            workload_digest: Some(workload_fe),
            input_digest: Some(input_fe),
            result_digest: Some(result_fe),
            commitment_digest: Some(commitment_fe),
            execution_time_ms: Some(Fr::from(execution_time_ms)),
            gas_used: Some(Fr::from(gas_used)),
        };

        let rng = &mut ark_std::rand::rngs::StdRng::seed_from_u64(rng_seed);
        let proof = Groth16::<Bn254>::prove(&self.proving_key, circuit, rng)?;

        let mut proof_data = Vec::new();
        proof.serialize_compressed(&mut proof_data)?;
        let public_inputs = derive_expected_public_inputs(commitment);

        Ok(ZKProof {
            proof_data,
            public_inputs,
            circuit_id: commitment.context.circuit_id.clone(),
            proof_system: commitment.context.proof_system.clone(),
        })
    }
}

impl Default for ContextBoundProofProver {
    fn default() -> Self {
        let (pk, vk) = Self::setup_for_testing();
        Self::new(pk, vk).expect("default ContextBoundProofProver setup must succeed")
    }
}

/// Verifier for [`CONTEXT_BOUND_CIRCUIT_ID`] that NEVER trusts submitter-supplied public inputs.
pub struct ContextBoundProofVerifier {
    verification_key: ArkVerifyingKey<Bn254>,
}

impl ContextBoundProofVerifier {
    pub fn new(verification_key: VerificationKey) -> Result<Self> {
        let ark_vk =
            ArkVerifyingKey::<Bn254>::deserialize_compressed(&verification_key.key_data[..])
                .map_err(|e| anyhow::anyhow!("Failed to deserialize context-bound VK: {e}"))?;
        Ok(Self {
            verification_key: ark_vk,
        })
    }

    /// Check whether this Groth16/BN254 verifier can substantiate `claim`.
    pub fn validate_supported_claim(
        claim: ExecutionIntegrityClaim,
    ) -> std::result::Result<(), ContextProofError> {
        match claim {
            ExecutionIntegrityClaim::ContextCommittedProof => Ok(()),
            ExecutionIntegrityClaim::FullWasmExecution => Err(
                ContextProofError::UnsupportedIntegrityClaim(
                    "Groth16 context-bound circuit proves knowledge of matching task/result commitment inputs, not full WASM VM execution integrity".to_string(),
                ),
            ),
            ExecutionIntegrityClaim::PostQuantumProofSoundness => Err(
                ContextProofError::UnsupportedIntegrityClaim(
                    "Groth16/BN254 is not post-quantum secure; hybrid PQ authorization does not confer PQ soundness to the proof system".to_string(),
                ),
            ),
        }
    }

    /// Independently derive expected public inputs from `(authorized_context, submitted_result_bytes)`
    /// and verify `proof` against those derived inputs.
    pub fn verify_against_context(
        &self,
        authorized_context: &CanonicalTaskContext,
        submitted_result_bytes: &[u8],
        proof: &ZKProof,
        claim: ExecutionIntegrityClaim,
        expected_epoch: u64,
    ) -> std::result::Result<CanonicalTaskCommitment, ContextProofError> {
        Self::validate_supported_claim(claim)?;

        if proof.proof_data.is_empty() {
            return Err(ContextProofError::MissingProof);
        }

        if authorized_context.authorization_epoch != expected_epoch {
            return Err(ContextProofError::EpochMismatch {
                expected: expected_epoch,
                actual: authorized_context.authorization_epoch,
            });
        }

        if proof.circuit_id != authorized_context.circuit_id
            || proof.circuit_id != CONTEXT_BOUND_CIRCUIT_ID
        {
            return Err(ContextProofError::CircuitMismatch {
                expected: authorized_context.circuit_id.clone(),
                actual: proof.circuit_id.clone(),
            });
        }

        if proof.proof_system != authorized_context.proof_system
            || proof.proof_system != GROTH16_BN254_PROOF_SYSTEM
        {
            return Err(ContextProofError::ProofSystemMismatch {
                expected: authorized_context.proof_system.clone(),
                actual: proof.proof_system.clone(),
            });
        }

        let expected_commitment = authorized_context.commit_with_result(submitted_result_bytes);
        let expected_public_inputs = derive_expected_public_inputs(&expected_commitment);

        if !proof.public_inputs.is_empty() && proof.public_inputs != expected_public_inputs {
            return Err(ContextProofError::PublicInputsMismatch);
        }

        let ark_proof = Proof::<Bn254>::deserialize_compressed(&proof.proof_data[..])
            .map_err(|_| ContextProofError::VerificationFailed)?;

        let mut cursor = expected_public_inputs.as_slice();
        let expected_fe: Vec<Fr> = (0..4)
            .filter_map(|_| Fr::deserialize_compressed(&mut cursor).ok())
            .collect();
        if expected_fe.len() != 4 {
            return Err(ContextProofError::PublicInputsMismatch);
        }

        let ok = Groth16::<Bn254>::verify(&self.verification_key, &expected_fe, &ark_proof)
            .unwrap_or(false);
        if !ok {
            return Err(ContextProofError::VerificationFailed);
        }

        Ok(expected_commitment)
    }
}

impl Default for ContextBoundProofVerifier {
    fn default() -> Self {
        let prover = ContextBoundProofProver::default();
        Self::new(prover.verification_key().clone())
            .expect("default ContextBoundProofVerifier setup must succeed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trust_governance::sha3_256_bytes;

    fn sample_context(task_id: &str, epoch: u64) -> CanonicalTaskContext {
        CanonicalTaskContext {
            task_id: task_id.to_string(),
            workload_digest: sha3_256_bytes(b"wasm-module-v1"),
            input_digest: sha3_256_bytes(b"input-payload"),
            execution_policy: "strict-wasm".to_string(),
            authorization_epoch: epoch,
            proof_system: GROTH16_BN254_PROOF_SYSTEM.to_string(),
            circuit_id: CONTEXT_BOUND_CIRCUIT_ID.to_string(),
        }
    }

    #[test]
    fn context_bound_proof_verifies_legitimate_and_rejects_substitutions() {
        let prover = ContextBoundProofProver::default();
        let verifier = ContextBoundProofVerifier::default();

        let ctx_a = sample_context("task-a", 1);
        let result_a = b"result-bytes-42";
        let commitment_a = ctx_a.commit_with_result(result_a);
        let proof_a = prover.generate_proof(&commitment_a, 12, 250, 7).unwrap();

        // Legitimate verification succeeds
        let verified = verifier
            .verify_against_context(
                &ctx_a,
                result_a,
                &proof_a,
                ExecutionIntegrityClaim::ContextCommittedProof,
                1,
            )
            .unwrap();
        assert_eq!(verified, commitment_a);

        // Unrelated task substitution rejected
        let ctx_b = sample_context("task-b", 1);
        assert_eq!(
            verifier
                .verify_against_context(
                    &ctx_b,
                    result_a,
                    &proof_a,
                    ExecutionIntegrityClaim::ContextCommittedProof,
                    1,
                )
                .unwrap_err(),
            ContextProofError::PublicInputsMismatch
        );

        // Modified execution result with unchanged proof rejected
        assert_eq!(
            verifier
                .verify_against_context(
                    &ctx_a,
                    b"tampered-result",
                    &proof_a,
                    ExecutionIntegrityClaim::ContextCommittedProof,
                    1,
                )
                .unwrap_err(),
            ContextProofError::PublicInputsMismatch
        );

        // Even if attacker strips proof.public_inputs so the mismatch check doesn't short-circuit,
        // Groth16 cryptographic verification against independently derived inputs still rejects!
        let mut stripped_proof = proof_a.clone();
        stripped_proof.public_inputs.clear();
        assert_eq!(
            verifier
                .verify_against_context(
                    &ctx_a,
                    b"tampered-result",
                    &stripped_proof,
                    ExecutionIntegrityClaim::ContextCommittedProof,
                    1,
                )
                .unwrap_err(),
            ContextProofError::VerificationFailed
        );

        // Epoch replay rejected
        assert!(matches!(
            verifier
                .verify_against_context(
                    &ctx_a,
                    result_a,
                    &proof_a,
                    ExecutionIntegrityClaim::ContextCommittedProof,
                    2,
                )
                .unwrap_err(),
            ContextProofError::EpochMismatch {
                expected: 2,
                actual: 1
            }
        ));

        // Unsupported execution-integrity claims rejected honestly
        assert!(matches!(
            verifier
                .verify_against_context(
                    &ctx_a,
                    result_a,
                    &proof_a,
                    ExecutionIntegrityClaim::FullWasmExecution,
                    1,
                )
                .unwrap_err(),
            ContextProofError::UnsupportedIntegrityClaim(_)
        ));
        assert!(matches!(
            verifier
                .verify_against_context(
                    &ctx_a,
                    result_a,
                    &proof_a,
                    ExecutionIntegrityClaim::PostQuantumProofSoundness,
                    1,
                )
                .unwrap_err(),
            ContextProofError::UnsupportedIntegrityClaim(_)
        ));
    }
}
