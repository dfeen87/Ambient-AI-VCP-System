# Phase 4A Threat Model — Ambient AI + VCP

**Normative Reference:** *Cryptographic Resilience Validation* (frozen Phase 19 commit `6297177b47c4d5ad741f288e2436539fb498a8c7`, V4.2 manuscript DOI `10.5281/zenodo.25301291`).

---

## 1. Adversary Capabilities & Scope

Phase 4A models an adversary with the following bounded capabilities:
1. **Classical Signature Compromise (`Q`, simulated):** Ability to forge valid classical Ed25519 signatures for a targeted key (representing quantum Shor/DLP compromise or classical key leakage) while lacking the independently provisioned FIPS 204 ML-DSA-65 signing key.
2. **Compromised Mesh Peer / Execution Worker:** Possession of a valid `PeerSyncNode` or `ExecutionWorker` credential, attempting to introduce untrusted verification keys, escalate its own role/permissions, inject unauthorized/stale/conflicting policies, substitute proofs across tasks, or tamper with execution outputs.
3. **Byzantine / Faulty Committee Subset:** Up to `c` Byzantine (equivocating/compromised) nodes and `f` benign crash-faulty nodes in a static single-epoch committee of size `n`.
4. **Replay & Downgrade Attacker:** Capture of valid epoch-`e` or legacy classical authorizations, attempting replay in epoch `e+1`, duplicate nonce replay within epoch `e`, or downgrade of a `ProtectedHybridPq` node/coordinator to `LegacyClassical`.

### Explicitly Out-of-Scope / Unestablished Threats
- Compromise of both classical Ed25519 and FIPS 204 ML-DSA-65 simultaneously on an active governance authority, or physical side-channel extraction on a single host holding both keys.
- Post-quantum attacks against Groth16/BN254 zero-knowledge proofs (Groth16/BN254 is **not** post-quantum secure).
- Arbitrary malicious WASM execution producing a false result alongside a matching metadata commitment (since `ContextBoundCircuit` proves knowledge of commitment inputs, not WASM VM execution semantics).
- Distributed network-level asynchronous BFT consensus ordering / view-change liveness (quorum arithmetic `3c + 2f < n` is an eligibility condition, not a full consensus protocol).

---

## 2. Trust Boundaries & Failure Classes

| Boundary | Threat / Failure Class | Phase 4A Control |
|---|---|---|
| **Offline Session Gate** (`ambient-node/src/offline.rs`) | Classical-only or downgraded `SessionLease` on protected node | `SecurityProfile::ProtectedHybridPq` rejects legacy `activate_session`; `activate_protected_session` requires `HybridEd25519MlDsa65` + `AuthorizeSession` + matching `egress_policy_digest` + epoch + replay nonce + expiry. |
| **Peer Policy Sync** (`ambient-node/src/offline.rs`) | Peer introduces untrusted verification keys or unauthorized/stale/conflicting policies | `ProtectedPeerPolicySyncMessage` separates `peer_signature` (`RelayPeerSync`), `admin_signature` (`DistributePolicy`), and `governance_signature` (`TrustRootAuthority`). Rejects `unapproved_verification_keys`, self-authorization, peer escalation, stale versions, and hash-conflicting versions. Legacy `import_peer_sync` also no longer inserts `verification_keys`. |
| **Governance Registry** (`trust-governance/src/governance.rs`) | Unauthorized key enrollment, key replacement, or role escalation | `TrustRegistry` enforces `max_permissions_for_role`, rejects self-authorization, requires `AdmitTrustRoot`/`ReplaceCredential`/`AdvanceEpoch` from an existing trusted `TrustRootAuthority`. |
| **Dependency Topology** (`trust-governance/src/governance.rs`) | Nominal independence masks shared transitive infrastructure/admin root | `DependencyGraph::analyze_shared_roots` computes reflexive transitive closures `cl(R_A) ∩ cl(R_B)` and flags `hidden_transitive_roots`. |
| **Quorum Governance** (`trust-governance/src/governance.rs`) | Insufficient committee margin or quorum collapse from shared root | `evaluate_byzantine_quorum` enforces `3c + 2f < n` with `q* = n - c - f`; `evaluate_quorum_with_dependencies` rejects when `c` root compromises transitively collapse `>= effective_c` violating `3*effective_c + 2f < n`. |
| **Task & Proof Acceptance** (`zk-prover`, `mesh-coordinator`, `api-server`) | Proof substitution across tasks, result tampering, circuit/VK swap, missing proof, epoch replay | `CanonicalTaskCommitment` + `ContextBoundProofVerifier::verify_against_context` independently derive expected public inputs from authorized task context and submitted result; rejects caller-supplied mismatched `public_inputs` and rejects unsupported `FullWasmExecution` / `PostQuantumProofSoundness` claims. |
