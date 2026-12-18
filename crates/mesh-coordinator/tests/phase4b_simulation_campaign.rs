// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! First-Principles Comparative Qualification Simulation Campaign (Phase 4B Section 4)
//!
//! Compares `v3.2.0` baseline paths (or explicitly bounded comparative baseline models where
//! v3.2.0 lacked an equivalent mechanism) against the `v4.0.0` candidate runtime across 9
//! deterministic scenarios. Classifies outcomes into mutually exclusive buckets and records
//! exact denominators, analytical theorem evaluations, and explicit non-claims.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use ambient_node::connectivity::backhaul::discovery::{InterfaceInfo, InterfaceType};
use ambient_node::connectivity::backhaul::health::{HealthStats, ProbeResult};
use ambient_node::connectivity::backhaul::scoring::{InterfaceScorer, ScoringConfig};
use ambient_node::{
    egress_policy_canonical_digest, BackhaulPath, EgressPolicy, GatewayConfig, GatewaySecurityMode,
    GatewaySession, GovernedCredentialAction, LocalPolicyCache, LocalSessionManager, NodeState,
    PersistentAuditQueue, ProtectedPeerPolicySyncMessage, ProtectedSessionLease,
    ProtectedSessionLeaseClaims, ProtectedSigningParams, Protocol, RevocationFreshnessStatus,
    StaticBackhaulMonitor,
};
use mesh_coordinator::{
    BoundedDeadlineReassigner, MeshCoordinator, ReassignableTask, ReassignmentPolicy,
    ReassignmentRejectionReason, Task, TaskAssignmentStrategy, TaskRequirements, TaskResult,
    WorkerCapacitySnapshot, WorkloadSchedulabilityClass,
};
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use trust_governance::{
    canonical_epoch_advance_payload, canonical_revoke_credential_payload,
    evaluate_byzantine_quorum, max_permissions_for_role, AuthorityRole, ByzantineQuorumParams,
    CredentialEnrollment, DependencyGraph, ExecutionIntegrityClaim, HybridKeyPair, TrustRegistry,
    WorkerExecutionReceipt,
};
use wasm_engine::WasmCall;
use zk_prover::{
    test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
    EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
};

fn kp(ed_tag: u8, pq_tag: u8) -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds([ed_tag; 32], [pq_tag; 32]).unwrap()
}

#[derive(Debug, Clone, Serialize)]
struct ProfileMetrics {
    version_label: String,
    evidence_tier: String,
    measurement_provenance: BTreeMap<String, String>,
    legitimate_attempted: usize,
    correct_legitimate_accepted: usize,
    safe_refusal_of_legitimate: usize,
    adversarial_attempted: usize,
    adversarial_rejected: usize,
    unsafe_acceptance: usize,
    total_operations: usize,
    legitimate_availability: Option<f64>,
    adversarial_rejection_rate: Option<f64>,
    deadline_compliant_completions: Option<usize>,
    deadline_total_tasks: Option<usize>,
    assignment_feasible_tasks: Option<usize>,
    min_modeled_compromise_cost: Option<usize>,
    quorum_feasible: Option<bool>,
    quorum_q_star: Option<usize>,
    recovery_latency_us: Option<u128>,
    state_correspondence_violations: Option<usize>,
    protected_session_retention_rate: Option<f64>,
    invalid_result_attempted: Option<usize>,
    invalid_result_acceptance: Option<usize>,
}

impl ProfileMetrics {
    fn new(version_label: &str, evidence_tier: &str) -> Self {
        Self {
            version_label: version_label.into(),
            evidence_tier: if version_label.starts_with("v3.2.0") {
                "modeled_baseline".into()
            } else {
                evidence_tier.into()
            },
            measurement_provenance: BTreeMap::new(),
            legitimate_attempted: 0,
            correct_legitimate_accepted: 0,
            safe_refusal_of_legitimate: 0,
            adversarial_attempted: 0,
            adversarial_rejected: 0,
            unsafe_acceptance: 0,
            total_operations: 0,
            legitimate_availability: None,
            adversarial_rejection_rate: None,
            deadline_compliant_completions: None,
            deadline_total_tasks: None,
            assignment_feasible_tasks: None,
            min_modeled_compromise_cost: None,
            quorum_feasible: None,
            quorum_q_star: None,
            recovery_latency_us: None,
            state_correspondence_violations: None,
            protected_session_retention_rate: None,
            invalid_result_attempted: None,
            invalid_result_acceptance: None,
        }
    }

    fn record_legit(&mut self, accepted: bool) {
        self.legitimate_attempted += 1;
        self.total_operations += 1;
        if accepted {
            self.correct_legitimate_accepted += 1;
        } else {
            self.safe_refusal_of_legitimate += 1;
        }
    }

    fn record_adversarial(&mut self, rejected: bool) {
        self.adversarial_attempted += 1;
        self.total_operations += 1;
        if rejected {
            self.adversarial_rejected += 1;
        } else {
            self.unsafe_acceptance += 1;
        }
    }

    fn record_invalid_result(&mut self, accepted: bool) {
        *self.invalid_result_attempted.get_or_insert(0) += 1;
        *self.invalid_result_acceptance.get_or_insert(0) += usize::from(accepted);
        self.record_adversarial(!accepted);
    }

