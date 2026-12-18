# Phase 4C — Dependency Advisory Disposition

**Verified checkpoint:** `5a4a1d3cce52896f5379a4630d5786a3cc752030` ([CI run 758](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/50317883779))
**Historical candidate:** `f5b81c1fce3deb5fcbd8d0810ae29db267fab218`
**Prior Baseline Commit (18 CVEs):** `3d3733b52e269197f17368bfa3c44f66f3951fa5` (CI Run `49913413490`)  
**Checkpoint scanner:** `cargo-audit 0.23.0`; run 758 scanned 424 locked packages and reported four allowed unmaintained warnings.
**Historical failed supply-chain execution:** CI Run [`49924226880`](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/49924226880/job/153870640325)

---

## Current disposition at run 758

The repository patches `wasmedge-sys@0.17.5` through `[patch.crates-io]` to `vendor/wasmedge-sys`. The patch removes its obsolete `reqwest@0.11` build downloader and rejects the `standalone` feature at compile time; native WasmEdge 0.13.5 is installed with SHA-256 verification. The committed lockfile contains `reqwest@0.12.28` and does not contain `reqwest@0.11.27` or `rustls-pemfile@1.0.4`. The eight historical advisories therefore no longer enter through the old downloader path. Maintain the local patch and upstream provenance, and reassess future advisories.

[Supply-chain job 155212668974](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/50317883779/job/155212668974) passed `cargo audit --file Cargo.lock`, cargo-deny, SBOM generation/upload and workflow hygiene. Cargo-audit emitted four allowed unmaintained warnings: `chrono@0.4.46`, `derivative@2.2.0`, `paste@1.0.15`, and `proc-macro-error@1.0.4`. The current `deny.toml` separately contains an ignore for `RUSTSEC-2026-0543` (chrono unmaintained); the cargo-deny log indicates that advisory was not encountered in its active graph. This is not an ignore for the eight historical vulnerabilities. Cargo-deny also emits duplicate-version warnings. The scan's result is bounded by its lockfile, configuration and advisory database at that run.

The following detailed ledger describes the **historical `f5b81c1` state**. Its eight-advisory failure, old package graph, warning count, and proposed author decision are preserved as history; they do not describe the verified checkpoint.

## 1. Security Property & Policy Commitment (historical)

- **Security Property:** Eliminate all remediable known vulnerabilities in `Cargo.lock` across runtime, optional, and build-time dependency graphs without using blanket advisory exclusions, scanner suppression, feature hiding, or license policy weakening (`deny.toml`).
- **Assumptions:** RustSec advisory metadata (`advisory-db`) accurately catalogs published vulnerabilities across resolved `Cargo.lock` entries.
- **Authoritative Enforcement Boundary:** Locked workspace dependency resolution (`Cargo.toml`, `Cargo.lock`) verified by `.github/workflows/supply-chain.yml` (`cargo audit --file Cargo.lock` and `cargo deny check --locked`).
- **Verification Witnesses:**
  - Baseline failure ledger: Hosted CI Run `49913413490` (`18 vulnerabilities found`, `5 allowed warnings`).
  - Post-remediation ledger: Local `~/.cargo/bin/cargo-audit audit --file Cargo.lock` & Hosted CI Run `49924226880` (`8 vulnerabilities found`, `5 allowed warnings`, `AUDIT_EXIT=1`).

---

## 2. Disposition of All 18 Baseline Security Advisories

### 2.1 Remediated Advisories (10 of 18 Eliminated)

