# Reproducibility & Verification Record (v4.0.0 candidate)

## 1. Verified checkpoint and scope

PR head `5a4a1d3cce52896f5379a4630d5786a3cc752030` passed all ten jobs in [hosted CI run 758](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/50317883779). GitHub checked merge commit `5f5fc2de28a699c135f225b5052032700e988841`, whose tree equals the PR head tree. The earlier local results below are historical, not a fresh execution on that checkpoint. A later documentation-only commit is not that tested commit.

The repository-tracked `rust-toolchain.toml` pins Rust `1.93.1`; run 758 recorded `rustc 1.93.1 (01f6ddf75 2026-02-11)` and `cargo 1.93.1 (083ac5135 2025-12-15)` on Ubuntu. The beta compatibility job is advisory and uses beta rather than the pinned channel. Hosted native runtime tests use checksum-verified WasmEdge `0.13.5`; database qualification provisions native PostgreSQL. Runtime-feature tests need a compatible installed WasmEdge C SDK; database suites need a live PostgreSQL instance. Synthetic network fixtures are not carrier measurements.

## 2. Locked inputs and dependency coordinates

`Cargo.lock` is tracked and locked workspace commands use `--locked`. The run-758 log recorded:

- `Cargo.lock` SHA-256: `d180e08e2c66ac1183e1636c7147a990c5396ea8fea362dfe5ac6f4aadb43902`
- `rust-toolchain.toml` SHA-256: `3b685c1a00755bcc15184ae19c29a9da1c425850f9a8695bc1ab3f879d7a6130`
- Selected locked versions: `ml-dsa@0.1.3`, `ring@0.17.14`, `ark-groth16@0.6.0`, `ark-bn254@0.6.0`, `sqlx-core@0.8.6`, `sqlx-postgres@0.8.6`, `tokio@1.54.2`, `axum@0.7.9`, `reqwest@0.12.28`, and `wasmedge-sdk@0.13.2` with locally patched `wasmedge-sys@0.17.5`.

The lockfile includes 424 packages, not all of which are active in every build. The local WasmEdge patch removes the old `reqwest@0.11.27` build downloader and disables `standalone`. Cargo-audit in run 758 reported four allowed unmaintained warnings; `deny.toml` separately contains a scoped chrono unmaintained-advisory ignore. See [dependency disposition](../phase4c/DEPENDENCY_ADVISORY_DISPOSITION.md).

## 3. Reproducible commands and evidence boundaries

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -p mesh-coordinator --test phase4b_reference_oracles
cargo test --locked -p mesh-coordinator --test phase4b_simulation_campaign -- --nocapture
cargo test --locked -p wasm-engine --features wasm-runtime --verbose
```

The simulation writes `simulation_results.json`. Run 758 compared two replays with the committed JSON after removing `recovery_latency_us`, then hashing Python `json.dumps(..., sort_keys=True)` bytes; all three canonical digests were `df2031568d316d25f564c221c2768dd74191920d42291f74d3fb015e5883a0e4`. Raw file checksums include measured timing and can differ between reruns. For database, Docker, supply-chain, security, and complete gate commands, use the pinned workflow definitions and [CI qualification report](../phase4c/CI_QUALIFICATION.md).

The `v3.2.0` commit is a historical reference; it was not experimentally executed in the comparative campaign. Candidate observations use synthetic fixtures. Assignment feasibility does not establish task completion, and the finite oracles do not establish an unbounded proof.

## 4. Historical Local Results (Earlier Phase 4B Run)

- **`cargo fmt --all -- --check`**: Passed.
- **`cargo clippy --no-deps ... -- -D warnings`** (`trust-governance`, `zk-prover`, `mesh-coordinator`, `api-server`, `wasm-engine`, `federated-learning`, `ailee-trust-layer`, `ambient-vcp-cli`): Passed with 0 warnings.
- **`cargo clippy --no-deps -p ambient-node --all-targets`**: 2 pre-existing warnings on macOS (`not(target_os = "linux")`) in `crates/ambient-node/src/connectivity/backhaul/discovery.rs` (`unused import ConnectivityError`, `dead_code use_mock_interfaces`), 0 warnings in Phase 4A/4B modules.
- **`cargo build --release --workspace`**: Passed (`37.29s`).
- **Workspace Test Execution (observed locally with live PostgreSQL 15.13):**
  - `trust-governance`: `9` passed (`adversarial_governance_test`), `0` failed.
  - `zk-prover`: `9` passed (lib), `0` failed.
  - `mesh-coordinator`: `28` lib + `3` (`phase4a_context_execution_test`) + `2` (`phase4b_reassignment_test`) + `1` (`phase4b_simulation_campaign`) + `10` (`simulation_test`) = `44` passed, `0` failed.
  - `federated-learning`: `11` lib + `7` (`simulation_test`) = `18` passed, `0` failed.
  - `ailee-trust-layer`: `41` passed, `0` failed.
  - `wasm-engine` (default features): `6` passed, `0` failed. (`--features wasm-runtime` deferred to hosted Ubuntu CI because WasmEdge C SDK is absent on macOS host.)
  - `ambient-node`: `121` lib passed / `1` failed on macOS (`connectivity::backhaul::discovery::tests::test_interface_discovery` expects Linux netlink/procfs discovery) + `20` (`ailee_integration_test`) + `12` (`feen_test`) + `6` (`phase4a_protected_offline_test`) + `5` (`phase4b_gateway_continuity_test`) + `11` (`simulation_test`) = `175` passed, `1` macOS host-OS failure.
  - `api-server` (with live PostgreSQL `DATABASE_URL` & `TEST_DATABASE_URL` set): `45` lib + `28` (`integration_test`, `--test-threads=1`) + `1` (`load_test`) + `1` (`migration_sql_smoke`) + `2` (`phase4a_proof_context_test`) = `77` passed, `0` failed (`1` pre-existing `#[ignore]` test `test_state_register_node` not run).
