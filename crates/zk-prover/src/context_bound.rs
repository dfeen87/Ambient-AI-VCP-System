// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Experimental commitment-consistency Groth16/BN254 verification and strict
//! proof-system qualification (Phase 4B Gate F2).
//!
//! # Security Boundary & Explicit Non-Claims
//! - **Commitment Consistency Only:** [`CommitmentConsistencyCircuit`] checks an algebraic
//!   relation over public inputs derived independently from `CanonicalTaskContext` and the
//!   submitted execution result bytes. Because the checked relation depends only on public
//!   inputs, it can be satisfied using public information alone and does **NOT** establish
//!   meaningful private witness knowledge, authentic execution, resource consumption, or
//!   correct WASM execution.
//! - **No Production Default Keys:** Deterministic test setup is isolated under
//!   [`test_fixtures`] and is **never** instantiated via `Default` in production verifiers.
//!   Verifiers fail closed unless an explicitly trusted verification key matching
//!   `CanonicalTaskContext::verification_key_fingerprint` is configured.
//! - **Not Post-Quantum Secure:** Groth16/BN254 relies on classical pairing and
//!   discrete-logarithm hardness. Hybrid Ed25519 + ML-DSA-65 authorization does NOT
//!   confer post-quantum soundness to Groth16 proofs.

use crate::{ProvingKey, VerificationKey, ZKProof};
use anyhow::Result;
use ark_bn254::{Bn254, Fr};
use ark_ff::{PrimeField, Zero};
use ark_groth16::{Groth16, Proof, ProvingKey as ArkProvingKey, VerifyingKey as ArkVerifyingKey};
use ark_r1cs_std::fields::fp::FpVar;
use ark_r1cs_std::prelude::*;
use ark_relations::gr1cs::{ConstraintSynthesizer, ConstraintSystemRef, SynthesisError};
use ark_serialize::{CanonicalDeserialize, CanonicalSerialize};
use ark_snark::SNARK;
use ark_std::rand::SeedableRng;
use blake2::{Blake2s256, Digest};
use std::collections::HashMap;
use thiserror::Error;
use trust_governance::{
    CanonicalTaskCommitment, CanonicalTaskContext, ExecutionIntegrityClaim, SecurityProfile,
};

pub const EXPERIMENTAL_COMMITMENT_CIRCUIT_ID: &str =
    "experimental_commitment_consistency_groth16_v1";
pub const CONTEXT_BOUND_CIRCUIT_ID: &str = EXPERIMENTAL_COMMITMENT_CIRCUIT_ID;
pub const GROTH16_BN254_PROOF_SYSTEM: &str = "groth16-bn254";

/// Returns `true` if `circuit_id` is an accepted Phase 4B experimental commitment-consistency circuit.
/// Legacy `"default"` / `"execution_trace"` circuits are explicitly rejected for protected tasks.
pub fn is_supported_commitment_circuit(circuit_id: &str) -> bool {
    circuit_id == EXPERIMENTAL_COMMITMENT_CIRCUIT_ID || circuit_id == "context_bound_groth16_v1"
}

/// Canonical SHA3-256 hex fingerprint of a [`VerificationKey`].
pub fn verification_key_fingerprint_hex(vk: &VerificationKey) -> String {
    let mut hasher = sha3::Sha3_256::new();
    hasher.update(b"AMBIENT-VCP-V4-VK-FP-V1");
    hasher.update(&vk.key_data);
    let digest: [u8; 32] = hasher.finalize().into();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ContextProofError {
    #[error("unsupported execution-integrity claim: {0}")]
    UnsupportedIntegrityClaim(String),

    #[error("protected task requires ProtectedHybridPq security profile")]
    UnsupportedSecurityProfile,

    #[error("missing required ZK proof")]
    MissingProof,

    #[error("no trusted verification key configured for circuit '{circuit_id}' (fingerprint '{fingerprint}') — failing closed")]
    MissingTrustedVerificationKey {
        circuit_id: String,
        fingerprint: String,
    },

    #[error(
        "verification key fingerprint mismatch (expected '{expected}', configured '{actual}')"
    )]
    VerificationKeyFingerprintMismatch { expected: String, actual: String },

    #[error("authorization epoch mismatch (expected {expected}, got {actual})")]
    EpochMismatch { expected: u64, actual: u64 },

    #[error("circuit identifier mismatch or legacy circuit rejected (expected '{expected}', got '{actual}')")]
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

