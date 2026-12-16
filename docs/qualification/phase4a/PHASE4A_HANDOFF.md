# Phase 4A Engineering Handoff (`feat/v4-resilient-infrastructure`)

**Author:** Don Michael Feeney Jr.  
**Target Release Line:** `v3.2.0` -> `v4.0.0` (workspace version intentionally retained at `3.2.0` pending Phase 4A review and Phase 4B integration)  
**Baseline `main` Commit:** `92b641d3b7164f39e9f94bc192880145eab283dd`  
**Candidate Branch:** `feat/v4-resilient-infrastructure` (see PR head commit for final candidate SHA)

---

## 1. Implemented Security Mechanisms

1. **Reusable Trust-Governance Crate (`crates/trust-governance`):**
   - `governance.rs`: `AuthorityRole`, `Permission`, `max_permissions_for_role`, `DependencyGraph` (reflexive transitive closure `cl(R)` and `analyze_shared_roots` for `cl(R_A) ∩ cl(R_B)`), `TrustRegistry` (governed credential enrollment, selective replacement, monotonic epoch advancement, policy version reconciliation, `ReplayGuard`), `evaluate_byzantine_quorum` (`3c + 2f < n`, `q* = n - c - f`), and `evaluate_quorum_with_dependencies`.
   - `hybrid_auth.rs`: `CanonicalEncoder` (length-prefixed, domain-separated), `CryptoAlgorithmId`, `SecurityProfile`, `HybridKeyPair` / `HybridPublicKey` (independently provisioned Ed25519 + FIPS 204 ML-DSA-65 via `ml-dsa 0.1.3`), `HybridSignatureBundle`, `verify_protected_signature`, `ReplayGuard`.
   - `task_commitment.rs`: `CanonicalTaskContext`, `CanonicalTaskCommitment`, `canonical_json_bytes`, `canonical_json_digest`, `ExecutionIntegrityClaim`.
2. **Offline Session & Peer-Policy Sync Hardening (`crates/ambient-node/src/offline.rs`):**
   - Added `ProtectedSessionLeaseClaims`, `ProtectedSessionLease`, `AuthorizedPolicyBundle`, `GovernedCredentialAction`, `ProtectedPeerPolicySyncMessage`, `LocalPolicyCache::new_protected`, `LocalSessionManager::activate_protected_session`, and `LocalSessionManager::import_protected_peer_sync`.
   - Separated `LegacyClassical` from `ProtectedHybridPq` (legacy leases and legacy peer syncs are rejected in protected mode; legacy `import_peer_sync` also no longer inserts unseen `verification_keys`).
   - Enforced epoch monotonicity on active protected sessions in `record_traffic` and canonical `egress_policy_digest` binding on session activation and traffic metering.
3. **Context-Bound Verifiable Computation (`crates/zk-prover`, `crates/mesh-coordinator`, `crates/api-server`):**
   - `crates/zk-prover/src/context_bound.rs`: `ContextBoundCircuit`, `ContextBoundProofProver`, `ContextBoundProofVerifier`, `derive_expected_public_inputs`, `derive_legacy_expected_public_inputs`, and explicit rejection of `ExecutionIntegrityClaim::FullWasmExecution` and `ExecutionIntegrityClaim::PostQuantumProofSoundness`.
   - `crates/mesh-coordinator/src/lib.rs`: `MeshCoordinator::authorize_protected_task` and `MeshCoordinator::verify_protected_result` (independently deriving public inputs from stored `CanonicalTaskContext` and `result.output`).
   - `crates/api-server/src/state.rs`: `build_api_task_context`, `verify_task_result_proof_against_context`, updated `AppState::verify_proof` and `AppState::submit_task_result` to verify against independently derived task/result context, and hardened `complete_task_if_running` to never bypass `require_proof = true`.

---

## 2. Affected Source Files & Public Interfaces

- `Cargo.toml` — added `"crates/trust-governance"` workspace member and `ml-dsa = { version = "0.1.3", features = ["zeroize"] }`.
- `crates/trust-governance/` (new crate): `Cargo.toml`, `src/lib.rs`, `src/governance.rs`, `src/hybrid_auth.rs`, `src/task_commitment.rs`, `tests/adversarial_governance_test.rs`.
- `crates/ambient-node/Cargo.toml`, `crates/ambient-node/src/offline.rs`, `crates/ambient-node/tests/phase4a_protected_offline_test.rs`.
- `crates/zk-prover/Cargo.toml`, `crates/zk-prover/src/lib.rs`, `crates/zk-prover/src/context_bound.rs`.
- `crates/mesh-coordinator/Cargo.toml`, `crates/mesh-coordinator/src/lib.rs`, `crates/mesh-coordinator/tests/phase4a_context_execution_test.rs`.
- `crates/api-server/Cargo.toml`, `crates/api-server/src/state.rs`, `crates/api-server/tests/phase4a_proof_context_test.rs`, `crates/api-server/tests/integration_test.rs`.
- `docs/qualification/phase4a/`: `ARCHITECTURAL_AUDIT.md`, `THREAT_MODEL.md`, `SECURITY_INVARIANTS.md`, `VERIFICATION_REPORT.md`, `PHASE4A_HANDOFF.md`.

