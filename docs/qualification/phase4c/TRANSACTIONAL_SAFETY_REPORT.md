# Phase 4C — Transactional and Temporal Safety Report (R3 Focus)

**Code Candidate Commit:** `f5b81c1fce3deb5fcbd8d0810ae29db267fab218`  
**Database Integration Verification:** Local PostgreSQL 15 (`32/32` passed) & Hosted CI `database-integration` (`49924226880` / Job `153870639945`, `32/32` passed)

---

## 1. Security Property & Threat Model

- **Security Property:** Task finalization (`submit_task_result`) must enforce atomic or crash-consistent agreement between durable authorization state (`governance_state`, `governance_credentials`, `trusted_verifier_keys`, `governance_replay_guard`) and accepted task completion/reassignment. Specifically:
  1. Same-epoch revocation MUST invalidate pending/in-flight task completion prior to SQL commit.
  2. Duplicate or replayed execution receipts (`(authorization_epoch, signer_key_id, nonce)`) MUST be rejected both concurrently and after full `AppState`/database restart.
  3. Concurrent task completion and state mutations MUST preserve database invariants without partial state divergence.
- **Assumptions:** PostgreSQL transactional ACID durability, MVCC row locking (`FOR UPDATE`, `FOR SHARE`), and schema primary-key/unique constraints (`governance_replay_guard`) operate faithfully over non-compromised storage volumes.
- **Authoritative Enforcement Boundary:**
  - `AppState::submit_task_result` ([state.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/api-server/src/state.rs#L3521)) inside `db.begin() ... tx.commit()`
  - `AppState::revoke_governance_credential` ([state.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/api-server/src/state.rs#L624))
  - In-memory replay & epoch guards (`TrustRegistry::{has_seen_replay, record_replay_nonce}`, [governance.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/trust-governance/src/governance.rs#L798-L806))
  - Schema constraint & persisted tables (`crates/api-server/migrations/20261216000000_phase4b_governance_persistence.sql`)

---

## 2. Final Acceptance Boundary Sequence (Inside PostgreSQL Transaction)

To close time-of-check to time-of-use (TOCTOU) gaps identified during the Phase 4C audit, `submit_task_result` follows this strict ordering:

1. **Pre-Transaction Cryptographic & Structural Checks:**
   - Reject missing `WorkerExecutionReceipt` on `ProtectedHybridPq` tasks (bypass via absent `TrustRegistry` eliminated).
   - Verify receipt payload/task/node bindings and hybrid classical + ML-DSA-65 signatures statelessly via `WorkerExecutionReceipt::verify_against_context_stateless` ([task_commitment.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/trust-governance/src/task_commitment.rs#L263)).
   - Perform fast read-only check on `TrustRegistry::has_seen_replay` before transaction entry.
2. **Authoritative Row-Locked DB Transaction (`let mut tx = db.begin().await?`):**
   - **Lock Task & Assignment:** Lock target `tasks` row (`FOR UPDATE`) and verify `task_assignments` node assignment validity; reject concurrent duplicate finalization (`completed` already set).
   - **Re-Verify Authoritative Epoch:** Query `governance_state` (`FOR SHARE`) and verify `current_epoch == receipt.authorization_epoch`.
   - **Re-Verify Verifier Key Status:** Query `trusted_verifier_keys` (`FOR SHARE`) and verify `active = TRUE` for the context's VK fingerprint.
   - **Re-Verify Credential Revocation & Epoch Bounds (Same-Epoch Race Fix):** Query `governance_credentials` (`FOR SHARE`) on `credential_id` and assert `revoked = FALSE` AND `issued_epoch <= current_epoch <= expires_epoch` (and matching active key identity). Concurrent revocation committed via `revoke_governance_credential` blocks acceptance even inside the identical epoch.
   - **Atomic Replay Claim:** Execute `INSERT INTO governance_replay_guard (authorization_epoch, signer_key_id, nonce, task_id, ...) ON CONFLICT DO NOTHING`; require `rows_affected() == 1`. Any concurrent duplicate or restarted replay fails deterministically with rejection before task status updates.
   - **Commit First, Memory Second:** Update task completion status & disconnect assignments inside `tx`, execute `tx.commit().await?`, and **only after commit succeeds** record replay nonce / terminal task updates into in-memory `TrustRegistry`.

---

## 3. Crash, Restart & Interrupted Persistence Invariants

| Failure / Attack Vector | Implemented Behavior | Witness |
| :--- | :--- | :--- |
| **Partial / Interrupted State Between Credentials & Epoch Row** | `bootstrap_protected_startup()` refuses startup if `governance_credentials` rows exist without a valid `governance_state` row or if VK fingerprints disagree. | `test_phase4c_r1_r2_r3_protected_startup_same_epoch_revocation_and_crash_replay_safety` |
| **Process Crash After DB Commit & Full Restart** | Replayed `(epoch, signer_key_id, nonce)` receipt after DB reload (`bootstrap_protected_startup`) hits persisted `governance_replay_guard` row both in memory reload and DB `INSERT ... ON CONFLICT DO NOTHING`. | `test_phase4c_r1_r2_r3_...` & `test_phase4b_db_governance_restart_receipts_and_concurrency` |
| **Uncommitted DB Rollback (`tx` Dropped)** | In-memory `TrustRegistry` replay/task caches are untouched until after `tx.commit()`, preventing ghost memory lockouts or spurious state drift on aborted DB transactions. | Code-verified ordering in `crates/api-server/src/state.rs` |
| **Offline Bundle / Rollback HWM Tamper** | `OfflineGovernanceController` verifies `bundle_sha3_256`, `bundle_signature`, audit log hash chain (`verify_chain`), and persistent epoch/bundle high-water mark against rollback attempts. | `phase4b_gateway_continuity_test` (`phase4c_hardening_...` & `atomic_peer_sync_rollback_idempotency_and_persistence_rollback_guard`) |
| **Same-Epoch Revocation Race** | `revoke_governance_credential` atomically sets `revoked = TRUE` in PostgreSQL before returning; `submit_task_result` reads locked `FOR SHARE` row in DB. | `test_phase4c_r1_r2_r3_protected_startup_same_epoch_revocation_and_crash_replay_safety` |
| **Concurrent Protected Load** | Mixed concurrent protected submissions and node registrations maintain task/assignment/governance invariants with zero SQL constraint corruption. | `load_test::concurrent_protected_submissions_and_registrations_preserve_db_invariants` (`1/1` local & hosted) |

---

## 4. Residual Storage & Checkpoint Assumptions

- **Storage Integrity:** Local PostgreSQL data directories and offline JSON governance/audit-queue files (`--governance-dir`) do not protect against privileged host root tampering with disk blocks while offline unless external hardware attestation / encrypted authenticated filesystems are used.
- **Clock Monotonicity:** Offline credential lease expiration windows rely on monotonic wall-clock bounds between peer sync checkpoints; clock-skew attacks by compromised host NTP remain governed by epoch replacement and revocation synchronization.
