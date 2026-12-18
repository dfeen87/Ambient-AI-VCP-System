# Changelog

All notable changes to the Ambient AI + VCP System are documented in this file.

## v4.0.0 candidate — Resilient Distributed Intelligence and Verifiable Infrastructure (unreleased)

**Status:** Engineering-qualified research platform candidate; not merged, tagged, or released; not unconditional production security
**Development Branch:** `feat/v4-resilient-infrastructure` (PR #266)  
**Base v3.2.0 Commit:** `92b641d3b7164f39e9f94bc192880145eab283dd`  
**Phase 4A Checkpoint Commit:** `3049f6cae5b0cdc34b718346a79f683c533c9040`

### Security Governance & Hybrid Authorization (Phase 4A + Phase 4B Gates F1, F4, F5, F7)
- Added `crates/trust-governance/` providing `TrustRegistry`, explicit `AuthorityRole` and `Permission` scoping, transitive `DependencyGraph` (`analyze_shared_roots`), Byzantine honest-intersection quorum eligibility (`3c + 2f < n`, `q* = n - c - f`), replay protection (`ReplayGuard`), epoch separation, and governed credential admission/replacement/revocation.
- Integrated FIPS 204 ML-DSA-65 (`ml-dsa 0.1.3` with `zeroize`) conjunctively paired with classical Ed25519 (`ring 0.17`) behind `HybridKeyPair` and domain-separated `CanonicalEncoder` payloads, strictly rejecting algorithm downgrade and classical-only fallback in `ProtectedHybridPq` mode.
- Integrated unavoidable protected enforcement in `crates/ambient-node/src/gateway.rs` (`DataPlaneGateway::new_protected`, `HttpConnectProxy::new_protected`): legacy static bearer tokens cannot obtain protected connectivity; active streams and CONNECT tunnels terminate immediately upon session revocation, same-epoch credential revocation, epoch advancement, or lease/offline-freshness expiry.
- Replaced destination string-prefix checks with canonical structured egress matching in `crates/ambient-node/src/policy_enforcement.rs` (`StructuredEgressPolicy`, label-boundary matching, port/protocol enforcement, CIDR allow/deny rules including `default_ssrf_deny_cidrs()`, and resolved-IP checking at connection boundaries).
- Added atomic governed peer policy sync (`LocalSessionManager::import_protected_peer_sync`) with staged rollback on any invalid batch item, idempotent handling of exact duplicate deliveries, and separation of `PeerSyncRelay` from trust-root administration.
- Added restart-safe durable governance persistence:
  - Offline node snapshots + monotonic `(epoch, checkpoint_seq)` high-water mark protection via `PersistentOfflineGovernanceStore` (no private keys stored).
  - Centralized PostgreSQL schema migration `crates/api-server/migrations/20261216000000_phase4b_governance_persistence.sql` (`governance_state`, `governance_credentials`, `governance_policy_versions`, `governance_replay_guard`, `trusted_verifier_keys`, `authorized_task_contexts`, `worker_execution_receipts`) with server startup reload and rollback protection.

### Proof-System Qualification & Authoritative Task Context (Gates F2, F3)
- Refactored `crates/zk-prover/src/context_bound.rs` into `CommitmentConsistencyCircuit` (`experimental_commitment_consistency_groth16_v1`), explicitly scoping `ExecutionIntegrityClaim::CommitmentConsistencyOnly` to algebraic consistency of canonical public commitments rather than private witness knowledge or correct WASM execution.
- Isolated deterministic test setups inside `zk_prover::test_fixtures`; removed default ceremony key generation from production verifiers so `TrustedVerificationKeyStore`, `MeshCoordinator`, and `AppState` fail closed without explicitly registered verification keys matching `verification_key_fingerprint`.
- Hardened `crates/api-server/src/state.rs` (`submit_task`, `verify_proof`, `submit_task_result`) to persist `authorized_task_contexts` with database-sourced `governance_state.current_epoch`, reject legacy circuit downgrade attempts on protected tasks, validate `WorkerExecutionReceipt` attribution, and enforce transactional `SELECT ... FOR UPDATE` locks preventing concurrent double-finalization.

### Distributed Continuity & Reassignment
- Added `BoundedDeadlineReassigner` in `crates/mesh-coordinator/src/assignment.rs` preserving heterogeneous capacity constraints, bounding migrations per task (`max_reassignments_per_task`), and explicitly distinguishing `UnitCapacityPreemptive` from `HeterogeneousIndivisibleNonPreemptive` workloads.
- Added bounded offline freshness tracking (`RevocationFreshnessStatus::OfflineWindowExpiredPartitioned` vs `LocallyKnownRevoked`) and multi-backhaul continuity verification in `crates/ambient-node/`.

### Phase 4C Hardening & Hosted Qualification
- Added protected API/CLI startup checks, transactional revocation protections, structured egress controls, and connect-time pinning to validated numeric addresses for protected gateway and HTTP CONNECT paths. Other outbound paths retain their own assumptions.
- Restored native WasmEdge `0.13.5` qualification and rejected all automatic WASM start sections before native loading. Instruction metering, exported-function timeouts, and bounded worker containment do not prove general native termination or process isolation.
- Removed the old vulnerable WasmEdge optional build downloader through the existing local `wasmedge-sys` patch, disabled `standalone`, and retained audit, dependency policy, SBOM and mandatory CI gates. The current cargo-deny configuration separately has a scoped chrono unmaintained-advisory ignore.
- Hosted [run 758](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/50317883779) passed all ten jobs on PR head `5a4a1d3cce52896f5379a4630d5786a3cc752030`, including the security, supply-chain, runtime and qualification gates. Earlier failures are retained in the qualification records.

### Scientific Evidence & Bounded Reference Checks
- Corrected the nine-scenario synthetic campaign to record actual invalid-result verification outcomes, measurement-level provenance and `null` for unavailable metrics. One invalid result was submitted and rejected; no unobserved task completion is inferred from an assignment plan. The historical v3.2.0 baseline is modeled and was not executed.
- Added independent small-domain quorum and structural dependency-cut oracles; the latter found a prior-failure propagation error that was corrected. The checks are finite, not general formal proofs.
- Validated reassignment task identities, rejection reasons, cumulative capacity and projected deadlines; narrowed S9 to the operations actually exercised. Hosted committed evidence and two replays matched canonical SHA-256 `df2031568d316d25f564c221c2768dd74191920d42291f74d3fb015e5883a0e4`, excluding timing fields.

### Explicit Limitations Retained in v4.0.0
- Hybrid Ed25519 + ML-DSA-65 does not guarantee independent trust-root resilience without deployment isolation of operational/hardware/software dependencies.
- Quorum arithmetic (`3c + 2f < n`, `q* = n - c - f`) does not implement a full distributed Byzantine consensus protocol.
- Groth16/BN254 commitment-consistency proofs remain classical (not post-quantum sound) and, like `WorkerExecutionReceipt`, do not prove full WASM execution correctness.
- Offline continuity uses bounded validity windows and cannot guarantee instantaneous awareness of remote revocations during network partitions.
- Synthetic failure simulations and local loopback tests do not constitute empirical carrier-network reliability measurements.
