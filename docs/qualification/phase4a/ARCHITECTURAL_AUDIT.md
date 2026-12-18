# Phase 4A Architectural Audit — Ambient AI + VCP (`v3.2.0` Baseline)

> **Historical Phase 4A record:** The historical CI configuration described below is retained for context. The verified checkpoint `5a4a1d3cce52896f5379a4630d5786a3cc752030` uses the current pinned toolchain, committed lockfile, and WasmEdge 0.13.5 setup; see [CI qualification](../phase4c/CI_QUALIFICATION.md).

**Baseline Branch:** `main`  
**Baseline Commit:** `92b641d3b7164f39e9f94bc192880145eab283dd`  
**Development Branch:** `feat/v4-resilient-infrastructure`  
**Audit Scope:** Workspace structure, trust authorities, authorization boundaries, peer synchronization, proof verification, gateway/relay enforcement, and documentation-vs-executable gaps.

---

## 1. Workspace Topology & CI Baseline

The workspace at baseline (`Cargo.toml`, `version = "3.2.0"`, `edition = "2021"`) comprises eight member crates:
- `crates/ambient-node`: node identity, telemetry/reputation, offline lease & peer-policy cache (`src/offline.rs`), data-plane gateway & HTTP CONNECT proxy (`src/gateway.rs`), multi-backhaul connectivity (`src/connectivity/`), AILEE integration (`src/ailee_integration.rs`).
- `crates/mesh-coordinator`: node registry (`src/registry.rs`), peer relay routing (`src/peer_routing.rs`), task assignment (`src/assignment.rs`), reward settlement (`src/settlement.rs`), coordinator proof check (`src/lib.rs`).
- `crates/zk-prover`: Groth16/BN254 R1CS prover and verifier (`src/prover.rs`, `src/verifier.rs`) using `ark-groth16`/`ark-bn254` v0.5.
- `crates/wasm-engine`: WasmEdge execution wrapper with optional `wasm-runtime` feature (`default = []`).
- `crates/ailee-trust-layer`: multi-model trust scoring and output selection (heuristic Jaccard/keyword stubs in `src/trust.rs`).
- `crates/federated-learning`: FedAvg aggregation and privacy-budget tracking.
- `crates/api-server`: Axum HTTP API, PostgreSQL (`sqlx` 0.7) persistence, JWT/API-key/refresh-token auth, task lifecycle, proof verification endpoints (`src/lib.rs`, `src/state.rs`, `src/auth.rs`, `src/models.rs`).
- `crates/cli`: CLI entrypoint (`ambient-vcp`).