Existing public API signatures (`SessionLease`, `LocalSessionManager::activate_session`, `MeshCoordinator::verify_result`, `ZKProver`, `ZKVerifier`, HTTP routes) are preserved for backward compatibility while explicitly segregated from protected Phase 4A paths.

---

## 3. Dependencies

- **Newly introduced:** `ml-dsa = "0.1.3"` (`Apache-2.0 OR MIT`, RustCrypto pure-Rust FIPS 204 implementation with `zeroize` feature; requires Rust >= 1.87; `Dockerfile` uses `rust:1.88-slim-bookworm` and CI uses `dtolnay/rust-toolchain@stable`).
- **Updated for Rust `stable` CI compatibility:** `sqlx` in `crates/api-server/Cargo.toml` updated from `0.7` to `0.8` (`0.8.6`) because `sqlx-postgres 0.7.4` fails to compile under current Rust `stable` (`E0277: !: Decode<'_>` / Rust #148922).
- **Existing cryptographic dependencies reused:** `ring = "0.17"`, `sha3 = "0.10"`, `ark-groth16` / `ark-bn254` `0.5`, `blake2 = "0.10"`.

---

## 4. Exact Verification Results

See [VERIFICATION_REPORT.md](VERIFICATION_REPORT.md) for full counts and hosted CI status on the PR. Locally:
- `cargo fmt --all -- --check`: passed.
- `cargo clippy --no-deps -p trust-governance -p zk-prover -p mesh-coordinator -p api-server --all-targets -- -D warnings`: passed (0 warnings).
- `trust-governance`: 9/9 adversarial tests passed.
- `ambient-node`: 15/15 `offline::tests` passed; 6/6 `phase4a_protected_offline_test` passed (pre-existing macOS failure in `discovery::tests::test_interface_discovery` unchanged).
- `zk-prover`: 9/9 unit tests passed.
- `mesh-coordinator`: 28/28 unit + 10/10 simulation + 3/3 `phase4a_context_execution_test` passed.
- `api-server`: 45/45 unit + 27/27 `integration_test` (DB tests skipped locally without `TEST_DATABASE_URL`) + 1/1 `load_test` + 1/1 `migration_sql_smoke` (skipped locally without `DATABASE_URL`) + 2/2 `phase4a_proof_context_test` passed.

---

## 5. Remaining Security Assumptions & Unresolved Obligations

1. **Key Provisioning & Storage:** In-memory `TrustRegistry` and `LocalPolicyCache` do not yet persist encrypted/HSM-backed ML-DSA-65 private keys or PostgreSQL-backed epoch/credential tables.
2. **Groth16 Ceremony & Soundness:** `ContextBoundProofProver::setup_for_testing` uses a fixed test seed; production deployment requires a multi-party trusted setup or transparent PQ-sound SNARK/STARK backend.
3. **WASM Execution Arithmetization:** Current Groth16 circuits bind task/result commitments and do NOT prove WASM instruction execution.
4. **Post-Quantum ZK:** Groth16/BN254 remains classically broken against a CRQC; PQ proof soundness awaits a hash/lattice-based proof backend.
5. **Gateway Enforcement Plane:** `DataPlaneGateway` and `HttpConnectProxy` still authenticate via bearer `session_token` over TCP/HTTP CONNECT rather than directly verifying `ProtectedSessionLease` hybrid signatures or mTLS.

---

## 6. Required Integration Work for Phase 4B

1. Persist `TrustRegistry` state (credentials, epochs, revocations, dependency graph edges, policy versions) in PostgreSQL migrations and `AppState`.
2. Require `ProtectedHybridPq` governance authorization tokens on `api-server` administrative/task-authorization endpoints and `DataPlaneGateway` lease handshakes.
3. Expose `ContextBoundProofVerifier` verification keys per circuit/epoch in `AppState` rather than `ContextBoundProofVerifier::default()`.
4. Evaluate a PQ-sound transparent proof system (e.g., STARK/zkVM) if `ExecutionIntegrityClaim::FullWasmExecution` or `PostQuantumProofSoundness` is targeted for v4.0.0+.
5. Execute live PostgreSQL DB integration suite (`TEST_DATABASE_URL=... cargo test -p api-server --test integration_test`) and WasmEdge runtime tests in CI/Docker.