/// Experimental commitment-consistency Groth16 R1CS circuit.
///
/// Checks only algebraic consistency across the 4 public commitment field elements.
/// Does NOT establish private witness knowledge, authentic execution, resource usage,
/// or correct WASM execution.
#[derive(Clone)]
struct CommitmentConsistencyCircuit {
    workload_digest: Option<Fr>,
    input_digest: Option<Fr>,
    result_digest: Option<Fr>,
    commitment_digest: Option<Fr>,
}

impl ConstraintSynthesizer<Fr> for CommitmentConsistencyCircuit {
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

        let public_sum_check = FpVar::new_witness(cs, || {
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
        public_sum_check.enforce_equal(&public_sum)?;
        Ok(())
    }
}

/// Prover for the experimental commitment-consistency Groth16 demonstration circuit.
///
/// Requires explicit key material via [`CommitmentConsistencyProver::new`]; no insecure
/// default ceremony setup is implemented.
pub struct CommitmentConsistencyProver {
    proving_key: ArkProvingKey<Bn254>,
    verification_key: VerificationKey,
    vk_fingerprint: String,
}

impl CommitmentConsistencyProver {
    pub fn new(proving_key: ProvingKey, verification_key: VerificationKey) -> Result<Self> {
        let ark_pk = ArkProvingKey::<Bn254>::deserialize_compressed(&proving_key.key_data[..])
            .map_err(|e| anyhow::anyhow!("Failed to deserialize commitment-consistency PK: {e}"))?;
        let vk_fingerprint = verification_key_fingerprint_hex(&verification_key);
        Ok(Self {
            proving_key: ark_pk,
            verification_key,
            vk_fingerprint,
        })
    }

    pub fn verification_key(&self) -> &VerificationKey {
        &self.verification_key
    }

    pub fn vk_fingerprint(&self) -> &str {
        &self.vk_fingerprint
    }

