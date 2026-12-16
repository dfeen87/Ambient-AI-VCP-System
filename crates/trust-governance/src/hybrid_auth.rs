// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Hybrid post-quantum authorization (Ed25519 + FIPS 204 ML-DSA-65).

use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, KeyExport, Keypair, MlDsa65, Seed as MlDsaSeed,
    Signature, SigningKey, VerifyingKey,
};
use ring::rand::SystemRandom;
use ring::signature::{self, Ed25519KeyPair, KeyPair};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use std::collections::HashSet;
use thiserror::Error;

/// Canonical domain-separation tags for Phase 4A protected operations.
pub const DOMAIN_HYBRID_SESSION_LEASE_V1: &[u8] = b"AMBIENT-VCP-V4-SESSION-LEASE-V1";
pub const DOMAIN_HYBRID_PEER_SYNC_V1: &[u8] = b"AMBIENT-VCP-V4-PEER-POLICY-SYNC-V1";
pub const DOMAIN_GOVERNANCE_ACTION_V1: &[u8] = b"AMBIENT-VCP-V4-GOVERNANCE-ACTION-V1";
pub const DOMAIN_TASK_AUTHORIZATION_V1: &[u8] = b"AMBIENT-VCP-V4-TASK-AUTHORIZATION-V1";
pub const DOMAIN_TASK_COMMITMENT_V1: &[u8] = b"AMBIENT-VCP-V4-TASK-COMMITMENT-V1";

/// FIPS 204 ML-DSA explicit context string (<= 255 bytes).
pub const MLDSA_FIPS204_CONTEXT: &[u8] = b"ambient-vcp-v4-hybrid-auth";

/// Expected Ed25519 public key length in bytes.
pub const ED25519_PUBLIC_KEY_LEN: usize = 32;

/// Expected ML-DSA-65 verifying key length in bytes (1952 bytes per FIPS 204).
pub const MLDSA65_PUBLIC_KEY_LEN: usize = 1952;

/// Expected ML-DSA-65 signature length in bytes (3309 bytes per FIPS 204).
pub const MLDSA65_SIGNATURE_LEN: usize = 3309;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CryptoAlgorithmId {
    /// Legacy classical Ed25519 only. Strictly prohibited for protected operations.
    ClassicalEd25519Legacy,
    /// Single-scheme ML-DSA-65. Rejected where conjunctive hybrid pairing is required.
    MlDsa65Only,
    /// Conjunctive classical Ed25519 + post-quantum FIPS 204 ML-DSA-65.
    HybridEd25519MlDsa65,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityProfile {
    /// Explicitly separated legacy compatibility mode.
    /// Must NEVER silently authorize a protected operation.
    LegacyClassical,
    /// Protected Phase 4A profile requiring conjunctive Ed25519 + ML-DSA-65,
    /// epoch binding, replay protection, and governance-admitted keys.
    ProtectedHybridPq,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HybridAuthError {
    #[error("algorithm downgrade or legacy fallback rejected: expected hybrid_ed25519_mldsa65, got {0:?}")]
    AlgorithmDowngradeRejected(CryptoAlgorithmId),

    #[error("legacy security profile cannot authorize a protected operation")]
    LegacyProfileRejectedForProtectedOp,

    #[error("invalid public key material: {0}")]
    InvalidKeyMaterial(String),

    #[error("missing post-quantum ML-DSA-65 witness")]
    MissingPostQuantumWitness,

    #[error("invalid Ed25519 signature")]
    InvalidClassicalSignature,

    #[error("invalid ML-DSA-65 signature")]
    InvalidPostQuantumSignature,

    #[error("authorization expired (now={now}, expires_at={expires_at})")]
    AuthorizationExpired { now: u64, expires_at: u64 },

    #[error("cross-epoch authorization replay rejected (expected_epoch={expected}, actual_epoch={actual})")]
    EpochMismatch { expected: u64, actual: u64 },

    #[error("replayed authorization nonce '{nonce}' for key '{key_id}' at epoch {epoch}")]
    ReplayDetected {
        epoch: u64,
        key_id: String,
        nonce: String,
    },

    #[error("authorization nonce must not be empty")]
    EmptyNonce,
}

/// Deterministic, length-prefixed canonical byte encoder to prevent concatenation ambiguity.
#[derive(Debug, Default, Clone)]
pub struct CanonicalEncoder {
    buf: Vec<u8>,
}

impl CanonicalEncoder {
    pub fn new(domain: &[u8]) -> Self {
        let mut enc = Self { buf: Vec::new() };
        enc.push_bytes(domain);
        enc
    }

    pub fn push_bytes(&mut self, data: &[u8]) {
        let len: u32 = data
            .len()
            .try_into()
            .expect("canonical field length must fit in u32");
        self.buf.extend_from_slice(&len.to_le_bytes());
        self.buf.extend_from_slice(data);
    }

    pub fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    pub fn push_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn push_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }

    pub fn sha3_256(self) -> [u8; 32] {
        let mut hasher = Sha3_256::new();
        hasher.update(&self.buf);
        hasher.finalize().into()
    }
}

/// Independently provisioned classical + post-quantum public key pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridPublicKey {
    pub ed25519_public_key: Vec<u8>,
    pub mldsa65_public_key: Vec<u8>,
}

