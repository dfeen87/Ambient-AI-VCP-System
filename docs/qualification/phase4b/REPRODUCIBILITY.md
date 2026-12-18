# Reproducibility & Verification Record (v4.0.0)

> This is a historical environment record; earlier toolchain statements below may be stale. The corrected code and evidence at PR head `5eedfaeb99c4455474c9ce9b32605fd5e32e78db` passed all ten jobs, including the mandatory gate, in [hosted CI run 757](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/50316772666). GitHub tested merge commit `e193cdfa14a074f709f59c80529ab6210eea9219`, whose tree is identical to the PR head tree. The committed canonical digest and both hosted replays were `df2031568d316d25f564c221c2768dd74191920d42291f74d3fb015e5883a0e4`. The follow-up documentation commit does not change that verified code or evidence.

## 1. Toolchain & Environment

- **Rust Compiler:** `rustc 1.93.1 (01f6ddf75 2026-02-11)` (`aarch64-apple-darwin` local qualification host; hosted CI `ubuntu-latest` with `dtolnay/rust-toolchain@stable`)
- **Cargo:** `cargo 1.93.1 (083ac5135 2025-12-15)`
- **Local Live PostgreSQL:** PostgreSQL `15.13` (`/opt/homebrew/opt/postgresql@15/bin`)
- **Hosted CI PostgreSQL:** Ubuntu native `postgresql` + `postgresql-client` installed directly in `.github/workflows/ci.yml` (`Migrations and Live DB Integration` job — remediating the Phase 4A Docker Hub `postgres:16` rate-limit/auth failure from run `49900287061`)
- **Hosted CI WasmEdge:** WasmEdge `0.13.4` (`ubuntu-latest`)

## 2. Dependency Resolution & Lockfile Pinning

Note: Repository `.gitignore` excludes `Cargo.lock` from version control. Exact resolved crate coordinates observed in the active local lockfile (`Cargo.lock` SHA-256: `706f2614551168dfea4f0ec9b6d73166bfc3988f4636e0d92b7495accee13fce`) after bumping workspace version to `4.0.0`:

| Crate / Role | Resolved Package Coordinate |
|---|---|
| Post-quantum ML-DSA-65 | `ml-dsa@0.1.3` (`features = ["zeroize"]`) |
| Classical Ed25519 + CSPRNG | `ring@0.17.14` |
| Domain-separated digest (`SHA3-256`) | `sha3@0.10.9` |
| Proof system (Groth16 / BN254) | `ark-groth16@0.5.0`, `ark-bn254@0.5.0` |
| Database / PostgreSQL migrations | `sqlx@0.8.6` |
| Async runtime & HTTP framework | `tokio@1.54.2`, `axum@0.7.9` |

## 3. Reproducible Commands

```bash
# Formatting check
cargo fmt --all -- --check

# Clippy (warnings denied on core & newly modified crates; see host note below for ambient-node on macOS)
cargo clippy --no-deps -p trust-governance -p zk-prover -p mesh-coordinator -p api-server -p wasm-engine -p federated-learning -p ailee-trust-layer -p ambient-vcp-cli --all-targets -- -D warnings

# Release workspace build
cargo build --release --workspace

# Core & Phase 4A/4B crate tests
cargo test -p trust-governance -p zk-prover -p mesh-coordinator -p wasm-engine -p federated-learning -p ailee-trust-layer -p ambient-vcp-cli
cargo test -p ambient-node --test '*'

# Deterministic first-principles simulation campaign (writes docs/qualification/phase4b/simulation_results.json)
cargo test -p mesh-coordinator --test phase4b_simulation_campaign -- --nocapture

# Live PostgreSQL migration + integration verification
export DATABASE_URL="postgres://postgres@localhost:55434/ambient_vcp_test"
export TEST_DATABASE_URL="postgres://postgres@localhost:55434/ambient_vcp_test"
cargo test -p api-server -- --test-threads=1

# WasmEdge runtime feature test (Linux / CI host with WasmEdge 0.13.4 SDK)
cargo test -p wasm-engine --features wasm-runtime --verbose
```

## 4. Local Observed Results Summary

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
