# Phase 4B Simulation Qualification Report

The historical v3.2.0 commit was not executed. All baseline outcomes below are modeled assumptions, not measurements of that implementation. Candidate checks use deterministic synthetic fixtures and include analytical evaluations; see per-measurement provenance in the JSON. The prior engineering checkpoint `6cbf0b638cf7c4d58f24a8e2251c105a52e8164c` passed [CI run 756](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/49940093816); the corrected checkpoint `5a4a1d3cce52896f5379a4630d5786a3cc752030` passed [run 758](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/50317883779).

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

Run `cargo test --locked -p mesh-coordinator --test phase4b_reference_oracles` and `cargo test --locked -p mesh-coordinator --test phase4b_simulation_campaign`. The CI workflow compares two runs against the canonical digest of the committed JSON. The corrected code and evidence at PR head `5eedfaeb99c4455474c9ce9b32605fd5e32e78db` passed all ten jobs, including the mandatory gate, in [hosted CI run 757](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/50316772666). GitHub tested merge commit `e193cdfa14a074f709f59c80529ab6210eea9219`, whose tree is identical to the PR head tree. The committed canonical digest and both hosted replays were `df2031568d316d25f564c221c2768dd74191920d42291f74d3fb015e5883a0e4`. The follow-up documentation commit does not change that verified code or evidence.