impl HybridPublicKey {
    pub fn new(
        ed25519_public_key: Vec<u8>,
        mldsa65_public_key: Vec<u8>,
    ) -> Result<Self, HybridAuthError> {
        if ed25519_public_key.len() != ED25519_PUBLIC_KEY_LEN {
            return Err(HybridAuthError::InvalidKeyMaterial(format!(
                "Ed25519 public key must be {} bytes, got {}",
                ED25519_PUBLIC_KEY_LEN,
                ed25519_public_key.len()
            )));
        }
        if mldsa65_public_key.len() != MLDSA65_PUBLIC_KEY_LEN {
            return Err(HybridAuthError::InvalidKeyMaterial(format!(
                "ML-DSA-65 public key must be {} bytes, got {}",
                MLDSA65_PUBLIC_KEY_LEN,
                mldsa65_public_key.len()
            )));
        }
        Ok(Self {
            ed25519_public_key,
            mldsa65_public_key,
        })
    }

    pub fn validate(&self) -> Result<(), HybridAuthError> {
        if self.ed25519_public_key.len() != ED25519_PUBLIC_KEY_LEN {
            return Err(HybridAuthError::InvalidKeyMaterial(
                "invalid Ed25519 public key length".into(),
            ));
        }
        if self.mldsa65_public_key.len() != MLDSA65_PUBLIC_KEY_LEN {
            return Err(HybridAuthError::InvalidKeyMaterial(
                "invalid ML-DSA-65 public key length".into(),
            ));
        }
        EncodedVerifyingKey::<MlDsa65>::try_from(self.mldsa65_public_key.as_slice())
            .map_err(|_| HybridAuthError::InvalidKeyMaterial("malformed ML-DSA-65 key".into()))?;
        Ok(())
    }

    /// SHA3-256 fingerprint over both public keys.
    pub fn fingerprint_hex(&self) -> String {
        let mut enc = CanonicalEncoder::new(b"HYBRID-PK-FP-V1");
        enc.push_bytes(&self.ed25519_public_key);
        enc.push_bytes(&self.mldsa65_public_key);
        let digest = enc.sha3_256();
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// Independently generated classical Ed25519 + post-quantum ML-DSA-65 signing key pair.
///
/// The two key pairs are generated independently and share no seed derivation.
/// Note: Using two algorithms does NOT by itself establish independent physical,
/// administrative, or software-supply-chain trust domains; those dependencies
/// must be modeled explicitly in [`crate::governance::DependencyGraph`].
pub struct HybridKeyPair {
    ed25519_pkcs8: Vec<u8>,
    ed25519: Ed25519KeyPair,
    mldsa65: SigningKey<MlDsa65>,
}

impl std::fmt::Debug for HybridKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridKeyPair")
            .field(
                "public_key_fingerprint",
                &self.public_key().fingerprint_hex(),
            )
            .finish_non_exhaustive()
    }
}