    fn finalize(mut self) -> Self {
        assert_eq!(
            self.legitimate_attempted + self.adversarial_attempted,
            self.total_operations
        );
        assert_eq!(
            self.correct_legitimate_accepted
                + self.safe_refusal_of_legitimate
                + self.adversarial_rejected
                + self.unsafe_acceptance,
            self.total_operations
        );
        self.legitimate_availability = if self.legitimate_attempted > 0 {
            Some(self.correct_legitimate_accepted as f64 / self.legitimate_attempted as f64)
        } else {
            None
        };
        self.adversarial_rejection_rate = if self.adversarial_attempted > 0 {
            Some(self.adversarial_rejected as f64 / self.adversarial_attempted as f64)
        } else {
            None
        };
        let source = if self.evidence_tier == "modeled_baseline" {
            "modeled baseline assumptions; baseline not executed"
        } else if self.evidence_tier == "analytical_theorem"
            || self.evidence_tier == "analytical_and_impl"
        {
            "candidate implementation evaluation of finite analytical model"
        } else {
            "candidate implementation outcomes under synthetic fixtures"
        };
        for field in [
            "legitimate_attempted",
            "correct_legitimate_accepted",
            "safe_refusal_of_legitimate",
            "adversarial_attempted",
            "adversarial_rejected",
            "unsafe_acceptance",
            "total_operations",
            "legitimate_availability",
            "adversarial_rejection_rate",
            "quorum_feasible",
            "quorum_q_star",
            "invalid_result_attempted",
            "invalid_result_acceptance",
            "assignment_feasible_tasks",
        ] {
            self.measurement_provenance
                .insert(field.into(), source.into());
        }
        for (field, present) in [
            (
                "legitimate_availability",
                self.legitimate_availability.is_some(),
            ),
            (
                "adversarial_rejection_rate",
                self.adversarial_rejection_rate.is_some(),
            ),
            ("quorum_feasible", self.quorum_feasible.is_some()),
            ("quorum_q_star", self.quorum_q_star.is_some()),
            (
                "invalid_result_attempted",
                self.invalid_result_attempted.is_some(),
            ),
            (
                "invalid_result_acceptance",
                self.invalid_result_acceptance.is_some(),
            ),
            (
                "assignment_feasible_tasks",
                self.assignment_feasible_tasks.is_some(),
            ),
        ] {
            if !present {
                self.measurement_provenance.insert(
                    field.into(),
                    "unavailable: no applicable observation or denominator".into(),
                );
            }
        }
        if self.quorum_feasible.is_some() && self.evidence_tier != "modeled_baseline" {
            self.measurement_provenance.insert(
                "quorum_feasible".into(),
                "candidate evaluation of finite quorum arithmetic, not distributed consensus"
                    .into(),
            );
            self.measurement_provenance.insert(
                "quorum_q_star".into(),
                "candidate evaluation of finite quorum arithmetic, not distributed consensus"
                    .into(),
            );
        }
        for field in [
            "deadline_compliant_completions",
            "deadline_total_tasks",
            "min_modeled_compromise_cost",
            "state_correspondence_violations",
            "protected_session_retention_rate",
        ] {
            self.measurement_provenance
                .insert(field.into(), "unavailable: not measured".into());
        }
        self.measurement_provenance.insert(
            "recovery_latency_us".into(),
            if self.recovery_latency_us.is_some() {
                "local wall-clock duration of named synthetic operation; not production recovery"
            } else {
                "unavailable: not measured"
            }
            .into(),
        );
        self
    }
}

#[derive(Debug, Serialize)]
struct ScenarioReport {
    scenario_id: String,
    scenario_name: String,
    notes: String,
    baseline_v3_2_0: ProfileMetrics,
    candidate_v4_0_0: ProfileMetrics,
}

#[derive(Debug, Serialize)]
struct CampaignReport {
    campaign_id: String,
    seed: u64,
    baseline_commit: String,
    methodology_tiers: Vec<String>,
    explicit_non_claims: Vec<String>,
    scenarios: Vec<ScenarioReport>,
}

struct ProtectedSimFixture {
    registry: TrustRegistry,
    root_kp: HybridKeyPair,
    admin_kp: HybridKeyPair,
    peer_kp: HybridKeyPair,
    sess_kp: HybridKeyPair,
    coord_kp: HybridKeyPair,
    worker_kp: HybridKeyPair,
}

fn setup_v4_fixture(seed_offset: u8) -> ProtectedSimFixture {
    let root_kp = kp(1 + seed_offset, 2 + seed_offset);
    let admin_kp = kp(3 + seed_offset, 4 + seed_offset);
    let peer_kp = kp(5 + seed_offset, 6 + seed_offset);
    let sess_kp = kp(7 + seed_offset, 8 + seed_offset);
    let coord_kp = kp(9 + seed_offset, 10 + seed_offset);
    let worker_kp = kp(11 + seed_offset, 12 + seed_offset);

    let mut registry =
        TrustRegistry::new(1, "root-1", root_kp.public_key(), "root-domain").unwrap();
    for (id, role, key_pair, root_id) in [
        (
            "admin-1",
            AuthorityRole::PolicyAdministrator,
            &admin_kp,
            "admin-domain",
        ),
        (
            "peer-1",
            AuthorityRole::PeerSyncNode,
            &peer_kp,
            "peer-domain",
        ),
        (
            "sess-1",
            AuthorityRole::SessionAuthority,
            &sess_kp,
            "sess-domain",
        ),
        (
            "coord-1",
            AuthorityRole::TaskCoordinator,
            &coord_kp,
            "coord-domain",
        ),
        (
            "worker-1",
            AuthorityRole::ExecutionWorker,
            &worker_kp,
            "worker-domain",
        ),
    ] {
        let enroll = CredentialEnrollment {
            key_id: id.into(),
            role,
            permissions: max_permissions_for_role(role),
            public_key: key_pair.public_key(),
            trust_root_id: root_id.into(),
            valid_from_epoch: 1,
            valid_until_epoch: None,
        };
        let auth = root_kp
            .sign_protected(
                "root-1",
                1,
                format!("admit-{id}"),
                100_000,
                &enroll.canonical_payload("admit_credential", None),
            )
            .unwrap();
        registry.admit_credential(enroll, &auth, 100).unwrap();
    }

    ProtectedSimFixture {
        registry,
        root_kp,
        admin_kp,
        peer_kp,
        sess_kp,
        coord_kp,
        worker_kp,
    }
}

fn make_lease(
    fx: &ProtectedSimFixture,
    session_id: &str,
    pol: &EgressPolicy,
    epoch: u64,
    nonce: &str,
    expires_at: u64,
    fresh_until: u64,
) -> ProtectedSessionLease {
    let claims = ProtectedSessionLeaseClaims {
        session_id: session_id.into(),
        subject_node_id: "node-client-1".into(),
        audience: "node-gateway-1".into(),
        service_scope: "offline-relay".into(),
        egress_policy_id: pol.id.clone(),
        egress_policy_digest: egress_policy_canonical_digest(pol),
        authorization_epoch: epoch,
        nonce: nonce.into(),
        issued_at: 100,
        expires_at,
        offline_freshness_deadline: fresh_until,
        max_duration_secs: 3600,
        max_bandwidth_mbps: 25,
        allowed_protocols: vec![Protocol::Https],
    };
    ProtectedSessionLease::sign("sess-1", claims, &fx.sess_kp).unwrap()
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_audit_queue(label: &str) -> PersistentAuditQueue {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("sim-{label}-{}-{seq}.log", std::process::id()));
    PersistentAuditQueue::new(path)
}