    pub fn generate_proof(
        &self,
        commitment: &CanonicalTaskCommitment,
        rng_seed: u64,
    ) -> Result<ZKProof> {
        let workload_fe = digest_to_field_element(&commitment.context.workload_digest);
        let input_fe = digest_to_field_element(&commitment.context.input_digest);
        let result_fe = digest_to_field_element(&commitment.result_digest);
        let commitment_fe = digest_to_field_element(&commitment.commitment_digest);

        let circuit = CommitmentConsistencyCircuit {
            workload_digest: Some(workload_fe),
            input_digest: Some(input_fe),
            result_digest: Some(result_fe),
            commitment_digest: Some(commitment_fe),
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

/// Verifier for experimental commitment-consistency proofs.
///
/// Always requires an explicitly trusted [`VerificationKey`] via
/// [`CommitmentConsistencyVerifier::from_trusted_vk`] and checks that its SHA3-256
/// fingerprint matches `CanonicalTaskContext::verification_key_fingerprint`.
#[derive(Clone)]
pub struct CommitmentConsistencyVerifier {
    verification_key: ArkVerifyingKey<Bn254>,
    vk_fingerprint: String,
}

impl CommitmentConsistencyVerifier {
    pub fn from_trusted_vk(verification_key: &VerificationKey) -> Result<Self> {
        let ark_vk =
            ArkVerifyingKey::<Bn254>::deserialize_compressed(&verification_key.key_data[..])
                .map_err(|e| {
                    anyhow::anyhow!("Failed to deserialize trusted commitment-consistency VK: {e}")
                })?;
        let vk_fingerprint = verification_key_fingerprint_hex(verification_key);
        Ok(Self {
            verification_key: ark_vk,
            vk_fingerprint,
        })
    }

    pub fn vk_fingerprint(&self) -> &str {
        &self.vk_fingerprint
    }

    /// Check whether this verifier can substantiate `claim`.
    pub fn validate_supported_claim(
        claim: ExecutionIntegrityClaim,
    ) -> std::result::Result<(), ContextProofError> {
        match claim {
            ExecutionIntegrityClaim::CommitmentConsistencyOnly => Ok(()),
            ExecutionIntegrityClaim::AuthenticResourceConsumption => Err(
                ContextProofError::UnsupportedIntegrityClaim(
                    "Experimental commitment-consistency circuit does not prove private witness knowledge or authentic resource consumption".to_string(),
                ),
            ),
            ExecutionIntegrityClaim::FullWasmExecution => Err(
                ContextProofError::UnsupportedIntegrityClaim(
                    "Groth16 commitment-consistency circuit checks public commitment algebra only, not full WASM VM execution correctness".to_string(),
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
    /// and verify `proof` against those derived inputs using this trusted verification key.
    pub fn verify_against_context(
        &self,
        authorized_context: &CanonicalTaskContext,
        submitted_result_bytes: &[u8],
        proof: &ZKProof,
        claim: ExecutionIntegrityClaim,
        expected_epoch: u64,
    ) -> std::result::Result<CanonicalTaskCommitment, ContextProofError> {
        Self::validate_supported_claim(claim)?;

        if authorized_context.security_profile != SecurityProfile::ProtectedHybridPq {
            return Err(ContextProofError::UnsupportedSecurityProfile);
        }

        if authorized_context.verification_key_fingerprint != self.vk_fingerprint {
            return Err(ContextProofError::VerificationKeyFingerprintMismatch {
                expected: authorized_context.verification_key_fingerprint.clone(),
                actual: self.vk_fingerprint.clone(),
            });
        }

        if proof.proof_data.is_empty() {
            return Err(ContextProofError::MissingProof);
        }

        if authorized_context.authorization_epoch != expected_epoch {
            return Err(ContextProofError::EpochMismatch {
                expected: expected_epoch,
                actual: authorized_context.authorization_epoch,
            });
        }

        if !is_supported_commitment_circuit(&authorized_context.circuit_id)
            || proof.circuit_id != authorized_context.circuit_id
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

/// Registry of explicitly trusted, circuit-specific verification keys.
///
/// Fails closed whenever a requested `(circuit_id, vk_fingerprint)` is missing.
#[derive(Default, Clone)]
pub struct TrustedVerificationKeyStore {
    keys: HashMap<(String, String), CommitmentConsistencyVerifier>,
}

impl TrustedVerificationKeyStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_trusted_vk(
        &mut self,
        circuit_id: impl Into<String>,
        vk: &VerificationKey,
    ) -> Result<String> {
        let circuit_id = circuit_id.into();
        if !is_supported_commitment_circuit(&circuit_id) {
            anyhow::bail!("refusing to register unsupported/legacy circuit_id '{circuit_id}'");
        }
        let verifier = CommitmentConsistencyVerifier::from_trusted_vk(vk)?;
        let fp = verifier.vk_fingerprint().to_string();
        self.keys.insert((circuit_id, fp.clone()), verifier);
        Ok(fp)
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn get(
        &self,
        circuit_id: &str,
        vk_fingerprint: &str,
    ) -> std::result::Result<&CommitmentConsistencyVerifier, ContextProofError> {
        self.keys
            .get(&(circuit_id.to_string(), vk_fingerprint.to_string()))
            .ok_or_else(|| ContextProofError::MissingTrustedVerificationKey {
                circuit_id: circuit_id.to_string(),
                fingerprint: vk_fingerprint.to_string(),
            })
    }
}

/// Deterministic setup helpers strictly isolated for tests and reproducible local experiments.
///
/// **SECURITY WARNING:** Never use keys generated by this module in production deployments.
pub mod test_fixtures {
    use super::*;

    pub fn insecure_test_setup_with_seed(seed: u64) -> (ProvingKey, VerificationKey, String) {
        let rng = &mut ark_std::rand::rngs::StdRng::seed_from_u64(seed);
        let circuit = CommitmentConsistencyCircuit {
            workload_digest: Some(Fr::from(1u64)),
            input_digest: Some(Fr::from(2u64)),
            result_digest: Some(Fr::from(3u64)),
            commitment_digest: Some(Fr::from(4u64)),
        };
        let (pk, vk) = Groth16::<Bn254>::circuit_specific_setup(circuit, rng)
            .expect("test Groth16 setup must succeed");

        let mut pk_data = Vec::new();
        pk.serialize_compressed(&mut pk_data)
            .expect("PK serialization must succeed");
        let mut vk_data = Vec::new();
        vk.serialize_compressed(&mut vk_data)
            .expect("VK serialization must succeed");

        let pk = ProvingKey { key_data: pk_data };
        let vk = VerificationKey { key_data: vk_data };
        let fp = verification_key_fingerprint_hex(&vk);
        (pk, vk, fp)
    }

    pub fn insecure_test_prover_and_verifier() -> (
        CommitmentConsistencyProver,
        CommitmentConsistencyVerifier,
        String,
    ) {
        let (pk, vk, fp) = insecure_test_setup_with_seed(0x4B_0001);
        let prover = CommitmentConsistencyProver::new(pk, vk.clone())
            .expect("test prover construction must succeed");
        let verifier = CommitmentConsistencyVerifier::from_trusted_vk(&vk)
            .expect("test verifier construction must succeed");
        (prover, verifier, fp)
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixtures::{insecure_test_prover_and_verifier, insecure_test_setup_with_seed};
    use super::*;
    use trust_governance::sha3_256_bytes;

    fn sample_context(task_id: &str, epoch: u64, vk_fp: &str) -> CanonicalTaskContext {
        CanonicalTaskContext {
            task_id: task_id.to_string(),
            security_profile: SecurityProfile::ProtectedHybridPq,
            workload_digest: sha3_256_bytes(b"wasm-module-v1"),
            input_digest: sha3_256_bytes(b"input-payload"),
            execution_policy: "strict-wasm".to_string(),
            authorization_epoch: epoch,
            proof_system: GROTH16_BN254_PROOF_SYSTEM.to_string(),
            circuit_id: EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string(),
            verification_key_fingerprint: vk_fp.to_string(),
        }
    }

    #[test]
    fn commitment_consistency_verifies_legitimate_and_rejects_substitutions_and_unsupported_claims()
    {
        let (prover, verifier, fp) = insecure_test_prover_and_verifier();

        let ctx_a = sample_context("task-a", 1, &fp);
        let result_a = b"result-bytes-42";
        let commitment_a = ctx_a.commit_with_result(result_a);
        let proof_a = prover.generate_proof(&commitment_a, 7).unwrap();

        // Legitimate commitment-consistency verification succeeds
        let verified = verifier
            .verify_against_context(
                &ctx_a,
                result_a,
                &proof_a,
                ExecutionIntegrityClaim::CommitmentConsistencyOnly,
                1,
            )
            .unwrap();
        assert_eq!(verified, commitment_a);

        // Unrelated task substitution rejected
        let ctx_b = sample_context("task-b", 1, &fp);
        assert_eq!(
            verifier
                .verify_against_context(
                    &ctx_b,
                    result_a,
                    &proof_a,
                    ExecutionIntegrityClaim::CommitmentConsistencyOnly,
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
                    ExecutionIntegrityClaim::CommitmentConsistencyOnly,
                    1,
                )
                .unwrap_err(),
            ContextProofError::PublicInputsMismatch
        );

        // Even with cleared proof.public_inputs, Groth16 verification against independently derived inputs fails
        let mut stripped = proof_a.clone();
        stripped.public_inputs.clear();
        assert_eq!(
            verifier
                .verify_against_context(
                    &ctx_a,
                    b"tampered-result",
                    &stripped,
                    ExecutionIntegrityClaim::CommitmentConsistencyOnly,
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
                    ExecutionIntegrityClaim::CommitmentConsistencyOnly,
                    2,
                )
                .unwrap_err(),
            ContextProofError::EpochMismatch {
                expected: 2,
                actual: 1
            }
        ));

        // Legacy circuit rejected for protected tasks
        let mut legacy_ctx = ctx_a.clone();
        legacy_ctx.circuit_id = "default".to_string();
        assert!(matches!(
            verifier
                .verify_against_context(
                    &legacy_ctx,
                    result_a,
                    &proof_a,
                    ExecutionIntegrityClaim::CommitmentConsistencyOnly,
                    1,
                )
                .unwrap_err(),
            ContextProofError::CircuitMismatch { .. }
        ));

        // Wrong trusted VK fingerprint rejected (fail closed)
        let (_pk2, vk2, _fp2) = insecure_test_setup_with_seed(0x9999);
        let other_verifier = CommitmentConsistencyVerifier::from_trusted_vk(&vk2).unwrap();
        assert!(matches!(
            other_verifier
                .verify_against_context(
                    &ctx_a,
                    result_a,
                    &proof_a,
                    ExecutionIntegrityClaim::CommitmentConsistencyOnly,
                    1,
                )
                .unwrap_err(),
            ContextProofError::VerificationKeyFingerprintMismatch { .. }
        ));

        // Missing trusted VK in store fails closed
        let empty_store = TrustedVerificationKeyStore::new();
        assert!(matches!(
            empty_store
                .get(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &fp)
                .err()
                .unwrap(),
            ContextProofError::MissingTrustedVerificationKey { .. }
        ));

        // Unsupported execution-integrity claims rejected
        for unsupported in [
            ExecutionIntegrityClaim::AuthenticResourceConsumption,
            ExecutionIntegrityClaim::FullWasmExecution,
            ExecutionIntegrityClaim::PostQuantumProofSoundness,
        ] {
            assert!(matches!(
                verifier
                    .verify_against_context(&ctx_a, result_a, &proof_a, unsupported, 1)
                    .unwrap_err(),
                ContextProofError::UnsupportedIntegrityClaim(_)
            ));
        }
    }
}