impl HybridKeyPair {
    /// Generate a fresh hybrid key pair using the OS CSPRNG.
    pub fn generate() -> Result<Self, HybridAuthError> {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| HybridAuthError::InvalidKeyMaterial("Ed25519 keygen failed".into()))?;
        let ed25519 = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
            .map_err(|_| HybridAuthError::InvalidKeyMaterial("Ed25519 pkcs8 invalid".into()))?;

        let mut pq_seed_bytes = [0u8; 32];
        ring::rand::SecureRandom::fill(&rng, &mut pq_seed_bytes)
            .map_err(|_| HybridAuthError::InvalidKeyMaterial("ML-DSA-65 RNG failed".into()))?;
        let pq_seed = MlDsaSeed::from(pq_seed_bytes);
        let mldsa65 = SigningKey::<MlDsa65>::from_seed(&pq_seed);

        Ok(Self {
            ed25519_pkcs8: pkcs8.as_ref().to_vec(),
            ed25519,
            mldsa65,
        })
    }

    /// Deterministically construct a hybrid key pair from two independent 32-byte seeds
    /// (for reproducible testing and isolated key-domain fixtures).
    pub fn from_independent_seeds(
        ed25519_seed: [u8; 32],
        mldsa65_seed: [u8; 32],
    ) -> Result<Self, HybridAuthError> {
        if ed25519_seed == mldsa65_seed {
            return Err(HybridAuthError::InvalidKeyMaterial(
                "classical and PQ seeds must be independently provisioned".into(),
            ));
        }
        let ed25519 = Ed25519KeyPair::from_seed_unchecked(&ed25519_seed)
            .map_err(|_| HybridAuthError::InvalidKeyMaterial("invalid Ed25519 seed".into()))?;
        let mldsa65 = SigningKey::<MlDsa65>::from_seed(&MlDsaSeed::from(mldsa65_seed));
        Ok(Self {
            ed25519_pkcs8: Vec::new(),
            ed25519,
            mldsa65,
        })
    }

    pub fn public_key(&self) -> HybridPublicKey {
        let ed_pk = self.ed25519.public_key().as_ref().to_vec();
        let pq_pk = self.mldsa65.verifying_key().to_bytes().to_vec();
        HybridPublicKey {
            ed25519_public_key: ed_pk,
            mldsa65_public_key: pq_pk,
        }
    }

    pub fn ed25519_keypair(&self) -> &Ed25519KeyPair {
        &self.ed25519
    }

    pub fn mldsa65_signing_key(&self) -> &SigningKey<MlDsa65> {
        &self.mldsa65
    }

    /// Sign a canonical domain-separated payload conjunctively with both Ed25519 and ML-DSA-65.
    pub fn sign_protected(
        &self,
        signer_key_id: impl Into<String>,
        epoch: u64,
        nonce: impl Into<String>,
        expires_at: u64,
        canonical_payload: &[u8],
    ) -> Result<HybridSignatureBundle, HybridAuthError> {
        let signer_key_id = signer_key_id.into();
        let nonce = nonce.into();
        if nonce.is_empty() {
            return Err(HybridAuthError::EmptyNonce);
        }

        let signing_input = build_signature_envelope(
            CryptoAlgorithmId::HybridEd25519MlDsa65,
            &signer_key_id,
            epoch,
            &nonce,
            expires_at,
            canonical_payload,
        );

        let ed25519_sig = self.ed25519.sign(&signing_input).as_ref().to_vec();
        let pq_sig = self
            .mldsa65
            .expanded_key()
            .sign_deterministic(&signing_input, MLDSA_FIPS204_CONTEXT)
            .map_err(|_| HybridAuthError::InvalidPostQuantumSignature)?;

        Ok(HybridSignatureBundle {
            algorithm: CryptoAlgorithmId::HybridEd25519MlDsa65,
            signer_key_id,
            epoch,
            nonce,
            expires_at,
            ed25519_sig,
            mldsa65_sig: Some(pq_sig.encode().to_vec()),
        })
    }

    /// Construct a classical-only Ed25519 bundle (used exclusively for legacy mode
    /// or negative downgrade tests; rejected by all protected verification paths).
    pub fn sign_classical_legacy_only(
        &self,
        signer_key_id: impl Into<String>,
        epoch: u64,
        nonce: impl Into<String>,
        expires_at: u64,
        canonical_payload: &[u8],
    ) -> HybridSignatureBundle {
        let signer_key_id = signer_key_id.into();
        let nonce = nonce.into();
        let signing_input = build_signature_envelope(
            CryptoAlgorithmId::ClassicalEd25519Legacy,
            &signer_key_id,
            epoch,
            &nonce,
            expires_at,
            canonical_payload,
        );
        let ed25519_sig = self.ed25519.sign(&signing_input).as_ref().to_vec();
        HybridSignatureBundle {
            algorithm: CryptoAlgorithmId::ClassicalEd25519Legacy,
            signer_key_id,
            epoch,
            nonce,
            expires_at,
            ed25519_sig,
            mldsa65_sig: None,
        }
    }

    pub fn ed25519_pkcs8(&self) -> &[u8] {
        &self.ed25519_pkcs8
    }
}