| # | Advisory ID | Affected Crate & Old Version | Introducing Workspace Path (Checkpoint `3d3733b`) | Corrective Action & Resulting Version (`f5b81c1`) | Verification Witness |
| :--- | :--- | :--- | :--- | :--- | :--- |
| 1 | `RUSTSEC-2026-0367` | `zip@0.6.6` (CVSS 7.3) | `api-server` -> `utoipa-swagger-ui@6.0` -> `zip@0.6.6` (`build`) | Removed unused dead dependency `utoipa-swagger-ui = "6.0"` from `crates/api-server/Cargo.toml` (`/swagger-ui` serves embedded `assets/swagger.html`) | Absent from `Cargo.lock`; zero hits in `cargo-audit` |
| 2 | `RUSTSEC-2026-0368` | `zip@0.6.6` | Same as above | Same as above | Absent from `Cargo.lock` |
| 3 | `RUSTSEC-2026-0369` | `zip@0.6.6` (CVSS 9.1) | Same as above | Same as above | Absent from `Cargo.lock` |
| 4 | `RUSTSEC-2026-0429` | `zip@0.6.6` (CVSS 7.5) | Same as above | Same as above | Absent from `Cargo.lock` |
| 5 | `RUSTSEC-2026-0545` | `zip@0.6.6` (CVSS 6.5) | Same as above | Same as above | Absent from `Cargo.lock` |
| 6 | `RUSTSEC-2026-0548` | `zip@0.6.6` | Same as above | Same as above | Absent from `Cargo.lock` |
| 7 | `RUSTSEC-2024-0437` | `protobuf@2.28.0` | `api-server` -> `prometheus@0.13` -> `protobuf@2.28.0` | Upgraded workspace & `api-server` `prometheus` `"0.13"` -> `"0.14"` (`protobuf@3.7.2`) | Absent from `cargo-audit`; `api-server --lib` (`45/45`) & metrics middleware pass |
| 8 | `RUSTSEC-2025-0055` | `tracing-subscriber@0.2.25` | `zk-prover` -> `ark-*@0.5` -> `tracing-subscriber@0.2.25` | Upgraded `ark-*` (`ark-ff`, `ark-ec`, `ark-bn254`, `ark-groth16`, `ark-relations`, `ark-r1cs-std`, `ark-crypto-primitives`, `ark-snark`, `ark-serialize`, `ark-std`) `"0.5"` -> `"0.6"` / `"0.6.1"`; updated `ark_relations::r1cs` -> `ark_relations::gr1cs` | `zk-prover` (`9/9`) & hosted `security-assurance` pass; resolved `tracing-subscriber@0.3.24` |
| 9 | `RUSTSEC-2023-0071` | `rsa@0.9.10` (CVSS 5.9, Marvin Attack) | `api-server` -> `sqlx@0.8.6` (default meta-crate) -> `sqlx-mysql@0.8.6` -> `rsa@0.9.10` | Replaced `sqlx` meta-crate with PostgreSQL-only `sqlx-core@0.8` + `sqlx-postgres@0.8` (`pub mod sqlx` facade in `crates/api-server/src/lib.rs`) | `sqlx-mysql` and `rsa` completely absent from `Cargo.lock`; `database-integration` (`32/32`) passes |
| 10 | `RUSTSEC-2026-0459` | `libsqlite3-sys@0.30.1` (CVSS 6.8) | `api-server` -> `sqlx@0.8.6` (default meta-crate) -> `sqlx-sqlite@0.8.6` -> `libsqlite3-sys@0.30.1` | Same PostgreSQL-only split (`sqlx-core@0.8` + `sqlx-postgres@0.8`) | `sqlx-sqlite` and `libsqlite3-sys` completely absent from `Cargo.lock` |

**Runtime HTTP Client Upgrade (Additional Remediation):**
- Upgraded `crates/ambient-node/Cargo.toml` `reqwest` `"0.11"` -> `{ version = "0.12", default-features = false, features = ["json", "rustls-tls"] }`, resolving `reqwest@0.12.28`, `h2@0.4.21`, `rustls@0.23.49`, `rustls-webpki@0.103.17`, and `webpki-roots@1.0.12` (`ring` TLS backend).
- `reqwest@0.13` was intentionally NOT adopted because its default TLS crypto provider pulls `aws-lc-sys`, whose `MIT-0` license violates the repository's `deny.toml` SPDX allowlist without modifying policy gates.

---

### 2.2 Historical Remaining Upstream Advisories (8 of 18 Blocked the Historical Gate)

At historical checkpoint `f5b81c1`, all 8 remaining advisories in its lockfile traced to a **single upstream build dependency**:

```text
wasm-engine v4.0.0
  └── wasmedge-sdk v0.13.2
        └── wasmedge-sys v0.17.5
              └── [build-dependencies] reqwest v0.11.27 (optional, gated on `standalone` feature)
                    ├── h2 v0.3.27
                    ├── hyper-rustls v0.24.2 -> rustls v0.21.12 -> rustls-webpki v0.101.7
                    ├── tokio-rustls v0.24.1 -> rustls v0.21.12
                    └── webpki-roots v0.25.4
```