`.github/workflows/ci.yml` defines three jobs triggered on `push`/`pull_request` to `main`:
1. Historical `Test`: installed WasmEdge 0.13.4 on `ubuntu-latest`, ran `cargo test --verbose --all`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --all -- --check`.
2. `Build`: builds `target/release/ambient-vcp`.
3. `Migrations`: boots PostgreSQL 16 and runs `cargo test -p api-server --test migration_sql_smoke -- --nocapture`.

---

## 2. Trust Authorities, Enforcement Points, and Shared Dependencies

| Role / Component | Baseline Location | Baseline Mechanism | Audit Finding |
|---|---|---|---|
| **Offline Session Authority** | `crates/ambient-node/src/offline.rs` (`SessionLease`, `LocalPolicyCache`) | Classical Ed25519 (`ring::signature::ED25519`) over `serde_json::to_vec(&claims)` | No PQ witness; no algorithm ID; no domain separator; no authorization epoch; no replay nonce; no binding to `EgressPolicy` contents (only `egress_policy_id`). |
| **Peer Policy Sync Authority** | `crates/ambient-node/src/offline.rs` (`PeerPolicySyncMessage`, `import_peer_sync`) | Checks SHA3-256 `content_hash` and Ed25519 `signer_public_key` against `cache.verification_keys.values()` | **Critical flaw:** Any trusted session verification key could sign `PeerPolicySyncMessage`; `import_peer_sync` unconditionally inserted all unseen `msg.verification_keys` into `cache.verification_keys` without independent governance authorization; non-length-prefixed hash input concatenation. |
| **Data-Plane Gateway Enforcement** | `crates/ambient-node/src/gateway.rs` (`DataPlaneGateway`, `HttpConnectProxy`) | Cleartext `session_token` equality + expiry + allowlist domain matching | Token-bearing relay enforcement; no cryptographic signature check at gateway boundary itself (tokens provisioned via control plane / session file). |
| **Coordinator Proof Verifier** | `crates/mesh-coordinator/src/lib.rs` (`MeshCoordinator::verify_result`) | Checks optional `result.proof == proof.proof_data` and calls `verifier.verify_proof(proof, &proof.public_inputs)` | **Critical flaw:** Blindly trusted `proof.public_inputs` supplied by the proof submitter; did not look up an authorized `Task`, check `task_id`, `wasm_call`, `output`, `circuit_id`, `proof_system`, or epoch. |
| **ZK Prover / Verifier** | `crates/zk-prover/src/prover.rs`, `verifier.rs` | `ExecutionTraceCircuit` (Groth16/BN254, deterministic seed `0` setup) | Public inputs are only `(module_hash, input_hash)`. `output_hash`, `execution_time`, `gas_used` are private witnesses with a no-op constraint `let _ = &module_hash_var + &input_hash_var + &output_hash_var;`. Does NOT bind outputs or arithmetize WASM execution. |
| **API Server Proof Acceptance** | `crates/api-server/src/state.rs` (`verify_proof`, `submit_task_result`, `complete_task_if_running`) | `verify_proof` verified caller-supplied `(proof_data, public_inputs)` against `ZKVerifier::default()` without DB task lookup; `submit_task_result` verified caller-supplied `public_inputs` without comparing against `tasks.wasm_module`, `tasks.inputs`, or `submission.result`; `complete_task_if_running` did not check `require_proof`. | Allowed proof substitution from unrelated tasks, ignored task inputs/results, and allowed synthetic timeout completion on `require_proof` tasks. |
| **AILEE Trust Layer** | `crates/ailee-trust-layer/src/trust.rs` | Word-level Jaccard similarity and substring safety check | Explicitly marked `STUB IMPLEMENTATION` in source docstrings; non-cryptographic heuristic. |

---

## 3. Documented Capabilities vs. Executable Functionality

1. **`docs/ZK_PROOFS.md` vs. `crates/zk-prover/src/prover.rs`:**
   - *Documented:* Claims "Simple integrity check: output is derived from inputs", "Soundness: If proof verifies, the computation was performed correctly", and "Trusted setup handled by library (universal)".
   - *Executable reality:* `ExecutionTraceCircuit` allocates `output_hash_var` as a private witness and evaluates `let _ = &module_hash_var + &input_hash_var + &output_hash_var;` without enforcing any equality or WASM execution constraint, and uses `Groth16::circuit_specific_setup` with deterministic seed `0`. Groth16/BN254 is also classical (not post-quantum secure).
2. **`docs/SECURITY_REPORT.md` vs. `crates/api-server/src/state.rs` & `crates/mesh-coordinator/src/lib.rs`:**
   - *Documented:* Claims "Real ZK Proof Verification using Groth16/BN254" with "Verification Integrity: CRYPTOGRAPHIC".
   - *Executable reality:* Both `MeshCoordinator::verify_result` and `AppState::verify_proof`/`submit_task_result` verified whatever `public_inputs` the caller supplied, failing to bind proofs to the authorized task's module, inputs, or result.
3. **`crates/ambient-node/src/offline.rs` Peer Sync:**
   - *Documented:* Described as "non-destructive" merge ensuring a compromised peer cannot overwrite existing policies.
   - *Executable reality:* Any key in `verification_keys` could introduce brand-new `verification_keys` and new `egress_policies` to peers lacking those keys.
4. **Platform-specific connectivity test (`crates/ambient-node/src/connectivity/backhaul/discovery.rs`):**
   - On non-Linux hosts (macOS), `InterfaceDiscovery::discover_interfaces` logs a warning and returns `Ok(())` without populating mock interfaces, causing `test_interface_discovery` to fail locally (`125 passed; 1 failed` in `ambient-node --lib`) and leaving two `#[cfg(target_os = "linux")]`-only items unused under `clippy` on macOS.

---

## 4. Shared Dependencies & Single-Root Failure Risks

- **Cryptographic key-role collapse:** Baseline `LocalPolicyCache.verification_keys` conflated session lease verification keys, peer sync signers, and trust-root admission.
- **Deterministic test setup keys:** `ZKProver::default()` and `ContextBoundProofProver::setup_for_testing()` use fixed RNG seeds; production deployments require ceremony-generated keys (`ZKProver::new` / `ContextBoundProofVerifier::new`).
- **Dual signature co-location risk:** Pairing `Ed25519` and `ML-DSA-65` mitigates classical discrete-log cryptanalysis (`Q`), **not** shared host, administrative, KMS, or software supply-chain compromise. These must be tracked explicitly via `trust_governance::DependencyGraph` (`cl(R_A) ∩ cl(R_B) = ∅`).
