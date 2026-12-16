// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Structural trust governance, hybrid post-quantum authorization (Ed25519 + ML-DSA-65),
//! and canonical task commitments for Ambient AI + VCP.
//!
//! This crate operationalizes selected mathematical foundations from the frozen
//! Cryptographic Resilience Validation (CRV) programme:
//! - Complementary pairing (`Ed25519` + `ML-DSA-65` conjunctive verification).
//! - Explicit separation of legacy classical mode from the protected hybrid profile.
//! - Transitive dependency closures `cl(R)` and shared trust-root detection.
//! - Separation of policy distribution from trust-root admission.
//! - Governed credential enrollment, selective replacement, and epoch separation.
//! - Byzantine honest-intersection quorum eligibility (`3c + 2f < n`, `q* = n - c - f`).
//! - Canonical, domain-separated task commitments for verifiable execution.

pub mod governance;
pub mod hybrid_auth;
pub mod task_commitment;

pub use governance::*;
pub use hybrid_auth::*;
pub use task_commitment::*;