/// Signed authorization witness carrying explicit algorithm identifier, epoch,
/// expiration, replay nonce, and both signature components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridSignatureBundle {
    pub algorithm: CryptoAlgorithmId,
    pub signer_key_id: String,
    pub epoch: u64,
    pub nonce: String,
    pub expires_at: u64,
    pub ed25519_sig: Vec<u8>,
    pub mldsa65_sig: Option<Vec<u8>>,
}

/// Build the canonical signed envelope tying metadata (algorithm, key_id, epoch, nonce, expiry)
/// directly to the domain-separated payload so metadata cannot be swapped post-signing.
pub fn build_signature_envelope(
    algorithm: CryptoAlgorithmId,
    signer_key_id: &str,
    epoch: u64,
    nonce: &str,
    expires_at: u64,
    canonical_payload: &[u8],
) -> Vec<u8> {
    let alg_tag = match algorithm {
        CryptoAlgorithmId::ClassicalEd25519Legacy => "classical_ed25519_legacy",
        CryptoAlgorithmId::MlDsa65Only => "mldsa65_only",
        CryptoAlgorithmId::HybridEd25519MlDsa65 => "hybrid_ed25519_mldsa65",
    };
    let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-SIG-ENVELOPE-V1");
    enc.push_str(alg_tag);
    enc.push_str(signer_key_id);
    enc.push_u64(epoch);
    enc.push_str(nonce);
    enc.push_u64(expires_at);
    enc.push_bytes(canonical_payload);
    enc.finish()
}

