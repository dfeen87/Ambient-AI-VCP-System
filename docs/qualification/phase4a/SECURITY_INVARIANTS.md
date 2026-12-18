# Phase 4A Security Invariants — Ambient AI + VCP

This document separates **implemented executable invariants**, **analytical/CRV invariants**, and **unestablished/non-claimed properties**.

---

## 1. Implemented Executable Invariants

1. **INV-P4A-01 (Conjunctive Hybrid Authorization):** Under `SecurityProfile::ProtectedHybridPq`, every protected authorization (`TrustRegistry::verify_authorized_action`, `activate_protected_session`, `import_protected_peer_sync`, `authorize_protected_task`) requires BOTH a valid Ed25519 signature AND a valid FIPS 204 ML-DSA-65 signature (`CryptoAlgorithmId::HybridEd25519MlDsa65`) over a length-prefixed, domain-separated canonical payload with explicit ML-DSA context `ambient-vcp-v4-hybrid-auth`. Classical-only (`ClassicalEd25519Legacy`), PQ-only (`MlDsa65Only`), and legacy profile (`LegacyClassical`) authorizations are unconditionally rejected.
2. **INV-P4A-02 (Legacy Segregation / No Silent Downgrade):** A `LocalSessionManager` configured with `SecurityProfile::ProtectedHybridPq` rejects legacy `SessionLease` (`activate_session`), legacy `PeerPolicySyncMessage` (`import_peer_sync`), and legacy key/metadata writes (`upsert_verification_key`, `store_lease_metadata`).
3. **INV-P4A-03 (Trust-Root Admission vs. Policy Distribution Separation):** `PeerSyncNode` holds only `RelayPeerSync`; `PolicyAdministrator` holds only `{DistributePolicy, ModifyPolicy}`. Neither role can admit trust roots (`AdmitTrustRoot`), replace credentials (`ReplaceCredential`), or advance epochs (`AdvanceEpoch`). `TrustRegistry::admit_credential` and `replace_credential` reject self-authorization (`signer_key_id == new_key_id`) and any permission exceeding `max_permissions_for_role(role)`.
4. **INV-P4A-04 (Epoch Separation & Replay Exclusion):** Every protected authorization binds an explicit `authorization_epoch` and non-empty `nonce` inside its signed canonical envelope (`build_signature_envelope`). `TrustRegistry::advance_epoch` is strictly monotonic (`new_epoch > current_epoch`), invalidating prior-epoch authorizations. `ReplayGuard` rejects duplicate `(epoch, key_id, nonce)` tuples. `LocalSessionManager::record_traffic` invalidates active protected sessions if `registry.current_epoch()` advances past the session's `authorization_epoch`.
5. **INV-P4A-05 (Selective Replacement & Recovery-Cut Preservation):** `TrustRegistry::replace_credential` retires the target key (`revoked = true`, `replaced_by = Some(new_key_id)`), admits the replacement under existing `TrustRootAuthority` authorization, and leaves unrelated credentials and non-replaced trust roots intact.
6. **INV-P4A-06 (Policy Version Monotonicity & Conflict Rejection):** `TrustRegistry::reconcile_policy_version` rejects `incoming_version < local_version` (`StalePolicyVersion`) and rejects `incoming_version == local_version` with differing canonical policy digest (`ConflictingPolicyVersion`).
7. **INV-P4A-07 (Transitive Shared Trust-Root Detection):** `DependencyGraph::analyze_shared_roots` computes reflexive transitive closures `cl(R_A)` and `cl(R_B)` and detects shared roots in `cl(R_A) ∩ cl(R_B)` even when `R_A ∩ R_B = ∅`.
8. **INV-P4A-08 (Byzantine Quorum Eligibility):** `evaluate_byzantine_quorum` enforces `n > 0` and strict `3c + 2f < n`, computing constructive threshold `q* = n - c - f` and intersection margin `n - 3c - 2f >= 1`. `evaluate_quorum_with_dependencies` additionally checks transitive root collapse (`3 * effective_c + 2f < n`).
9. **INV-P4A-09 (Independent Context-Derived Proof Verification):** `ContextBoundProofVerifier::verify_against_context`, `MeshCoordinator::verify_protected_result`, `AppState::verify_proof`, and `AppState::submit_task_result` independently derive expected public inputs from the authorized task context (and canonical result bytes for `context_bound_groth16_v1`) rather than trusting caller-supplied `public_inputs`. Missing proofs on `require_proof = true` tasks cannot be bypassed via `complete_task_if_running`.
10. **INV-P4A-10 (Explicit Soundness Boundary Enforcement):** Requests claiming `ExecutionIntegrityClaim::FullWasmExecution` or `ExecutionIntegrityClaim::PostQuantumProofSoundness` against the Groth16/BN254 verifier are explicitly rejected (`UnsupportedIntegrityClaim`).

---

## 2. Analytical & CRV-Derived Assumptions

- **Honest-Intersection Arithmetic (`3c + 2f < n`, `q* = n - c - f`):** Under `3c + 2f < n`, any two quorums of size `q*` share at least `2q* - n = n - 2c - 2f > c` members, guaranteeing at least `n - 3c - 2f >= 1` non-Byzantine members in their intersection while tolerating `c + f` non-participating nodes (`q* = n - c - f <= n - f`). This assumes a static single-epoch committee and failure independence across distinct modeled trust roots.
- **Closure-Disjoint Resilience:** Additive fault tolerance across two strands `A` and `B` requires `cl(R_A) ∩ cl(R_B) = ∅`.

---

## 3. Explicit Non-Claims / Unestablished Guarantees

1. **Quorum arithmetic != Consensus protocol:** `evaluate_byzantine_quorum` does not implement message ordering, view-change, or asynchronous consensus finality.
2. **Groth16/BN254 != Post-Quantum ZK:** Hybrid PQ signatures protect task authorization, session leases, and peer syncs; they do **not** make BN254 pairing proofs post-quantum secure.
3. **Context Commitment != WASM VM Arithmetization:** `ContextBoundCircuit` enforces public-input consistency with `(workload_digest, input_digest, result_digest, commitment_digest)`, NOT instruction-level WASM execution soundness.
4. **Modeled Dependency Graph != Physical Attestation:** `DependencyGraph` checks declared dependencies; physical, organizational, and supply-chain independence of keys remains an operational/external assurance obligation.
