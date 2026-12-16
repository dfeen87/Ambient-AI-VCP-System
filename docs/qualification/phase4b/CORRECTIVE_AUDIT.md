# Phase 4B Corrective Audit & Finding Disposition (F1–F7)

**Candidate Branch:** `feat/v4-resilient-infrastructure` (PR #266)  
**Reviewed Phase 4A Commit:** `3049f6cae5b0cdc34b718346a79f683c533c9040`  
**Original v3.2.0 Baseline Commit:** `92b641d3b7164f39e9f94bc192880145eab283dd`  
**Target Version:** `v4.0.0` (Engineering-Qualified Research Platform)

This document dispositions mandatory corrective gates **F1–F7** identified during the intermediate Phase 4A audit.

---

## Summary Table (F1–F7 Disposition)

| Finding | Title | Disposition | Primary Implementation Paths | Verification Evidence |
|---|---|---|---|---|
| **F1** | Unavoidable protected enforcement | **Resolved** | `crates/ambient-node/src/gateway.rs` (`DataPlaneGateway::new_protected`, `HttpConnectProxy::new_protected`, `ProtectedSessionStore`, `relay_protected_stream`) | `phase4b_gateway_continuity_test` (`gateway_enforces_protected_mode_rejects_legacy_and_terminates_active_streams`, `http_connect_proxy_enforces_protected_leases_cidr_ssrf_and_active_revocation`) |
| **F2** | Correct proof-system qualification | **Resolved** | `crates/zk-prover/src/context_bound.rs`, `crates/trust-governance/src/task_commitment.rs`, `crates/mesh-coordinator/src/lib.rs` | `zk-prover` tests; `mesh-coordinator` tests (`phase4a_context_execution_test`, `phase4b_reassignment_test`) |
| **F3** | Authoritative task context & downgrade prevention | **Resolved** | `crates/api-server/src/state.rs`, `crates/api-server/src/models.rs` | `phase4a_proof_context_test`; live PostgreSQL `test_phase4a_db_submit_task_result_enforces_context_bound_proof` & `test_phase4b_db_governance_restart_receipts_and_concurrency` |
| **F4** | Active-session revocation & bounded authorization | **Resolved** | `crates/ambient-node/src/offline.rs`, `crates/ambient-node/src/gateway.rs`, `crates/trust-governance/src/governance.rs` | `phase4b_gateway_continuity_test` (active stream termination on same-epoch credential revocation & session revocation; `OfflineWindowExpiredPartitioned` vs `LocallyKnownRevoked`) |
| **F5** | Atomic governed peer synchronization | **Resolved** | `crates/ambient-node/src/offline.rs` (`LocalSessionManager::import_protected_peer_sync`) | `phase4b_gateway_continuity_test::atomic_peer_sync_rollback_idempotency_and_persistence_rollback_guard`, `phase4a_protected_offline_test` |
| **F6** | Structured telecommunications policy enforcement | **Resolved** | `crates/ambient-node/src/policy_enforcement.rs` (`StructuredEgressPolicy`, `parse_endpoint`, `IpCidr`, `validate_resolved_addrs`) | `phase4b_gateway_continuity_test::structured_policy_rejects_prefix_bypass_and_ambiguous_destinations`, SSRF `localhost` test in `HttpConnectProxy` |
| **F7** | Persistent governance and restart safety | **Resolved** | `crates/api-server/migrations/20261216000000_phase4b_governance_persistence.sql`, `crates/api-server/src/state.rs`, `crates/ambient-node/src/offline.rs` (`PersistentOfflineGovernanceStore`) | Live PostgreSQL restart reload, rollback rejection, and replay persistence tests; `PersistentOfflineGovernanceStore` HWM rollback test |

---

## Detailed Finding Dispositions

### F1 — Unavoidable Protected Enforcement
- **Gap in Phase 4A (`3049f6cae`):** Protected session leases existed only in `LocalSessionManager`; `DataPlaneGateway` and `HttpConnectProxy` only checked legacy static `GatewaySession` / `session_token` strings, and existing active streams were not terminated on revocation.
- **Correction:**
  - `DataPlaneGateway::new_protected` and `HttpConnectProxy::new_protected` share `ProtectedSessionStore` (`GatewaySecurityMode::ProtectedHybridPq`).
  - Legacy bearer-only admission via `add_session` is a fail-closed no-op in `ProtectedHybridPq`, and `HttpConnectProxy` ignores `config.session_token` in protected mode, requiring `session_id` + bound `channel_token` backed by a verified `ProtectedSessionLease`.
  - Both TCP relay and HTTP CONNECT tunnels multiplex I/O inside `relay_protected_stream` with `tokio::select!` watching a per-session `watch::Sender<bool>` channel plus the lease/offline-freshness deadline sleep. `revoke_session`, `revoke_credential`, or `advance_epoch` immediately closes active sockets.
- **Residual Explicitly Separated Path:** `DataPlaneGateway::new` and `HttpConnectProxy::new` remain in `GatewaySecurityMode::LegacyCompatibility` only when explicitly instantiated for un-upgraded legacy deployments and cannot admit protected leases.

### F2 — Correct Proof-System Qualification
- **Gap in Phase 4A (`3049f6cae`):** `ContextBoundProofVerifier` implemented `Default` with deterministic test parameters (`seed = 0x564350...`) inside production code and named claims `ContextCommittedProof`.
- **Correction:**
  - Renamed circuit to `CommitmentConsistencyCircuit` (`experimental_commitment_consistency_groth16_v1`) and constrained `ExecutionIntegrityClaim` so only `CommitmentConsistencyOnly` is accepted; `AuthenticResourceConsumption`, `FullWasmExecution`, and `PostQuantumProofSoundness` fail explicitly.
  - Removed `impl Default` from `CommitmentConsistencyProver` and `CommitmentConsistencyVerifier`; isolated deterministic fixtures in `zk_prover::test_fixtures`.
  - Added `TrustedVerificationKeyStore` and `verification_key_fingerprint_hex`. Both `MeshCoordinator` and `AppState` fail closed if no trusted VK matching the persisted `verification_key_fingerprint` is configured.
  - Added `WorkerExecutionReceipt` (`trust-governance`) to bind `(worker_key_id, worker_node_id, task_id, input_digest, result_digest, authorization_epoch)` without claiming receipts prove correct WASM computation.

### F3 — Authoritative Task Context & Downgrade Prevention
- **Gap in Phase 4A (`3049f6cae`):** `verify_proof` and `submit_task_result` derived circuit selection from caller `request.circuit_id` / `submission.circuit_id`, hardcoded epoch `1`, and lacked row-level `FOR UPDATE` locking on task completion.
- **Correction:**
  - `submit_task` atomically persists an `authorized_task_contexts` row alongside `tasks` using `governance_state.current_epoch` (`FOR SHARE`). Protected submissions require a registered `verification_key_fingerprint` and reject legacy circuits.
  - `verify_proof` and `submit_task_result` join `authorized_task_contexts`, reject mismatched/legacy submitter `circuit_id` overrides, verify `WorkerExecutionReceipt` (required whenever a `TrustRegistry` is active on a `ProtectedHybridPq` task), and recheck `tasks.status` (`FOR UPDATE`), `task_assignments` (`FOR UPDATE`), and `governance_state.current_epoch` (`FOR SHARE`) transactionally before updating `status = 'completed'`.

### F4 — Active-Session Revocation & Bounded Authorization
- **Gap in Phase 4A (`3049f6cae`):** Protected leases lacked subject/audience/service-scope bindings and explicit offline freshness bounds; same-epoch credential revocations did not terminate live sessions.
- **Correction:**
  - `ProtectedSessionLeaseClaims` now binds `subject_node_id`, `audience`, `service_scope`, and `offline_freshness_deadline`.
  - `LocalSessionManager::check_protected_session_status` separates `RevocationFreshnessStatus::FreshLocallyVerified`, `LocallyKnownRevoked`, and `OfflineWindowExpiredPartitioned` (fail-closed once offline validity expires, explicitly acknowledging partitions prevent immediate awareness of remote revocations).
  - `apply_governed_revocation` and gateway `revoke_credential` / `advance_epoch` immediately purge and terminate all active matching sessions within the same epoch.

### F5 — Atomic Governed Peer Synchronization
- **Correction:** `LocalSessionManager::import_protected_peer_sync` validates peer signature, replay state, all `GovernedCredentialAction`s (`Admit`, `Replace`, `Revoke`), all policy versions, and `StructuredEgressPolicy` translations against staged clones before swapping state atomically. Failed items leave zero partial mutations; exact duplicate deliveries return `Ok(0)` idempotently after stateless peer signature verification.

### F6 — Structured Telecommunications Policy Enforcement
- **Correction:** Created `crates/ambient-node/src/policy_enforcement.rs` replacing string `starts_with` matching in protected paths with `parse_endpoint` (rejecting `@` userinfo, path/query tails, port 0), DNS label normalization (`normalize_domain`), `EgressRule::{ExactHost, DomainBoundary, IpCidr}` with explicit ports/protocols, `deny_cidrs` (`default_ssrf_deny_cidrs()`), and live DNS resolution filtering via `tokio::net::lookup_host` + `validate_resolved_addrs` prior to upstream `TcpStream::connect`.

### F7 — Persistent Governance and Restart Safety
- **Correction:**
  - Centralized PostgreSQL state: `20261216000000_phase4b_governance_persistence.sql` persists public credentials, roles/permissions, epoch state, replay entries, trusted public VKs, immutable `authorized_task_contexts`, and `worker_execution_receipts`. No private keys are stored. `persist_governance_registry` rejects snapshots regressing below persisted `min_epoch_hwm` or `(current_epoch, checkpoint_seq)`. `load_persisted_governance` restores state across process restarts.
  - Offline node state: `PersistentOfflineGovernanceStore` writes hybrid-signed `AuthenticatedGovernanceSnapshot` + policies + `applied_sync_digests` via atomic write-rename alongside a monotonic `(min_epoch, min_checkpoint_seq)` high-water mark file rejecting rollback.
  - Residual checkpoint assumption: Both high-water marks prevent accidental/snapshot-restore downgrades against intact storage; an attacker with full local disk/DB superuser write access who deletes or edits both the DB/HWM file and restores old dumps could still roll back state unless backed by external write-once checkpoints or HSM counters.
