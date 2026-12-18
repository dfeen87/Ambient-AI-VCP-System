# Phase 4B Simulation Qualification Report

The historical v3.2.0 commit was not executed. All baseline outcomes below are modeled assumptions, not measurements of that implementation. Candidate checks use deterministic synthetic fixtures and include analytical evaluations; see per-measurement provenance in the JSON. The hosted engineering baseline is commit `6cbf0b638cf7c4d58f24a8e2251c105a52e8164c`, [CI run 756](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/49940093816), whose ten jobs passed. This does not verify later changes.

| Scenario | Candidate legitimate accepted / attempted | Candidate adversarial rejected / attempted | Invalid results attempted / accepted |
|---|---:|---:|---:|
| S1 | 3 / 3 | 1 / 1 | not measured |
| S2 | 1 / 1 | 3 / 3 | not measured |
| S3 | 1 / 1 | 1 / 1 | not measured |
| S4 | 1 / 1 | 2 / 2 | not measured |
| S5 | 1 / 1 | 4 / 4 | not measured |
| S6 | 2 / 3 | 1 / 1 | not measured |
| S7 | 2 / 3 | 0 / 0 | not measured |
| S8 | 2 / 3 | 1 / 1 | not measured |
| S9 | 2 / 2 | 2 / 2 | 1 / 0 |

A zero denominator produces `null`; an unobserved invalid-result measurement is also `null`. S9 submits one substituted result to the verifier and records its actual rejection. These observations do not establish universal security. S9 exercises a static offline-control-plane fixture, a quorum calculation, and separate lease and result checks. It does not execute worker failure, reassignment, failover, or consensus.

S8 checks task identities and precise rejection reasons, independently accounts for cumulative worker capacity and queue time, and verifies projected deadlines. Its assignment-feasible count is a planning result; no task execution or deadline-compliant completion is observed. Completion counts, retention, compromise costs and correspondence violations are `null` when not measured. Wall-clock durations measure local synthetic operations and are excluded from the canonical replay digest.

Independent finite oracles enumerate quorum pairs and three-node dependency graphs. The dependency oracle revealed and guards against propagating a component failure backward into its dependencies. These checks are bounded and do not establish a distributed consensus protocol or global security.

Run `cargo test --locked -p mesh-coordinator --test phase4b_reference_oracles` and `cargo test --locked -p mesh-coordinator --test phase4b_simulation_campaign`. The CI workflow compares two runs against the canonical digest of the committed JSON. Hosted verification of the corrected candidate remains pending until the new commit completes CI.
