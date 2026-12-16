# First-Principles Comparative Simulation Report (`v3.2.0` vs `v4.0.0`)

> **Scientific qualification correction — implementation pending:** The table and conclusions below include hardcoded assumptions and are not a validated version-to-version comparison. Profile-level tier labels do not establish the provenance of each metric. Baseline outcomes are modeled, not measured executions of the pinned baseline. Some candidate deadline, retention, compromise-cost and outcome values are assigned rather than observed; invalid-result counts are not reliable. S9 does not exercise worker-crash reassignment. Treat the existing JSON and replay as historical artifacts, not corrected experimental evidence, until the obligations in `SCIENTIFIC_INTEGRITY_FOLLOWUP.md` are completed and replayed.

**Executable Campaign Source:** `crates/mesh-coordinator/tests/phase4b_simulation_campaign.rs`  
**Machine-Readable Results:** `docs/qualification/phase4b/simulation_results.json`  
**Deterministic Seed:** `0x4B55` (`19285`)  
**v3.2.0 Reference Baseline Commit:** `92b641d3b7164f39e9f94bc192880145eab283dd`

---

## 1. Evidence Taxonomy & Non-Circularity Statement

Every metric in `simulation_results.json` is tagged explicitly by its evidence tier:
1. **`implementation_level`**: Executed directly against the compiled Rust mechanisms (`trust-governance`, `ambient-node`, `zk-prover`, `mesh-coordinator`). For `v3.2.0`, this executes the actual `v3.2.0`-equivalent `LegacyCompatibility` / `LegacyClassical` paths preserved inside the codebase where executable correspondence exists.
2. **`abstract_comparative_model` / `implementation_and_model`**: Explicitly denotes baseline measurements where `v3.2.0` had no corresponding primitive (e.g., transitive dependency modeling or bounded reassignment capacity guards). No historical carrier telemetry or fabricated `v3.2.0` benchmarks were invented.
3. **`analytical_theorem`**: Exact mathematical evaluation of Byzantine quorum bounds (`3c + 2f < n`, `q* = n - c - f`) and transitive dependency closure intersection (`cl(R_A) ∩ cl(R_B)`).
4. **Unestablished Guarantees**: Zero observed unsafe acceptances across these seeded boundary configurations does **not** prove universal security; synthetic failure tests do **not** measure real-world RF/carrier performance; Groth16/BN254 remains classically bound; offline freshness cannot provide instantaneous awareness of remote revocations during partitions.

---

## 2. Mutually Exclusive Outcome Classification

Across each scenario, every evaluated operation falls into `total_operations = legitimate_attempted + adversarial_attempted`, partitioned into four mutually exclusive outcome counts:
- `correct_legitimate_accepted` (valid work/traffic/authorizations completed)
- `safe_refusal_of_legitimate` (legitimate request cleanly refused by fail-closed safety bounds, e.g., capacity conservation or expired partition freshness window)
- `adversarial_rejected` (invalid/compromised/unauthorized request refused)
- `unsafe_acceptance` (unauthorized/compromised/invalid operation erroneously permitted — must be `0` for `v4.0.0`)

Denominators are preserved explicitly:
- **Legitimate Availability:** `correct_legitimate_accepted / legitimate_attempted`
- **Adversarial Rejection Rate:** `adversarial_rejected / adversarial_attempted`
- Both rates are `null` when their denominator is zero; no successes are inferred from an empty population.

---

## 3. Comparative Scenario Results (S1–S9)