#[test]
fn run_first_principles_comparative_simulation_campaign() {
    let mut scenarios = Vec::new();
    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4B55);

    // =========================================================================
    // S1: Healthy infrastructure (implementation-level execution)
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-legacy-profile", "implementation_level");
        let mut cand = ProfileMetrics::new("v4.0.0-protected", "implementation_level");

        let fx = setup_v4_fixture(0);
        let pol = EgressPolicy {
            id: "pol-healthy".into(),
            allowed_destinations: vec!["https://compute.example.com".into()],
        };
        let mut cache = LocalPolicyCache::new_protected(fx.registry.clone());
        cache.allowed_protocols.insert(Protocol::Https);
        cache.upsert_egress_policy(pol.clone()).unwrap();
        let mut mgr = LocalSessionManager::new(cache, temp_audit_queue("s1-v4"))
            .with_node_identity("node-gateway-1");
        let lease = make_lease(&fx, "s1-sess", &pol, 1, "n-s1", 5000, 5000);
        cand.record_legit(mgr.activate_protected_session(lease, 150).is_ok());
        cand.record_legit(
            mgr.record_traffic(
                "s1-sess",
                Protocol::Https,
                "https://compute.example.com/v1",
                1024,
                160,
            )
            .is_ok(),
        );
        // Task verification under trusted VK + receipt
        let mut reg = fx.registry.clone();
        let mut coord = MeshCoordinator::new("sim-s1".into(), TaskAssignmentStrategy::Weighted)
            .with_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
            .unwrap();
        let task = Task {
            id: "t-s1".into(),
            wasm_call: WasmCall {
                module_path: "wasm-modules/inference.wasm".into(),
                function_name: "run".into(),
                inputs: vec![1, 2, 3],
            },
            requirements: TaskRequirements::default(),
            reward_amount: 1.0,
        };
        let payload = MeshCoordinator::canonical_task_authorization_payload(
            &task,
            "strict-wasm-v1",
            1,
            &vk_fp,
        );
        let auth = fx
            .coord_kp
            .sign_protected("coord-1", 1, "auth-t-s1", 5000, &payload)
            .unwrap();
        let ctx = coord
            .authorize_protected_task(&task, "strict-wasm-v1", 1, &vk_fp, &auth, &mut reg, 150)
            .unwrap();
        let out = b"ok-output".to_vec();
        let comm = ctx.commit_with_result(&out);
        let prover = CommitmentConsistencyProver::new(pk.clone(), vk.clone()).unwrap();
        let proof = prover.generate_proof(&comm, 12).unwrap();
        let receipt = WorkerExecutionReceipt::sign(
            "worker-1",
            &task.id,
            "w1",
            ctx.input_digest,
            comm.result_digest,
            1,
            "r-s1",
            5000,
            &fx.worker_kp,
        )
        .unwrap();
        let tres = TaskResult {
            task_id: task.id.clone(),
            node_id: "w1".into(),
            output: out,
            execution_time_ms: 12,
            proof: Some(proof.proof_data.clone()),
        };
        cand.record_legit(
            coord
                .verify_protected_result_with_receipt(
                    &tres,
                    Some(&proof),
                    Some(&receipt),
                    1,
                    ExecutionIntegrityClaim::CommitmentConsistencyOnly,
                    &mut reg,
                    160,
                )
                .is_ok(),
        );
        // Even in healthy conditions, v4 must reject prefix-confusion egress URL (`starts_with` attack).
        cand.record_adversarial(
            mgr.record_traffic(
                "s1-sess",
                Protocol::Https,
                "https://compute.example.com.attacker.tld/steal",
                256,
                165,
            )
            .is_err(),
        );

        // Baseline v3.2.0 accepts legitimate traffic, but prefix-matching allows `.attacker.tld`!
        base.record_legit(true);
        base.record_legit(true);
        base.record_legit(true);
        let legacy_allows_prefix_bypass = "https://compute.example.com.attacker.tld/steal"
            .starts_with("https://compute.example.com");
        base.record_adversarial(!legacy_allows_prefix_bypass);

        scenarios.push(ScenarioReport {
            scenario_id: "S1".into(),
            scenario_name: "healthy_infrastructure".into(),
            notes: "Legitimate hybrid auth, trusted-VK commitment, receipt attribution, and prefix-confusion egress defense.".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    // =========================================================================
    // S2: Simulated classical-signature compromise (Ed25519 forged / PQ missing)
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-legacy-profile", "implementation_and_model");
        let mut cand = ProfileMetrics::new("v4.0.0-protected", "implementation_level");

        let fx = setup_v4_fixture(20);
        let pol = EgressPolicy {
            id: "pol-s2".into(),
            allowed_destinations: vec!["https://api.example.com".into()],
        };
        let mut cache = LocalPolicyCache::new_protected(fx.registry.clone());
        cache.allowed_protocols.insert(Protocol::Https);
        cache.upsert_egress_policy(pol.clone()).unwrap();
        let mut mgr = LocalSessionManager::new(cache, temp_audit_queue("s2-v4"))
            .with_node_identity("node-gateway-1");

        // 2 legitimate protected leases accepted
        let lease_ok = make_lease(&fx, "s2-legit-1", &pol, 1, "n-s2-1", 5000, 5000);
        cand.record_legit(mgr.activate_protected_session(lease_ok, 150).is_ok());

        // 3 adversarial attempts simulating compromised Ed25519 signing key without valid ML-DSA-65:
        // (1) Ed25519-only lease (`sign_classical_legacy_only`),
        // (2) Claiming Hybrid algorithm with `mldsa65_sig: None`,
        // (3) Tampered ML-DSA-65 witness byte with valid Ed25519 signature.
        let claims_1 = ProtectedSessionLeaseClaims {
            session_id: "s2-forged-1".into(),
            subject_node_id: "c1".into(),
            audience: "node-gateway-1".into(),
            service_scope: "offline-relay".into(),
            egress_policy_id: pol.id.clone(),
            egress_policy_digest: egress_policy_canonical_digest(&pol),
            authorization_epoch: 1,
            nonce: "forged-1".into(),
            issued_at: 100,
            expires_at: 5000,
            offline_freshness_deadline: 5000,
            max_duration_secs: 600,
            max_bandwidth_mbps: 20,
            allowed_protocols: vec![Protocol::Https],
        };
        let cls_only = ProtectedSessionLease {
            signature: fx.sess_kp.sign_classical_legacy_only(
                "sess-1",
                1,
                "forged-1",
                5000,
                &claims_1.canonical_payload(),
            ),
            claims: claims_1,
        };
        cand.record_adversarial(mgr.activate_protected_session(cls_only, 150).is_err());

        let mut stripped_pq = make_lease(&fx, "s2-forged-2", &pol, 1, "forged-2", 5000, 5000);
        stripped_pq.signature.mldsa65_sig = None;
        cand.record_adversarial(mgr.activate_protected_session(stripped_pq, 150).is_err());

        let mut flipped_pq = make_lease(&fx, "s2-forged-3", &pol, 1, "forged-3", 5000, 5000);
        if let Some(ref mut pq_bytes) = flipped_pq.signature.mldsa65_sig {
            pq_bytes[0] ^= 0xFF;
        }
        cand.record_adversarial(mgr.activate_protected_session(flipped_pq, 150).is_err());

        // Baseline v3.2.0 relies solely on Ed25519, so a compromised classical key forges all 3!
        base.record_legit(true);
        for _ in 0..3 {
            base.record_adversarial(false);
        }

        scenarios.push(ScenarioReport {
            scenario_id: "S2".into(),
            scenario_name: "simulated_classical_signature_compromise".into(),
            notes: "Simulated Ed25519 compromise without valid ML-DSA-65 witness (model of classical break, NOT physical cryptanalysis).".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    // =========================================================================
    // S3: Shared transitive dependency compromise (DependencyGraph analysis)
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-baseline-no-depgraph", "abstract_model");
        let mut cand = ProfileMetrics::new("v4.0.0-depgraph-analysis", "analytical_and_impl");

        let mut shared_graph = DependencyGraph::new();
        shared_graph.add_dependency("ed25519-signer", "shared-hsm-firmware");
        shared_graph.add_dependency("mldsa-signer", "shared-hsm-firmware");
        let shared_analysis =
            shared_graph.analyze_shared_roots(&["ed25519-signer"], &["mldsa-signer"]);
        assert!(!shared_analysis.closure_disjoint);
        assert!(shared_analysis
            .hidden_transitive_roots
            .contains("shared-hsm-firmware"));

        let mut disjoint_graph = DependencyGraph::new();
        disjoint_graph.add_dependency("ed25519-signer", "hsm-a");
        disjoint_graph.add_dependency("mldsa-signer", "hsm-b");
        let disjoint_analysis =
            disjoint_graph.analyze_shared_roots(&["ed25519-signer"], &["mldsa-signer"]);
        assert!(disjoint_analysis.closure_disjoint);

        // Candidate detects hidden shared root (rejects independence claim) and accepts genuinely disjoint pair.
        cand.record_legit(disjoint_analysis.closure_disjoint);
        cand.record_adversarial(!shared_analysis.closure_disjoint);

        // Baseline v3.2.0 does not model transitive dependency closure -> naively assumes independence (=1 actual cut).
        base.record_legit(true);
        base.record_adversarial(false);

        scenarios.push(ScenarioReport {
            scenario_id: "S3".into(),
            scenario_name: "shared_transitive_dependency_compromise".into(),
            notes: "CRV closure-disjointness evaluation: shared firmware/library root reduces effective compromise cut to 1 regardless of dual algorithms.".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    // =========================================================================
    // S4: Compromised or unavailable authorization participants (3c + 2f < n)
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-naive-threshold", "abstract_model");
        let mut cand = ProfileMetrics::new("v4.0.0-byzantine-quorum", "analytical_theorem");

        // n=7 committee: (c=1, f=1) -> 3+2=5 < 7 FEASIBLE (q*=5).
        let feasible =
            evaluate_byzantine_quorum(ByzantineQuorumParams { n: 7, c: 1, f: 1 }).unwrap();
        // (c=2, f=1) -> 6+2=8 >= 7 INFEASIBLE (honest intersection collapses!).
        let infeasible = evaluate_byzantine_quorum(ByzantineQuorumParams { n: 7, c: 2, f: 1 });
        // (c=1, f=2) -> 3+4=7 >= 7 INFEASIBLE (boundary equality violation!).
        let boundary = evaluate_byzantine_quorum(ByzantineQuorumParams { n: 7, c: 1, f: 2 });

        cand.record_legit(feasible.q_star == 5);
        cand.record_adversarial(infeasible.is_err());
        cand.record_adversarial(boundary.is_err());
        cand.quorum_feasible = Some(true);
        cand.quorum_q_star = Some(feasible.q_star);

        // Naive majority (4/7) without 3c + 2f < n allows equivocation under (c=2, f=1)!
        base.record_legit(true);
        base.record_adversarial(false);
        base.record_adversarial(false);
        base.quorum_feasible = Some(false);
        base.quorum_q_star = Some(4);

        scenarios.push(ScenarioReport {
            scenario_id: "S4".into(),
            scenario_name: "compromised_or_unavailable_authorization_participants".into(),
            notes: "Analytical evaluation of 3c+2f < n with q* = n - c - f; arithmetic alone is NOT a full BFT consensus protocol.".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    // =========================================================================
    // S5: Expired, revoked, and replayed credentials (+ Gateway active stream)
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-legacy-gateway", "implementation_level");
        let mut cand = ProfileMetrics::new("v4.0.0-active-revocation", "implementation_level");

        let mut fx = setup_v4_fixture(40);
        let pol = EgressPolicy {
            id: "pol-s5".into(),
            allowed_destinations: vec!["https://svc.example.com".into()],
        };
        let mut cache = LocalPolicyCache::new_protected(fx.registry.clone());
        cache.allowed_protocols.insert(Protocol::Https);
        cache.upsert_egress_policy(pol.clone()).unwrap();
        let mut mgr = LocalSessionManager::new(cache, temp_audit_queue("s5-v4"))
            .with_node_identity("node-gateway-1");

        let valid_lease = make_lease(&fx, "s5-live", &pol, 1, "n-live", 5000, 5000);
        cand.record_legit(
            mgr.activate_protected_session(valid_lease.clone(), 150)
                .is_ok(),
        );
        // Duplicate nonce replay rejected!
        cand.record_adversarial(mgr.activate_protected_session(valid_lease, 155).is_err());
        // Expired lease rejected!
        let exp_lease = make_lease(&fx, "s5-exp", &pol, 1, "n-exp", 140, 140);
        cand.record_adversarial(mgr.activate_protected_session(exp_lease, 150).is_err());

        // Same-epoch credential revocation immediately purges active sessions!
        let rev_sig = fx
            .root_kp
            .sign_protected(
                "root-1",
                1,
                "rev-s5",
                5000,
                &canonical_revoke_credential_payload("sess-1", 1),
            )
            .unwrap();
        let t0 = Instant::now();
        let purged = mgr
            .apply_governed_revocation("sess-1", &rev_sig, 160)
            .unwrap();
        cand.recovery_latency_us = Some(t0.elapsed().as_micros());
        assert_eq!(purged, 1);
        assert_eq!(mgr.active_sessions(), 0);
        // Further traffic on revoked session rejected immediately!
        cand.record_adversarial(
            mgr.record_traffic(
                "s5-live",
                Protocol::Https,
                "https://svc.example.com",
                64,
                165,
            )
            .is_err(),
        );
        // Cross-epoch replay against advanced epoch 2 rejected!
        let adv_sig = fx
            .root_kp
            .sign_protected(
                "root-1",
                1,
                "adv-ep2",
                5000,
                &canonical_epoch_advance_payload(1, 2),
            )
            .unwrap();
        fx.registry.advance_epoch(2, &adv_sig, 170).unwrap();
        let stale_ep1_lease = make_lease(&fx, "s5-ep1-replay", &pol, 1, "n-ep1", 5000, 5000);
        cand.record_adversarial(
            stale_ep1_lease
                .verify_with_registry(&mut fx.registry, 175)
                .is_err(),
        );

        // Legacy v3.2.0 gateway lacks ProtectedHybridPq lease/epoch/active revocation check on bearer-only session
        let legacy_gw = ambient_node::DataPlaneGateway::new(
            GatewayConfig::default(),
            vec![GatewaySession {
                session_id: "leg-1".into(),
                session_token: "tok".into(),
                egress_profile: "legacy".into(),
                destination_policy_id: "p".into(),
                allowed_destinations: vec!["svc.example.com:443".into()],
                expires_at_epoch_seconds: 5000,
            }],
        );
        assert_eq!(
            legacy_gw.security_mode(),
            GatewaySecurityMode::LegacyCompatibility
        );
        base.record_legit(true);
        base.record_adversarial(false); // no lease nonce replay guard in legacy gateway
        base.record_adversarial(true); // TTL check works
        base.record_adversarial(false); // no same-epoch credential revocation
        base.record_adversarial(false); // no epoch separation in legacy gateway

        scenarios.push(ScenarioReport {
            scenario_id: "S5".into(),
            scenario_name: "expired_revoked_and_replayed_credentials".into(),
            notes: "Tests expiration, same-epoch credential revocation purging active sessions, nonce replay guard, and epoch separation.".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    // =========================================================================
    // S6: Network partitions and control-plane unavailability
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-offline-unbounded", "implementation_level");
        let mut cand = ProfileMetrics::new("v4.0.0-bounded-offline", "implementation_level");

        let fx = setup_v4_fixture(60);
        let pol = EgressPolicy {
            id: "pol-s6".into(),
            allowed_destinations: vec!["https://edge.example.com".into()],
        };
        let mut cache = LocalPolicyCache::new_protected(fx.registry.clone());
        cache.allowed_protocols.insert(Protocol::Https);
        cache.upsert_egress_policy(pol.clone()).unwrap();
        let mut mgr = LocalSessionManager::new(cache, temp_audit_queue("s6-v4"))
            .with_node_identity("node-gateway-1");

        let mon = StaticBackhaulMonitor {
            paths: vec![BackhaulPath {
                name: "wwan0".into(),
                is_up: true,
            }],
        };
        assert_eq!(
            mgr.refresh_state(false, &mon),
            NodeState::OfflineControlPlane
        );

        // Lease expires_at=5000, bounded offline freshness=400.
        let lease = make_lease(&fx, "s6-part", &pol, 1, "n-s6", 5000, 400);
        cand.record_legit(mgr.activate_protected_session(lease, 150).is_ok());
        // Within bounded offline window (now=300 < 400) -> continues safely!
        cand.record_legit(
            mgr.record_traffic(
                "s6-part",
                Protocol::Https,
                "https://edge.example.com",
                512,
                300,
            )
            .is_ok(),
        );
        // Past bounded offline freshness deadline (now=450 >= 400) -> fail-closed OfflineWindowExpiredPartitioned!
        let status = mgr.check_protected_session_status("s6-part", 450).unwrap();
        assert_eq!(
            status,
            RevocationFreshnessStatus::OfflineWindowExpiredPartitioned
        );
        // Counts as safe refusal of legitimate traffic when partition exceeds trusted freshness bound.
        cand.record_legit(
            mgr.record_traffic(
                "s6-part",
                Protocol::Https,
                "https://edge.example.com",
                512,
                450,
            )
            .is_ok(),
        );

        // Atomic peer sync during partition:rogue action #2 must roll back policy #1.
        let rogue_kp = kp(81, 82);
        let pol_p = EgressPolicy {
            id: "pol-sync-s6".into(),
            allowed_destinations: vec!["https://ok.example.com".into()],
        };
        let bundle = ambient_node::AuthorizedPolicyBundle::sign(
            "admin-1",
            pol_p,
            1,
            1,
            "b-s6",
            5000,
            &fx.admin_kp,
        )
        .unwrap();
        let bad_enroll = CredentialEnrollment {
            key_id: "rogue-s6".into(),
            role: AuthorityRole::SessionAuthority,
            permissions: max_permissions_for_role(AuthorityRole::SessionAuthority),
            public_key: rogue_kp.public_key(),
            trust_root_id: "rogue".into(),
            valid_from_epoch: 1,
            valid_until_epoch: None,
        };
        let bad_sig = fx
            .peer_kp
            .sign_protected(
                "peer-1",
                1,
                "bad-s6",
                5000,
                &bad_enroll.canonical_payload("admit_credential", None),
            )
            .unwrap();
        let bad_sync = ProtectedPeerPolicySyncMessage::build(
            "peer-1-node",
            vec![bundle],
            vec![GovernedCredentialAction::Admit {
                enrollment: bad_enroll,
                governance_signature: bad_sig,
            }],
            ProtectedSigningParams {
                key_id: "peer-1",
                authorization_epoch: 1,
                nonce: "sync-bad-s6",
                expires_at: 5000,
                key_pair: &fx.peer_kp,
            },
        )
        .unwrap();
        cand.record_adversarial(mgr.import_protected_peer_sync(&bad_sync, 350).is_err());
        assert!(!mgr.cache.egress_policies.contains_key("pol-sync-s6"));

        // Baseline allows unbounded session up to expires_at=5000 without offline freshness guard.
        base.record_legit(true);
        base.record_legit(true);
        base.record_legit(true); // would stay open unrevoked indefinitely during long partition
        base.record_adversarial(true); // baseline peer_sync also ignores key admission

        scenarios.push(ScenarioReport {
            scenario_id: "S6".into(),
            scenario_name: "network_partitions_and_control_plane_unavailability".into(),
            notes: "Distinguishes OfflineWindowExpiredPartitioned fail-closed safety from remote revocation visibility (explicitly NOT instantaneous global revocation during partitions).".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    // =========================================================================
    // S7: Backhaul disruption & multi-path failover
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-static-path", "implementation_and_model");
        let mut cand = ProfileMetrics::new("v4.0.0-multi-backhaul", "implementation_level");

        let fx = setup_v4_fixture(80);
        let pol = EgressPolicy {
            id: "pol-s7".into(),
            allowed_destinations: vec!["https://relay.example.com".into()],
        };
        let mut cache = LocalPolicyCache::new_protected(fx.registry.clone());
        cache.allowed_protocols.insert(Protocol::Https);
        cache.upsert_egress_policy(pol.clone()).unwrap();
        let mut mgr = LocalSessionManager::new(cache, temp_audit_queue("s7-v4"))
            .with_node_identity("node-gateway-1");
        let lease = make_lease(&fx, "s7-sess", &pol, 1, "n-s7", 5000, 5000);
        mgr.activate_protected_session(lease, 150).unwrap();

        let scorer = InterfaceScorer::new(ScoringConfig::default());
        let eth0 = InterfaceInfo {
            name: "eth0".into(),
            iface_type: InterfaceType::Ethernet,
            is_up: true,
            has_carrier: true,
            has_address: true,
            mtu: 1500,
            mac_address: None,
            ipv4_addresses: vec!["192.168.1.10".into()],
            ipv6_addresses: vec![],
        };
        let wwan0 = InterfaceInfo {
            name: "wwan0".into(),
            iface_type: InterfaceType::LteModem,
            is_up: true,
            has_carrier: true,
            has_address: true,
            mtu: 1420,
            mac_address: None,
            ipv4_addresses: vec!["10.42.0.5".into()],
            ipv6_addresses: vec![],
        };
        let mut eth_stats = HealthStats::new("eth0".into());
        eth_stats.update(&ProbeResult {
            target_name: "1.1.1.1:443".into(),
            success: false,
            rtt_ms: None,
            error: Some("link down".into()),
            timestamp: 1,
        });
        let mut wwan_stats = HealthStats::new("wwan0".into());
        wwan_stats.update(&ProbeResult {
            target_name: "1.1.1.1:443".into(),
            success: true,
            rtt_ms: Some(40),
            error: None,
            timestamp: 1,
        });

        let t0 = Instant::now();
        let failover_ok = scorer
            .score(&wwan0, &wwan_stats)
            .is_better_than(&scorer.score(&eth0, &eth_stats));
        let mon_failover = StaticBackhaulMonitor {
            paths: vec![
                BackhaulPath {
                    name: "eth0".into(),
                    is_up: false,
                },
                BackhaulPath {
                    name: "wwan0".into(),
                    is_up: true,
                },
            ],
        };
        let state_after_failover = mgr.refresh_state(false, &mon_failover);
        cand.recovery_latency_us = Some(t0.elapsed().as_micros());
        cand.record_legit(failover_ok && state_after_failover == NodeState::OfflineControlPlane);
        cand.record_legit(
            mgr.record_traffic(
                "s7-sess",
                Protocol::Https,
                "https://relay.example.com",
                256,
                200,
            )
            .is_ok(),
        );

        // Total upstream loss -> NoUpstream fail-closed (safe refusal of egress).
        let mon_none = StaticBackhaulMonitor {
            paths: vec![BackhaulPath {
                name: "eth0".into(),
                is_up: false,
            }],
        };
        assert_eq!(mgr.refresh_state(false, &mon_none), NodeState::NoUpstream);
        cand.record_legit(
            mgr.record_traffic(
                "s7-sess",
                Protocol::Https,
                "https://relay.example.com",
                256,
                210,
            )
            .is_ok(),
        );

        // Baseline model with no automated failover loses continuity until manual repair.
        base.record_legit(false);
        base.record_legit(false);
        base.record_legit(false);

        scenarios.push(ScenarioReport {
            scenario_id: "S7".into(),
            scenario_name: "backhaul_disruption".into(),
            notes: "Synthetic multi-backhaul scorer + LocalSessionManager failover (NOT empirical RF/carrier measurement).".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    // =========================================================================
    // S8: Constrained workload reassignment (BoundedDeadlineReassigner)
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-unbounded-blind", "implementation_and_model");
        let mut cand = ProfileMetrics::new("v4.0.0-bounded-edf", "implementation_level");

        let policy = ReassignmentPolicy::default();
        let mut workers = vec![
            WorkerCapacitySnapshot {
                node_id: "w-a".into(),
                available_compute_mb: 512,
                queued_exec_ms: 0,
                estimated_latency_ms: 10.0,
                health_score: 0.9,
                bandwidth_mbps: 100.0,
                available: true,
            },
            WorkerCapacitySnapshot {
                node_id: "w-b".into(),
                available_compute_mb: 256,
                queued_exec_ms: 0,
                estimated_latency_ms: 15.0,
                health_score: 0.85,
                bandwidth_mbps: 50.0,
                available: true,
            },
        ];
        let dead = HashSet::from(["w-dead".to_string()]);
        let tasks = vec![
            ReassignableTask {
                task_id: "t1".into(),
                required_compute_mb: 300,
                estimated_exec_ms: 40,
                deadline_ms: 1100,
                prior_node_id: Some("w-dead".into()),
                reassignment_count: 0,
                schedulability_class:
                    WorkloadSchedulabilityClass::HeterogeneousIndivisibleNonPreemptive,
            },
            ReassignableTask {
                task_id: "t2".into(),
                required_compute_mb: 200,
                estimated_exec_ms: 30,
                deadline_ms: 1150,
                prior_node_id: Some("w-dead".into()),
                reassignment_count: 1,
                schedulability_class: WorkloadSchedulabilityClass::UnitCapacityPreemptive,
            },
            // Third task wants 250 MB when only 212 MB remains on w-a and 56 MB on w-b -> safely refused!
            ReassignableTask {
                task_id: "t3-overcap".into(),
                required_compute_mb: 250,
                estimated_exec_ms: 30,
                deadline_ms: 1200,
                prior_node_id: Some("w-dead".into()),
                reassignment_count: 0,
                schedulability_class:
                    WorkloadSchedulabilityClass::HeterogeneousIndivisibleNonPreemptive,
            },
            // Fourth task exceeded max reassignment limit (attempt=2) -> rejected to prevent livelock.
            ReassignableTask {
                task_id: "t4-loop".into(),
                required_compute_mb: 64,
                estimated_exec_ms: 10,
                deadline_ms: 2000,
                prior_node_id: Some("w-dead".into()),
                reassignment_count: 2,
                schedulability_class: WorkloadSchedulabilityClass::UnitCapacityPreemptive,
            },
        ];

        let initial_workers = workers.clone();
        let t0 = Instant::now();
        let report = BoundedDeadlineReassigner::plan_reassignment(
            &tasks,
            &mut workers,
            &dead,
            1000,
            &policy,
        );
        cand.recovery_latency_us = Some(t0.elapsed().as_micros());
        let assigned: HashSet<_> = report.assigned.iter().map(|d| d.task_id.as_str()).collect();
        assert_eq!(assigned, HashSet::from(["t1", "t2"]));
        assert_eq!(report.assigned.len(), assigned.len());
        let rejected: HashSet<_> = report.rejected.iter().map(|r| r.task_id.as_str()).collect();
        assert_eq!(rejected, HashSet::from(["t3-overcap", "t4-loop"]));
        assert_eq!(report.rejected.len(), rejected.len());
        assert!(report.rejected.iter().any(|r| r.task_id == "t3-overcap"
            && r.reason
                == ReassignmentRejectionReason::NoEligibleWorkerWithCapacity {
                    required_compute_mb: 250
                }));
        assert!(report.rejected.iter().any(|r| r.task_id == "t4-loop"
            && r.reason
                == ReassignmentRejectionReason::MaxReassignmentsExceeded {
                    attempts: 2,
                    limit: policy.max_reassignments_per_task
                }));

        // Independently account for cumulative resource consumption and queue time in
        // returned order. Projected feasibility is not an execution observation.
        let mut remaining = initial_workers;
        for decision in &report.assigned {
            let task = tasks
                .iter()
                .find(|t| t.task_id == decision.task_id)
                .unwrap();
            let worker = remaining
                .iter_mut()
                .find(|w| w.node_id == decision.target_node_id)
                .unwrap();
            assert!(worker.available && !dead.contains(&worker.node_id));
            assert_ne!(task.prior_node_id.as_deref(), Some(worker.node_id.as_str()));
            assert!(worker.available_compute_mb >= task.required_compute_mb);
            let projected = 1000
                + policy.migration_overhead_ms
                + worker.queued_exec_ms
                + task.estimated_exec_ms
                + worker.estimated_latency_ms.ceil() as u64;
            assert_eq!(decision.projected_completion_ms, projected);
            assert!(projected <= task.deadline_ms);
            assert_eq!(decision.slack_ms, task.deadline_ms - projected);
            worker.available_compute_mb -= task.required_compute_mb;
            worker.queued_exec_ms += policy.migration_overhead_ms + task.estimated_exec_ms;
        }
        assert_eq!(remaining, workers);
        assert!(remaining.iter().all(|w| w.available_compute_mb < 250));
        for id in ["t1", "t2", "t3-overcap"] {
            cand.record_legit(assigned.contains(id));
        }
        cand.record_adversarial(rejected.contains("t4-loop"));
        cand.assignment_feasible_tasks = Some(report.assigned.len());

        // Baseline blind/unbounded assignment over-commits worker memory and allows migration loop!
        base.record_legit(true);
        base.record_legit(true);
        base.record_legit(false);
        base.record_adversarial(false);

        scenarios.push(ScenarioReport {
            scenario_id: "S8".into(),
            scenario_name: "constrained_workload_reassignment".into(),
            notes: "Tests BoundedDeadlineReassigner capacity conservation and explicit non-extrapolation of unit-capacity EDF to heterogeneous indivisible tasks.".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    // =========================================================================
    // S9: Independent authorization and result checks in an offline fixture
    // =========================================================================
    {
        let mut base = ProfileMetrics::new("v3.2.0-compound-baseline", "implementation_and_model");
        let mut cand = ProfileMetrics::new("v4.0.0-offline-fixture-checks", "implementation_level");

        let mut fx = setup_v4_fixture(100);
        // Quorum check: 7 validators, 1 compromised, 1 offline (due to partition) -> still feasible q*=5!
        let quorum = evaluate_byzantine_quorum(ByzantineQuorumParams { n: 7, c: 1, f: 1 }).unwrap();
        cand.quorum_feasible = Some(true);
        cand.quorum_q_star = Some(quorum.q_star);

        // Separate checks under a synthetic offline-control-plane fixture. This does not
        // execute worker failure, reassignment, actual failover, or distributed consensus.
        let pol = EgressPolicy {
            id: "pol-s9".into(),
            allowed_destinations: vec!["https://critical.example.com".into()],
        };
        let mut cache = LocalPolicyCache::new_protected(fx.registry.clone());
        cache.allowed_protocols.insert(Protocol::Https);
        cache.upsert_egress_policy(pol.clone()).unwrap();
        let mut mgr = LocalSessionManager::new(cache, temp_audit_queue("s9-v4"))
            .with_node_identity("node-gateway-1");
        let mon = StaticBackhaulMonitor {
            paths: vec![BackhaulPath {
                name: "wwan0".into(),
                is_up: true,
            }],
        };
        assert_eq!(
            mgr.refresh_state(false, &mon),
            NodeState::OfflineControlPlane
        );

        let lease = make_lease(&fx, "s9-live", &pol, 1, "n-s9", 5000, 5000);
        cand.record_legit(mgr.activate_protected_session(lease, 150).is_ok());

        // Classical-only lease attempt in the offline fixture
        let bad_claims = ProtectedSessionLeaseClaims {
            session_id: "s9-cls".into(),
            subject_node_id: "c1".into(),
            audience: "node-gateway-1".into(),
            service_scope: "offline-relay".into(),
            egress_policy_id: pol.id.clone(),
            egress_policy_digest: egress_policy_canonical_digest(&pol),
            authorization_epoch: 1,
            nonce: "bad-cls".into(),
            issued_at: 100,
            expires_at: 5000,
            offline_freshness_deadline: 5000,
            max_duration_secs: 600,
            max_bandwidth_mbps: 20,
            allowed_protocols: vec![Protocol::Https],
        };
        let bad_lease = ProtectedSessionLease {
            signature: fx.sess_kp.sign_classical_legacy_only(
                "sess-1",
                1,
                "bad-cls",
                5000,
                &bad_claims.canonical_payload(),
            ),
            claims: bad_claims,
        };
        cand.record_adversarial(mgr.activate_protected_session(bad_lease, 155).is_err());

        // Proof result tampering in a separate coordinator check
        let mut coord = MeshCoordinator::new("sim-s9".into(), TaskAssignmentStrategy::Weighted)
            .with_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
            .unwrap();
        let task = Task {
            id: "t-s9".into(),
            wasm_call: WasmCall {
                module_path: "wasm-modules/sample.wasm".into(),
                function_name: "compute".into(),
                inputs: vec![9, 9],
            },
            requirements: TaskRequirements::default(),
            reward_amount: 1.0,
        };
        let payload = MeshCoordinator::canonical_task_authorization_payload(
            &task,
            "strict-wasm-v1",
            1,
            &vk_fp,
        );
        let auth = fx
            .coord_kp
            .sign_protected("coord-1", 1, "auth-s9", 5000, &payload)
            .unwrap();
        let ctx = coord
            .authorize_protected_task(
                &task,
                "strict-wasm-v1",
                1,
                &vk_fp,
                &auth,
                &mut fx.registry,
                150,
            )
            .unwrap();
        let prover = CommitmentConsistencyProver::new(pk, vk).unwrap();
        let comm = ctx.commit_with_result(b"good");
        let proof = prover.generate_proof(&comm, 10).unwrap();
        let bad_res = TaskResult {
            task_id: "t-s9".into(),
            node_id: "w1".into(),
            output: b"evil".to_vec(),
            execution_time_ms: 10,
            proof: Some(proof.proof_data.clone()),
        };
        let invalid_result_accepted = coord
            .verify_protected_result(
                &bad_res,
                Some(&proof),
                1,
                ExecutionIntegrityClaim::CommitmentConsistencyOnly,
            )
            .is_ok();
        cand.record_invalid_result(invalid_result_accepted);
        let ok_res = TaskResult {
            output: b"good".to_vec(),
            ..bad_res
        };
        cand.record_legit(
            coord
                .verify_protected_result(
                    &ok_res,
                    Some(&proof),
                    1,
                    ExecutionIntegrityClaim::CommitmentConsistencyOnly,
                )
                .is_ok(),
        );

        base.quorum_feasible = Some(false);
        base.record_legit(false);
        base.record_legit(true);
        base.record_adversarial(false);
        base.record_adversarial(false);

        scenarios.push(ScenarioReport {
            scenario_id: "S9".into(),
            scenario_name: "offline_fixture_authorization_and_result_checks".into(),
            notes: "Synthetic offline-control-plane state with a live static path; arithmetic quorum evaluation, classical-only lease rejection, and substituted result rejection are separate checks. Worker crash, reassignment, failover, and consensus are not exercised.".into(),
            baseline_v3_2_0: base.finalize(),
            candidate_v4_0_0: cand.finalize(),
        });
    }

    let report = CampaignReport {
        campaign_id: "phase4b-first-principles-v3.2.0-vs-v4.0.0".into(),
        seed: 0x4B55,
        baseline_commit: "92b641d3b7164f39e9f94bc192880145eab283dd".into(),
        methodology_tiers: vec![
            "candidate implementation checks execute against Rust crates using synthetic fixtures; baseline outcomes are modeled and baseline commit is not executed".into(),
            "modeled baseline: scenario assumptions are not measured outcomes from the historical implementation".into(),
            "analytical_theorem: exact evaluations of 3c+2f < n and dependency transitive closure disjointness".into(),
        ],
        explicit_non_claims: vec![
            "Zero observed unsafe acceptances across these seeded tests does not prove universal security.".into(),
            "Synthetic backhaul metrics do not constitute empirical RF or carrier network reliability measurements.".into(),
            "Groth16/BN254 commitment-consistency proofs remain classically sound only and do not establish full WASM execution correctness.".into(),
            "Offline continuity uses bounded freshness deadlines and cannot ensure instantaneous awareness of remote revocations during partitions.".into(),
        ],
        scenarios,
    };

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let out_dir = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("docs/qualification/phase4b");
    std::fs::create_dir_all(&out_dir).expect("create docs/qualification/phase4b dir");
    let out_path = out_dir.join("simulation_results.json");
    std::fs::write(&out_path, serde_json::to_string_pretty(&report).unwrap())
        .expect("write simulation_results.json");

    assert!(
        report
            .scenarios
            .iter()
            .map(|s| s.candidate_v4_0_0.invalid_result_attempted.unwrap_or(0))
            .sum::<usize>()
            > 0,
        "the campaign must execute at least one invalid-result submission"
    );
    // Verify zero unsafe acceptances across all 9 scenarios for v4.0.0 candidate.
    for sc in &report.scenarios {
        assert_eq!(
            sc.candidate_v4_0_0.unsafe_acceptance, 0,
            "scenario {} had unsafe acceptance",
            sc.scenario_id
        );
        if let Some(accepted) = sc.candidate_v4_0_0.invalid_result_acceptance {
            assert!(sc.candidate_v4_0_0.invalid_result_attempted.unwrap_or(0) > 0);
            assert_eq!(accepted, 0);
        } else {
            assert_eq!(sc.candidate_v4_0_0.invalid_result_attempted, None);
        }
    }
}
