# Phase 4C — Runtime Enforcement Correspondence (R1–R3)

**Code Candidate Commit:** `f5b81c1fce3deb5fcbd8d0810ae29db267fab218`  
**Prior Audit Findings Resolved:** R1 (Startup & Deployment Integration), R2 (Mandatory Protected Authorization), R3 (Transactional & Temporal Safety)

---

## 1. Objective

Phase 4B identified three structural gaps (R1–R3) between unit-tested cryptographic/governance libraries and real process entry points (`api-server`, `ambient-vcp-cli`, `ambient-node`). Phase 4C establishes fail-closed source-to-runtime correspondence at actual production enforcement boundaries without altering non-protected test ergonomics unless protected mode is configured.

---

## 2. Finding R1 — Startup and Deployment Integration

- **Security Property:** Protected deployments (`AMBIENT_PROTECTED_MODE=true|1|yes` or `ambient-vcp gateway --protected`) must load persisted governance state on startup, initialize protected gateway/proxy components strictly from validated governance state, and refuse startup or fallback to legacy authorization when governance state is absent, corrupted, or inconsistent.
- **Assumptions:** Operators enable protected mode explicitly via `AMBIENT_PROTECTED_MODE` (server) or `--protected` / `--governance-dir` (CLI gateway).
- **Authoritative Enforcement Boundaries & Implementation Paths:**
  - Server startup: `crates/api-server/src/main.rs` invokes `AppState::bootstrap_protected_startup()` ([state.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/api-server/src/state.rs#L164)) unconditionally after `AppState` construction and fails process boot (`exit(1)` via returned `Err`) on corrupt or missing protected state.
  - `AppState::protected_mode_from_env()` / `is_protected_mode()` ([state.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/api-server/src/state.rs#L138-L154)): Parses `AMBIENT_PROTECTED_MODE`.
  - Startup validation invariants inside `bootstrap_protected_startup()`:
    1. If `db` is present, loads persisted `governance_state`, `governance_credentials`, `trusted_verifier_keys`, and `governance_replay_guard`.
    2. Rejects startup if persisted governance credentials exist while `governance_state` row is absent (partial/corrupt DB state).
    3. Rejects startup if a persisted VK fingerprint exists and disagrees with the in-memory configured `TrustedVerificationKeyStore` active VK fingerprint.
    4. When `protected_mode == true`, requires: live `db` (`DATABASE_URL`), initialized `TrustRegistry`, and non-empty `TrustedVerificationKeyStore` (`is_empty()` fails closed).
    5. When `db` bootstrap succeeds on empty initial seed (`dependency_graph_json = '{}'` in migration `20261216000000`), `#[serde(default)]` on `DependencyGraph::edges` allows valid baseline initialization without panicking.
  - CLI gateway integration (`crates/cli/src/main.rs`):
    - Added `--protected`, `--governance-dir`, `--gateway-id`, `--proxy-listen` to `Commands::Gateway`, extracted testable helper `initialize_gateway_components` ([main.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/cli/src/main.rs#L254)).
    - Forbids combining `--protected` with legacy `--sessions-file` fallback (`"Protected gateway mode forbids legacy --sessions-file fallback"`).
    - Requires persisted governance bundle under `--governance-dir`; rejects missing, unreadable, or corrupt JSON/PQ bundles before launching proxy or relay listeners.
- **Verification Witnesses & Observed Results (`f5b81c1`):**
  - **API Server DB Test:** `test_phase4c_r1_r2_r3_protected_startup_same_epoch_revocation_and_crash_replay_safety` (`integration_test` `30/30` local & hosted DB CI).
  - **CLI Gateway Test:** `protected_cli_gateway_rejects_missing_or_corrupt_governance_and_initializes_protected_mode` (`ambient-vcp-cli` `1/1` local & hosted Core CI).
  - **Docker Runtime Smoke:** Hosted CI `Docker Image Build, Startup & Health Check` (`153870639754`) applied SQL migrations, booted `api-server`, and passed `wget` `/api/v1/health` (`{"status":"healthy","version":"4.0.0",...}`).
- **Residual Limitations:** When `AMBIENT_PROTECTED_MODE` and `--protected` are both unset (explicit opt-out / development default), `bootstrap_protected_startup()` still skips strict protected requirements if no `db` is attached, preserving standalone smoke tests.

---

## 3. Finding R2 — Mandatory Protected Authorization

- **Security Property:** Every protected task submission, ZK proof verification, and task finalization MUST carry valid hybrid Ed25519 + ML-DSA-65 authorization, an authentic `WorkerExecutionReceipt` from an active non-revoked credential in the authoritative current epoch, and an authoritative `TrustedVerificationKeyStore` check. Caller-supplied payloads/metadata cannot expand authority or downgrade `ProtectedHybridPq` tasks to `LegacyClassical`.
- **Assumptions:** Trusted verification keys and root authorities are provisioned into PostgreSQL / `TrustRegistry` before protected tasks execute.
- **Authoritative Enforcement Boundaries & Implementation Paths:**
  - `AppState::current_governance_epoch()` ([state.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/api-server/src/state.rs#L295)): Eliminated unconditional fallback to epoch `1`. Returns explicit error (`StatusCode::SERVICE_UNAVAILABLE` / `INTERNAL_SERVER_ERROR`) when governance state is missing in `protected_mode` or DB-backed mode, and `verify_proof` propagates errors (`?`) rather than swallowing into epoch `1`.
  - `AppState::submit_task` & `AppState::verify_proof` (`crates/api-server/src/state.rs`):
    - Reject `LegacyClassical` authorization profile whenever `is_protected_mode()` is enabled.
    - Require initialized `authorized_task_contexts` store for context-bound ZK proof verification (`api_verify_proof_rejects_when_no_task_context_store_configured` confirmed).
  - `AppState::submit_task_result` ([state.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/api-server/src/state.rs#L3521)):
    - **Removed bypass (`&& self.trust_registry.read().await.is_some()`):** Protected tasks previously skipped `WorkerExecutionReceipt` validation if `trust_registry` was `None`. Now every `ProtectedHybridPq` task unconditionally requires BOTH an active `TrustRegistry` AND a verified `WorkerExecutionReceipt` (`signer_key_id`, `credential_id`, `task_id`, `node_id`, `authorization_epoch`, `result_digest`, PQ/classical signatures).
    - Stateless cryptographic receipt verification executes cleanly via `WorkerExecutionReceipt::verify_against_context_stateless` ([task_commitment.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/trust-governance/src/task_commitment.rs#L263)) before acquiring the SQL transaction.
    - `TrustedVerificationKeyStore::is_empty()` / `len()` ([context_bound.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/zk-prover/src/context_bound.rs)) fail closed if no active Groth16 VK is registered.
- **Verification Witnesses & Observed Results (`f5b81c1`):**
  - `test_phase4b_db_governance_restart_receipts_and_concurrency`: **ok**
  - `test_phase4c_r1_r2_r3_protected_startup_same_epoch_revocation_and_crash_replay_safety`: **ok**
  - `api_context_bound_proof_verification_enforces_task_and_result_binding` & `api_verify_proof_rejects_when_no_task_context_store_configured`: **ok** (`2/2` local & hosted `security-assurance`).
- **Residual Limitations:** Proof/receipt cryptographic latency bounds and DoS rate limits rely on configured `rate_limit` middleware tiers and bounded JSON payload sizing at the HTTP layer (`axum` default limits + API validation).

---

## 4. Finding R3 — Transactional and Temporal Safety

Details of the PostgreSQL row-locked final acceptance transaction, same-epoch credential revocation closure (`revoke_governance_credential` + DB `governance_credentials.revoked` check inside `tx`), replay guard uniqueness, crash recovery, and residual storage assumptions are documented in full in [`TRANSACTIONAL_SAFETY_REPORT.md`](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/docs/qualification/phase4c/TRANSACTIONAL_SAFETY_REPORT.md).