/// Verify a protected hybrid authorization witness conjunctively.
///
/// Enforces:
/// 1. `SecurityProfile::ProtectedHybridPq` only (rejects `LegacyClassical`).
/// 2. `CryptoAlgorithmId::HybridEd25519MlDsa65` only (rejects downgrade / classical-only).
/// 3. Epoch equality (`bundle.epoch == expected_epoch`).
/// 4. Non-empty replay nonce and unexpired timestamp (`now_epoch_secs < bundle.expires_at`).
/// 5. Valid Ed25519 signature AND valid FIPS 204 ML-DSA-65 signature.
pub fn verify_protected_signature(
    profile: SecurityProfile,
    public_key: &HybridPublicKey,
    bundle: &HybridSignatureBundle,
    canonical_payload: &[u8],
    expected_epoch: u64,
    now_epoch_secs: u64,
) -> Result<(), HybridAuthError> {
    if profile != SecurityProfile::ProtectedHybridPq {
        return Err(HybridAuthError::LegacyProfileRejectedForProtectedOp);
    }

    if bundle.algorithm != CryptoAlgorithmId::HybridEd25519MlDsa65 {
        return Err(HybridAuthError::AlgorithmDowngradeRejected(
            bundle.algorithm,
        ));
    }

    if bundle.nonce.is_empty() {
        return Err(HybridAuthError::EmptyNonce);
    }

    if bundle.epoch != expected_epoch {
        return Err(HybridAuthError::EpochMismatch {
            expected: expected_epoch,
            actual: bundle.epoch,
        });
    }

    if now_epoch_secs >= bundle.expires_at {
        return Err(HybridAuthError::AuthorizationExpired {
            now: now_epoch_secs,
            expires_at: bundle.expires_at,
        });
    }

    public_key.validate()?;

    let pq_sig_bytes = bundle
        .mldsa65_sig
        .as_deref()
        .ok_or(HybridAuthError::MissingPostQuantumWitness)?;

    let signing_input = build_signature_envelope(
        bundle.algorithm,
        &bundle.signer_key_id,
        bundle.epoch,
        &bundle.nonce,
        bundle.expires_at,
        canonical_payload,
    );

    // 1. Classical Ed25519 verification
    signature::UnparsedPublicKey::new(&signature::ED25519, &public_key.ed25519_public_key)
        .verify(&signing_input, &bundle.ed25519_sig)
        .map_err(|_| HybridAuthError::InvalidClassicalSignature)?;

    // 2. Post-quantum FIPS 204 ML-DSA-65 verification
    let enc_vk = EncodedVerifyingKey::<MlDsa65>::try_from(public_key.mldsa65_public_key.as_slice())
        .map_err(|_| {
            HybridAuthError::InvalidKeyMaterial("invalid ML-DSA-65 verifying key".into())
        })?;
    let vk = VerifyingKey::<MlDsa65>::decode(&enc_vk);

    let enc_sig = EncodedSignature::<MlDsa65>::try_from(pq_sig_bytes)
        .map_err(|_| HybridAuthError::InvalidPostQuantumSignature)?;
    let sig = Signature::<MlDsa65>::decode(&enc_sig)
        .ok_or(HybridAuthError::InvalidPostQuantumSignature)?;

    if !vk.verify_with_context(&signing_input, MLDSA_FIPS204_CONTEXT, &sig) {
        return Err(HybridAuthError::InvalidPostQuantumSignature);
    }

    Ok(())
}

/// Deterministic replay protection guard keyed by `(epoch, signer_key_id, nonce)`.
#[derive(Debug, Default, Clone)]
pub struct ReplayGuard {
    seen: HashSet<(u64, String, String)>,
}

impl ReplayGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record `(epoch, key_id, nonce)` and reject if already seen.
    pub fn check_and_record(
        &mut self,
        epoch: u64,
        key_id: &str,
        nonce: &str,
    ) -> Result<(), HybridAuthError> {
        if nonce.is_empty() {
            return Err(HybridAuthError::EmptyNonce);
        }
        let key = (epoch, key_id.to_string(), nonce.to_string());
        if !self.seen.insert(key) {
            return Err(HybridAuthError::ReplayDetected {
                epoch,
                key_id: key_id.to_string(),
                nonce: nonce.to_string(),
            });
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    pub fn entries(&self) -> Vec<(u64, String, String)> {
        let mut out: Vec<_> = self.seen.iter().cloned().collect();
        out.sort();
        out
    }

    pub fn from_entries(entries: Vec<(u64, String, String)>) -> Self {
        Self {
            seen: entries.into_iter().collect(),
        }
    }
}
