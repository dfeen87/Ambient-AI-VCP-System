# Phase 4C — Transitive Dependency Analysis

**Code Candidate Commit:** `f5b81c1fce3deb5fcbd8d0810ae29db267fab218`  
**Normative Reference:** Cryptographic Resilience Validation (`6297177b47c4d5ad741f288e2436539fb498a8c7`) — Transitive Dependency Isolation & Minimum Initiating-Root Cut

---

## 1. Dual Scope: Supply-Chain Graph vs. Runtime Trust-Root Topology

Phase 4C evaluates transitive dependencies at two distinct architectural layers:

1. **Software Supply-Chain Graph (`Cargo.lock`, 455 resolved crates):** Whether nominally distinct workspace crates share vulnerable or unmaintained transitive dependencies, or split TLS/crypto stacks.
2. **Protocol Trust-Domain Topology (`trust-governance` / `DependencyGraph`):** Whether nominally disjoint committees or authorization verifiers share a hidden initiating transitive root whose compromise collapses compound resilience below nominal fault thresholds.

---

## 2. Supply-Chain Shared Transitive Dependency Analysis

### 2.1 Shared Crypto, TLS, and Hashing Primitives (Verified in `Cargo.lock`)

| Underlying Shared Primitive | Workspace Callers & Graph Paths | Effect / Significance |
| :--- | :--- | :--- |
| **`ring@0.17.14`** | `rustls@0.23.49` (`reqwest@0.12.28`, `sqlx-core@0.8.6`, `quinn@0.11.12`), `rustls-webpki@0.103.17`, `ambient-node` (direct Ed25519 / HMAC / HKDF) | **Common-mode classical crypto dependency.** If a flaw affects `ring` Ed25519 or X25519/AES-GCM, both classical control-plane authentication and QUIC/HTTPS transport TLS are affected simultaneously. Only post-quantum witness signatures (`pqcrypto-dilithium` / ML-DSA-65) live outside `ring` in an independent C/Rust crate. |
| **`rustls@0.23.49` / `rustls-webpki@0.103.17` / `webpki-roots@1.0.12`** | `sqlx-core@0.8.6` -> PostgreSQL TLS; `ambient-node` -> `reqwest@0.12.28`; `quinn@0.11.12` | Unified runtime TLS stack on patched `rustls@0.23.49` + `webpki-roots@1.0.12`. Note: PostgreSQL TLS via `sqlx-core@0.8.6` uses `webpki-roots@0.26.11 -> webpki-roots@1.0.12` wrapper shim (`Cargo.lock`). |
| **`reqwest@0.11.27` vs `reqwest@0.12.28`** | Only `wasmedge-sys@0.17.5` references `reqwest@0.11.27` (`[build-dependencies]`, `standalone` feature off). `ambient-node` uses `reqwest@0.12.28` exclusively. | Verified via `cargo tree --locked -i reqwest@0.11.27`: `did not match any packages` under default features, and `cargo tree --locked --edges all -p wasm-engine --features wasm-runtime` confirms `wasmedge-sys@0.17.5` is the **sole** parent of `reqwest@0.11.27`, `h2@0.3.27`, `rustls@0.21.12`, `rustls-webpki@0.101.7`, `webpki-roots@0.25.4`, and `rustls-pemfile@1.0.4`. |
| **`sha3` / `blake3` / `ark-*@0.6`** | `zk-prover` (`ark-groth16@0.6.0`, `ark-bn254@0.5.0`/`0.6` family), `trust-governance` (`sha3`, `ed25519`, `pqcrypto`) | Separating `ark-*@0.6` eliminated `tracing-subscriber@0.2.25` and `paste@1.0.15` from `zk-prover`; Groth16 BN254 soundness remains mathematically orthogonal to `ring` Ed25519, though both depend on clean OS CSPRNG (`getrandom`/`rand`). |
| **`sqlx-core@0.8.6` + `sqlx-postgres@0.8.6`** | `api-server` only | Removing the `sqlx` meta-crate severed unneeded transitive edges to `sqlx-mysql` (`rsa@0.9.10`), `sqlx-sqlite` (`libsqlite3-sys@0.30.1`), and C FFI SQLite amalgamation. |

### 2.2 License & Policy Boundary Impact (`deny.toml`)

- Attempting `reqwest@0.13` introduced `aws-lc-sys` (`MIT-0`), which is absent from `deny.toml`'s approved license list (`MIT`, `Apache-2.0`, `BSD-*`, `ISC`, `MPL-2.0`, `Unicode-3.0`, etc.).
- Selecting `reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }` keeps the `ring`-based TLS stack cleanly inside existing license policy without altering `deny.toml`.

---

## 3. Protocol Trust-Domain Transitive Root Isolation (`DependencyGraph`)

- **Security Property:** Compromise of a single shared transitive infrastructure/cryptographic root (CA, shared KMS, shared verifier lineage) MUST collapse the effective independent trust count before evaluating Byzantine feasibility (`3c + 2f < n`), preventing false confidence when nominal verifiers look disjoint.
- **Assumptions:** Operators and governance registries populate `DependencyGraph` edges (`parent -> dependent`) honestly and completely.
- **Authoritative Enforcement Boundary:**
  - `DependencyGraph::minimum_initiating_root_cut` ([governance.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/trust-governance/src/governance.rs#L247))
  - `evaluate_quorum_with_dependencies` ([governance.rs](file:///Users/donfeeney/.gemini/antigravity/scratch/Ambient-AI-VCP-System/crates/trust-governance/src/governance.rs#L515))
  - Note on Serialization Backward Compatibility (`f5b81c1`): Added `#[serde(default)]` to `DependencyGraph::edges` so empty seed objects (`'{}'::jsonb` in initial migration SQL) deserialize cleanly to an empty graph (`edges: []`) instead of crashing protected startup (`missing field edges` observed in Docker CI run `49923262983`).
- **Implementation Hardening Verified:**
  - Rejected invalid configurations (`epoch == 0`, empty entity IDs, inverted quorum bounds, duplicate/self-referential edges) via `GovernanceError::InvalidConfiguration`.
  - Fixed quorum feasibility evaluation to recompute `q_star` on effective independent fault budget `effective_c` after accounting for transitive shared-root compromise (`3c + 2f < n`).
- **Witnesses & Observed Results (`f5b81c1`):**
  - Positive/Negative Witnesses (`crates/trust-governance/tests/adversarial_governance_test.rs`):
    - `shared_transitive_trust_root_detected_even_when_nominal_roots_disjoint`: **ok**
    - `byzantine_quorum_governance_enforces_3c_plus_2f_lt_n_and_shared_root_collapse`: **ok**
    - `phase4c_hardening_quorum_dependency_cut_and_credential_bounds`: **ok**
    - `security_mutation_sensitivity_test::mutation_sensitivity_of_pq_witness_replay_receipt_quorum_and_dependency_guards`: **ok**
- **Residual Limitations:** Automated static binary discovery of shared C/Rust library dependencies across deployed containers is **not** automatically wired into `DependencyGraph`; runtime DAG fidelity remains configuration-dependent. Full exhaustive dependency-cut enumeration against independent reference oracles belongs to **Phase 4D**.