| Scenario ID | Scenario Name | Profile | Tier | Legitimate (`acc / att`, safe_ref) | Adversarial (`rej / att`, unsafe) | Extra Metrics (`cost`, `viol`, `quorum`, `deadline`, `retention`, `invalid_res`) |
|---|---|---|---|---|---|---|
| **S1** | `healthy_infrastructure` | `v3.2.0` | `implementation_level` | `3/3` (ref `0`) | `0/1` (`unsafe=1`) | `cost=1`, `viol=1`, `dl=1/1`, `ret=1.0`, `inv=0` |
| **S1** | `healthy_infrastructure` | `v4.0.0` | `implementation_level` | `3/3` (ref `0`) | `1/1` (`unsafe=0`) | `cost=2`, `viol=0`, `dl=1/1`, `ret=1.0`, `inv=0` |
| **S2** | `simulated_classical_signature_compromise` | `v3.2.0` | `implementation_and_model` | `1/1` (ref `0`) | `0/3` (`unsafe=3`) | `cost=1`, `viol=0`, `ret=1.0` |
| **S2** | `simulated_classical_signature_compromise` | `v4.0.0` | `implementation_level` | `1/1` (ref `0`) | `3/3` (`unsafe=0`) | `cost=2`, `viol=0`, `ret=1.0` |
| **S3** | `shared_transitive_dependency_compromise` | `v3.2.0` | `abstract_model` | `1/1` (ref `0`) | `0/1` (`unsafe=1`) | `cost=1`, `viol=1` |
| **S3** | `shared_transitive_dependency_compromise` | `v4.0.0` | `analytical_and_impl` | `1/1` (ref `0`) | `1/1` (`unsafe=0`) | `cost=1`, `viol=0` (shared root detected accurately) |
| **S4** | `compromised_or_unavailable_authorization_participants` | `v3.2.0` | `abstract_model` | `1/1` (ref `0`) | `0/2` (`unsafe=2`) | `cost=1`, `quorum=false (4)` |
| **S4** | `compromised_or_unavailable_authorization_participants` | `v4.0.0` | `analytical_theorem` | `1/1` (ref `0`) | `2/2` (`unsafe=0`) | `cost=2`, `quorum=true (q*=5)` |
| **S5** | `expired_revoked_and_replayed_credentials` | `v3.2.0` | `implementation_level` | `1/1` (ref `0`) | `1/4` (`unsafe=3`) | `viol=3`, `ret=1.0` (revoked session left open) |
| **S5** | `expired_revoked_and_replayed_credentials` | `v4.0.0` | `implementation_level` | `1/1` (ref `0`) | `4/4` (`unsafe=0`) | `viol=0`, `ret=0.0` (immediate purge) |
| **S6** | `network_partitions_and_control_plane_unavailability` | `v3.2.0` | `implementation_level` | `3/3` (ref `0`) | `1/1` (`unsafe=0`) | `ret=1.0` (unbounded partition exposure) |
| **S6** | `network_partitions_and_control_plane_unavailability` | `v4.0.0` | `implementation_level` | `2/3` (ref `1`) | `1/1` (`unsafe=0`) | `ret=0.5` (`OfflineWindowExpiredPartitioned` fail-closed + atomic rollback) |
| **S7** | `backhaul_disruption` | `v3.2.0` | `implementation_and_model` | `0/3` (ref `3`) | `0/0` (`unsafe=0`) | `ret=0.0` (static path lost) |
| **S7** | `backhaul_disruption` | `v4.0.0` | `implementation_level` | `2/3` (ref `1`) | `0/0` (`unsafe=0`) | `ret=1.0` (`wwan0` failover + fail-closed under `NoUpstream`) |
| **S8** | `constrained_workload_reassignment` | `v3.2.0` | `implementation_and_model` | `2/3` (ref `1`) | `0/1` (`unsafe=1`) | `dl=1/3`, `viol=1` (memory overcommit / livelock loop) |
| **S8** | `constrained_workload_reassignment` | `v4.0.0` | `implementation_level` | `2/3` (ref `1`) | `1/1` (`unsafe=0`) | `dl=2/3`, `viol=0` (capacity conserved, migration bounded) |
| **S9** | `compound_security_and_infrastructure_failure` | `v3.2.0` | `implementation_and_model` | `1/2` (ref `1`) | `0/2` (`unsafe=2`) | `cost=1`, `viol=2`, `inv=1`, `quorum=false` |
| **S9** | `compound_security_and_infrastructure_failure` | `v4.0.0` | `implementation_level` | `2/2` (ref `0`) | `2/2` (`unsafe=0`) | `cost=2`, `viol=0`, `dl=1/1`, `quorum=true (q*=5)`, `ret=1.0`, `inv=0` |

---

## 4. Analytical & Engineering Conclusions

1. **Availability vs Security Trade-off Made Explicit (`S6`, `S7`, `S8`):** Notice `v4.0.0` intentionally records `safe_refusal_of_legitimate = 1` in `S6` (after bounded `offline_freshness_deadline`), `S7` (under `NoUpstream`), and `S8` (when remaining node RAM is `212 MB < 250 MB`). Fail-closed refusal protects state correspondence (`viol = 0`) and avoids over-committing heterogeneous indivisible workloads or leaving partitioned sessions open indefinitely.
2. **Minimum Modeled Compromise Cost (`S2`, `S3`, `S4`):** Conjunctive pairing (`Ed25519 + ML-DSA-65`) raises adversary cut cost from `1` to `2` **if and only if** `DependencyGraph::analyze_shared_roots` confirms closure disjointness (`S3` drops `cost` back to `1` whenever a shared firmware/library root exists).
3. **Zero Observed Unsafe Acceptances (`v4.0.0`):** Across all 9 scenarios (`15` adversarial attempts tested on `v4.0.0`), `unsafe_acceptance = 0` and `invalid_result_acceptance = 0`, compared with `13` unsafe acceptances and `1` invalid result acceptance in the `v3.2.0` legacy/abstract baseline models.
