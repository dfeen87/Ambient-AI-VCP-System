# Phase 4C — CI Qualification Report

**Code Candidate Commit:** `f5b81c1fce3deb5fcbd8d0810ae29db267fab218`  
**Hosted CI Run URL:** [`https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/49924226880`](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/49924226880)  
**Aggregate Gate Status:** **`failure`** (8 of 10 jobs green; `supply-chain` intentionally kept failing at `cargo-audit` for 8 upstream `wasmedge-sys` build-dependency CVEs, blocking `Qualification Gate`)

---

## 1. Hosted CI Job Breakdown (`49924226880` on `f5b81c1`)

| Hosted CI Job | Job ID | Conclusion | Verified Functionality & Exact Observed Counts |
| :--- | :--- | :--- | :--- |
| **Core Format, Clippy, Unit Tests & Binary Build** | `153870639071` | **success** | `cargo fmt --check`, strict `cargo clippy -- -D warnings`, all non-DB workspace tests & doctests (`362` passed, `0` failed, `0` ignored), locked release binary build + SHA-256 checksum artifact. |
| **Rust Beta Advisory Compatibility Check** | `153870639539` | **success** | Forward compatibility check against Rust beta (`26s`). |
| **resilience-simulation / Deterministic Comparative Simulation & Replay Check** | `153870639600` | **success** | Preliminary Phase 4B `phase4b_simulation_campaign` executed twice (`1` passed + `1` passed) confirming deterministic replay invariance. |
| **runtime-qualification / Native WasmEdge Runtime Qualification** | `153870639741` | **success** | Pinned WasmEdge `0.13.5` + `cargo test -p wasm-engine --features wasm-runtime` (`6` passed, `0` failed, `0` ignored in `2.01s`, exercising positive compute & negative sandbox boundaries). |
| **runtime-qualification / Docker Image Build, Startup & Health Check** | `153870639754` | **success** | Built production Docker image (`Dockerfile`), verified `wget` and WasmEdge shared library, provisioned native PostgreSQL, applied migrations, booted `api-server`, and passed `/api/v1/health` (`{"status":"healthy","version":"4.0.0",...}` on attempt `2`). |
| **database-integration / PostgreSQL Migrations, Governance & Concurrency** | `153870639945` | **success** | Live PostgreSQL migrations + `migration_sql_smoke` (`1` passed) + `integration_test` (`30` passed) + `load_test` (`1` passed) = **`32` passed, `0` failed**. |
| **security-assurance / Adversarial, Mutation & Context-Binding Security Suite** | `153870639975` | **success** | Adversarial governance (`10`), mutation sensitivity (`1`), Groth16 context-binding (`9`), ambient-node offline/gateway (`6 + 6`), coordinator (`3 + 3`), and API proof context (`2`) = **`40` passed, `0` failed**. |
| **runtime-qualification / Protected Gateway, Proxy & Multi-Backhaul Continuity** | `153870640233` | **success** | `ambient-node --lib` (`122` passed), `phase4a_protected_offline_test` (`6` passed), `phase4b_gateway_continuity_test` (`6` passed) = **`134` passed, `0` failed**. |
| **supply-chain / Cargo Audit, Cargo Deny, Workflow Hygiene & SPDX SBOM** | `153870640325` | **failure** | `cargo-audit` reported `8 vulnerabilities found` (all via `wasmedge-sys@0.17.5 -> [build-dependencies] reqwest@0.11.27`), `5 allowed warnings found`, exit `1`. Downstream steps in that job (`cargo-deny`, SPDX SBOM, hygiene check) were skipped by GitHub Actions after `cargo-audit` failed. |
| **Qualification Gate** | `153873700547` | **failure** | Refused to merge/pass due to `supply-chain` failure (no skip/ignore permitted). |

---

## 2. Independent Local Verification on `f5b81c1` (macOS Host)

Observed local verification results run on Darwin / PostgreSQL 15 after `f5b81c1`:

- `cargo fmt --all -- --check`: passed (`exit 0`).
- `cargo clippy --no-deps -p trust-governance -p wasm-engine -p zk-prover -p mesh-coordinator -p api-server -p ambient-vcp-cli -p ailee-trust-layer -p federated-learning --all-targets --locked -- -D warnings`: passed (`exit 0`). *(Note: `ambient-node` lib emits 2 pre-existing `#[cfg(target_os = "linux")]` dead-code/unused-import warnings in `src/connectivity/backhaul/discovery.rs` on macOS only; Ubuntu CI passes full workspace Clippy cleanly.)*
- Workspace non-DB tests + doctests (`--exclude ambient-node --exclude api-server --locked`) and `ambient-vcp-cli` (`1/1`): all passed (`0` failures).
- `ambient-node --lib --locked -- --skip test_interface_discovery`: `121` passed, `0` failed, `1` explicitly skipped (Linux-only netlink `test_interface_discovery`; Ubuntu CI passes all `122/122`).
- `ambient-node` integration tests (`ailee_integration_test` `20`, `feen_test` `12`, `phase4a_protected_offline_test` `6`, `phase4b_gateway_continuity_test` `6`, `simulation_test` `11`): `55` passed, `0` failed.
- `api-server --lib` (`45` passed) and `--test phase4a_proof_context_test` (`2` passed).
- Ephemeral local PostgreSQL 15 (`DATABASE_URL` + `TEST_DATABASE_URL`): `migration_sql_smoke` (`1`), `integration_test` (`30`), `load_test` (`1`) = `32` passed, `0` failed.
- Local `~/.cargo/bin/cargo-audit audit --file Cargo.lock` (`cargo-audit 0.23.0`): `8 vulnerabilities found`, `5 allowed warnings`, `AUDIT_EXIT=1`.

---

## 3. Gate Integrity Attestation

- No tests were ignored (`ignored = 0` across all hosted CI runs).
- No `.audit.toml` exclusions, `--ignore RUSTSEC-*` flags, or `deny.toml` relaxations were added.
- Pinned toolchains (`1.93.1`), `--locked` resolution, SHA-pinned third-party GitHub Actions, SHA-256 WasmEdge download verification, and strict `Qualification Gate` enforcement remain intact.
- Documentation commits affecting only `docs/**` do not alter Rust sources; CI re-execution on the final PR #266 HEAD commit confirms consistent hosted pipeline behavior.