| # | Advisory ID | Crate & Version | Summary / Severity | Upstream Blocker & Threat-Model Applicability |
| :--- | :--- | :--- | :--- | :--- |
| 11 | `RUSTSEC-2026-0258` | `h2@0.3.27` | Unbounded empty `DATA` frames | Pulled solely by `wasmedge-sys@0.17.5` optional `[build-dependencies] reqwest@0.11.27`; **not linked into any runtime binary or default/wasm-runtime build** (`cargo tree --locked -i reqwest@0.11.27` errors as absent in default builds; `build_standalone.rs` only runs when `cfg!(feature = "standalone")`, which is disabled). |
| 12 | `RUSTSEC-2026-0346` | `rustls@0.21.12` | `Debug` impls for client session values expose TLS secrets (CVSS 4.0 Medium) | Same path & non-applicability (`standalone` build feature disabled; CI & `Dockerfile` install WasmEdge `0.13.5` natively with SHA-256 checksum). |
| 13 | `RUSTSEC-2026-0349` | `rustls@0.21.12` | Unauthenticated ServerHello can downgrade later connections (CVSS 3.7 Low) | Same path & non-applicability. |
| 14 | `RUSTSEC-2026-0098` | `rustls-webpki@0.101.7` | Name constraints for URI names incorrectly accepted | Same path & non-applicability. |
| 15 | `RUSTSEC-2026-0099` | `rustls-webpki@0.101.7` | Name constraints accepted for wildcard certificates | Same path & non-applicability. |
| 16 | `RUSTSEC-2026-0104` | `rustls-webpki@0.101.7` | Reachable panic in CRL parsing | Same path & non-applicability. |
| 17 | `RUSTSEC-2026-0382` | `rustls-webpki@0.101.7` | Certificate verification may accept distrusted intermediates | Same path & non-applicability. |
| 18 | `RUSTSEC-2026-0381` | `webpki-roots@0.25.4` | Bundled root certs allow trust in distrusted emSign intermediates | Same path & non-applicability. |

**Why Upstream Upgrade Could Not Eliminate These 8 CVEs:**
1. WasmEdge runtime C SDK compatibility in this repository is pinned to **WasmEdge `0.13.5`**, which binds cleanly to **`wasmedge-sdk@0.13.2` / `wasmedge-sys@0.17.5`**.
2. Even inspecting newer upstream `wasmedge-sys` releases up through `wasmedge-sys@0.21.1` / `wasmedge-sdk@0.17.1`, `wasmedge-sys/Cargo.toml` continues to declare `[build-dependencies.reqwest] version = "0.11"`, causing Cargo lockfile resolution (`Cargo.lock`) to include `reqwest@0.11.27` regardless of enabled features.
3. Eliminating these 8 entries from `Cargo.lock` would require forking/patching `wasmedge-sys` or writing custom raw C FFI bindings against `libwasmedge.so`, which constitutes a disproportionate architectural change.

**Historical disposition:** At `f5b81c1`, no vulnerability exception was applied and the gate failed in run `49924226880`; the patch described in the current disposition later removed the old dependency path. No FFI replacement or exception to the eight historical advisories was used.

---

## 3. Historical Unmaintained Crate Warnings (`f5b81c1`)

At that historical checkpoint `cargo-audit 0.23.0` reported 5 `unmaintained` warnings (exit status `0` unless vulnerabilities exist):

| Advisory ID | Crate & Version | Direct / Transitive Parent (`Cargo.lock`) | Applicability & Risk |
| :--- | :--- | :--- | :--- |
| `RUSTSEC-2026-0543` | `chrono@0.4.46` | `ambient-node`, `api-server`, `sqlx-core@0.8.6`, `sqlx-postgres@0.8.6`, `serde_with@3.25.0` | Widely deployed date/time crate in active SQLx ecosystem; no functional defect observed; migration to `time` or `jiff` requires SQLx coordinate change. |
| `RUSTSEC-2024-0388` | `derivative@2.2.0` | `ark-crypto-primitives@0.6.1` | Proc-macro compile-time codegen only; not executed at runtime. |
| `RUSTSEC-2024-0436` | `paste@1.0.15` | `wasmedge-sys@0.17.5` (Note: `ark-ff@0.6` upgrade removed `paste` from ZK path) | Proc-macro compile-time codegen in `wasmedge-sys` FFI wrappers. |
| `RUSTSEC-2024-0370` | `proc-macro-error@1.0.4` | `utoipa-gen@4.3.1` | Proc-macro compile-time codegen for OpenAPI schema attributes only. |
| `RUSTSEC-2025-0134` | `rustls-pemfile@1.0.4` | `reqwest@0.11.27` (under `wasmedge-sys@0.17.5`) | Unused optional build-dependency path (`standalone` feature disabled). |
