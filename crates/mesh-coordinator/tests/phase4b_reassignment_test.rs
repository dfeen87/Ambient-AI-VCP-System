// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use std::collections::HashSet;

use mesh_coordinator::{
    BoundedDeadlineReassigner, MeshCoordinator, ReassignableTask, ReassignmentPolicy,
    ReassignmentRejectionReason, Task, TaskAssignmentStrategy, TaskRequirements, TaskResult,
    WorkerCapacitySnapshot, WorkloadSchedulabilityClass,
};
use trust_governance::{
    max_permissions_for_role, sha3_256_bytes, AuthorityRole, CredentialEnrollment,
    ExecutionIntegrityClaim, HybridKeyPair, TrustRegistry, WorkerExecutionReceipt,
};
use wasm_engine::WasmCall;
use zk_prover::{
    test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
    EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
};

fn kp(ed_tag: u8, pq_tag: u8) -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds([ed_tag; 32], [pq_tag; 32]).unwrap()
}

#[test]
fn coordinator_fails_closed_without_trusted_vk_and_enforces_worker_receipts() {
    let root_kp = kp(21, 22);
    let coord_kp = kp(23, 24);
    let worker_kp = kp(25, 26);

    let mut registry =
        TrustRegistry::new(1, "root-1", root_kp.public_key(), "root-domain").unwrap();

    for (key_id, role, key_pair, domain) in [
        (
            "coord-1",
            AuthorityRole::TaskCoordinator,
            &coord_kp,
            "coord-domain",
        ),
        (
            "worker-1-key",
            AuthorityRole::ExecutionWorker,
            &worker_kp,
            "worker-domain",
        ),
    ] {
        let enroll = CredentialEnrollment {
            key_id: key_id.into(),
            role,
            permissions: max_permissions_for_role(role),
            public_key: key_pair.public_key(),
            trust_root_id: domain.into(),
            valid_from_epoch: 1,
            valid_until_epoch: None,
        };
        let auth = root_kp
            .sign_protected(
                "root-1",
                1,
                format!("admit-{key_id}"),
                10_000,
                &enroll.canonical_payload("admit_credential", None),
            )
            .unwrap();
        registry.admit_credential(enroll, &auth, 100).unwrap();
    }

    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4B99);
    let task = Task {
        id: "task-f2-receipt".into(),
        wasm_call: WasmCall {
            module_path: "wasm-modules/inference.wasm".into(),
            function_name: "run".into(),
            inputs: vec![7, 8, 9],
        },
        requirements: TaskRequirements::default(),
        reward_amount: 5.0,
    };

    let payload =
        MeshCoordinator::canonical_task_authorization_payload(&task, "strict-wasm-v1", 1, &vk_fp);
    let coord_auth = coord_kp
        .sign_protected("coord-1", 1, "auth-f2", 10_000, &payload)
        .unwrap();

    // 1. Coordinator WITHOUT trusted VK registered MUST fail closed at task authorization!
    let mut unconfigured = MeshCoordinator::new(
        "cluster-unconfigured".into(),
        TaskAssignmentStrategy::Weighted,
    );
    assert!(unconfigured
        .authorize_protected_task(
            &task,
            "strict-wasm-v1",
            1,
            &vk_fp,
            &coord_auth,
            &mut registry,
            100
        )
        .is_err());

    // 2. Coordinator WITH trusted VK succeeds and enforces WorkerExecutionReceipt attribution.
    let mut coordinator = MeshCoordinator::new(
        "cluster-configured".into(),
        TaskAssignmentStrategy::Weighted,
    )
    .with_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
    .unwrap();
    let ctx = coordinator
        .authorize_protected_task(
            &task,
            "strict-wasm-v1",
            1,
            &vk_fp,
            &coord_auth,
            &mut registry,
            100,
        )
        .unwrap();

    let prover = CommitmentConsistencyProver::new(pk, vk).unwrap();
    let output = b"worker-output-42".to_vec();
    let commitment = ctx.commit_with_result(&output);
    let proof = prover.generate_proof(&commitment, 15).unwrap();
    let result = TaskResult {
        task_id: task.id.clone(),
        node_id: "node-worker-1".into(),
        output,
        execution_time_ms: 15,
        proof: Some(proof.proof_data.clone()),
    };

    let receipt = WorkerExecutionReceipt::sign(
        "worker-1-key",
        &task.id,
        "node-worker-1",
        ctx.input_digest,
        commitment.result_digest,
        1,
        "rcpt-1",
        10_000,
        &worker_kp,
    )
    .unwrap();

    coordinator
        .verify_protected_result_with_receipt(
            &result,
            Some(&proof),
            Some(&receipt),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly,
            &mut registry,
            100,
        )
        .unwrap();

    // Receipt with spoofed worker identity or wrong result must fail.
    let wrong_worker_result = TaskResult {
        node_id: "node-imposter".into(),
        ..result.clone()
    };
    assert!(coordinator
        .verify_protected_result_with_receipt(
            &wrong_worker_result,
            Some(&proof),
            Some(&receipt),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly,
            &mut registry,
            100,
        )
        .is_err());

    let bogus_digest_receipt = WorkerExecutionReceipt::sign(
        "worker-1-key",
        &task.id,
        "node-worker-1",
        ctx.input_digest,
        sha3_256_bytes(b"wrong-output"),
        1,
        "rcpt-2",
        10_000,
        &worker_kp,
    )
    .unwrap();
    assert!(coordinator
        .verify_protected_result_with_receipt(
            &result,
            Some(&proof),
            Some(&bogus_digest_receipt),
            1,
            ExecutionIntegrityClaim::CommitmentConsistencyOnly,
            &mut registry,
            100,
        )
        .is_err());
}

#[test]
fn bounded_deadline_reassignment_respects_capacity_edf_bounds_and_heterogeneity() {
    let policy = ReassignmentPolicy {
        max_reassignments_per_task: 2,
        migration_overhead_ms: 20,
        min_health_score: 0.6,
        min_bandwidth_mbps: 10.0,
        max_latency_ms: 100.0,
    };

    let mut workers = vec![
        WorkerCapacitySnapshot {
            node_id: "node-fast".into(),
            available_compute_mb: 512,
            queued_exec_ms: 10,
            estimated_latency_ms: 10.0,
            health_score: 0.95,
            bandwidth_mbps: 100.0,
            available: true,
        },
        WorkerCapacitySnapshot {
            node_id: "node-backup".into(),
            available_compute_mb: 512,
            queued_exec_ms: 40,
            estimated_latency_ms: 15.0,
            health_score: 0.85,
            bandwidth_mbps: 50.0,
            available: true,
        },
        WorkerCapacitySnapshot {
            node_id: "node-dead".into(),
            available_compute_mb: 2048,
            queued_exec_ms: 0,
            estimated_latency_ms: 1.0,
            health_score: 1.0,
            bandwidth_mbps: 100.0,
            available: false,
        },
    ];
    let unavailable = HashSet::from(["node-dead".to_string()]);

    let tasks = vec![
        // Urgent heterogeneous indivisible task (300 MB): should get node-fast first (EDF deadline 1120).
        ReassignableTask {
            task_id: "t-urgent".into(),
            required_compute_mb: 300,
            estimated_exec_ms: 60,
            deadline_ms: 1120,
            prior_node_id: Some("node-dead".into()),
            reassignment_count: 0,
            schedulability_class:
                WorkloadSchedulabilityClass::HeterogeneousIndivisibleNonPreemptive,
        },
        // Second indivisible task (300 MB): cannot fit on node-fast (212 MB left!), must go to node-backup.
        ReassignableTask {
            task_id: "t-second".into(),
            required_compute_mb: 300,
            estimated_exec_ms: 50,
            deadline_ms: 1200,
            prior_node_id: Some("node-dead".into()),
            reassignment_count: 1,
            schedulability_class: WorkloadSchedulabilityClass::UnitCapacityPreemptive,
        },
        // Task at max reassignment limit -> rejected to prevent migration livelock.
        ReassignableTask {
            task_id: "t-livelock".into(),
            required_compute_mb: 128,
            estimated_exec_ms: 20,
            deadline_ms: 2000,
            prior_node_id: Some("node-dead".into()),
            reassignment_count: 2,
            schedulability_class: WorkloadSchedulabilityClass::UnitCapacityPreemptive,
        },
        // Task with impossible deadline -> rejected as DeadlineInfeasible.
        ReassignableTask {
            task_id: "t-late".into(),
            required_compute_mb: 128,
            estimated_exec_ms: 100,
            deadline_ms: 1050,
            prior_node_id: Some("node-dead".into()),
            reassignment_count: 0,
            schedulability_class:
                WorkloadSchedulabilityClass::HeterogeneousIndivisibleNonPreemptive,
        },
    ];

    let report = BoundedDeadlineReassigner::plan_reassignment(
        &tasks,
        &mut workers,
        &unavailable,
        1000,
        &policy,
    );

    assert_eq!(report.assigned.len(), 2);
    assert_eq!(report.assigned[0].task_id, "t-urgent");
    assert_eq!(report.assigned[0].target_node_id, "node-fast");
    assert!(report.assigned[0]
        .schedulability_basis
        .contains("without_unit_edf_extrapolation"));
    // node-fast remaining memory = 512 - 300 = 212
    assert_eq!(workers[0].available_compute_mb, 212);

    assert_eq!(report.assigned[1].task_id, "t-second");
    assert_eq!(report.assigned[1].target_node_id, "node-backup");
    assert_eq!(
        report.assigned[1].schedulability_basis,
        "unit_capacity_edf_premise_satisfied"
    );

    assert_eq!(report.rejected.len(), 2);
    assert!(report.rejected.iter().any(|r| {
        r.task_id == "t-livelock"
            && matches!(
                r.reason,
                ReassignmentRejectionReason::MaxReassignmentsExceeded { .. }
            )
    }));
    assert!(report.rejected.iter().any(|r| {
        r.task_id == "t-late"
            && matches!(
                r.reason,
                ReassignmentRejectionReason::DeadlineInfeasible { .. }
            )
    }));
}

#[test]
fn phase4c_hardening_nan_worker_metrics_rejected_and_duplicate_task_context_blocked() {
    let policy = ReassignmentPolicy::default();
    let mut workers = vec![
        WorkerCapacitySnapshot {
            node_id: "node-nan-health".into(),
            available_compute_mb: 1024,
            queued_exec_ms: 0,
            estimated_latency_ms: 5.0,
            health_score: f64::NAN,
            bandwidth_mbps: 100.0,
            available: true,
        },
        WorkerCapacitySnapshot {
            node_id: "node-neg-lat".into(),
            available_compute_mb: 1024,
            queued_exec_ms: 0,
            estimated_latency_ms: -1.0,
            health_score: 0.99,
            bandwidth_mbps: 100.0,
            available: true,
        },
        WorkerCapacitySnapshot {
            node_id: "node-valid".into(),
            available_compute_mb: 512,
            queued_exec_ms: 0,
            estimated_latency_ms: 20.0,
            health_score: 0.9,
            bandwidth_mbps: 50.0,
            available: true,
        },
    ];
    let tasks = vec![ReassignableTask {
        task_id: "t-nan-guard".into(),
        required_compute_mb: 256,
        estimated_exec_ms: 25,
        deadline_ms: 1200,
        prior_node_id: None,
        reassignment_count: 0,
        schedulability_class: WorkloadSchedulabilityClass::UnitCapacityPreemptive,
    }];
    let report = BoundedDeadlineReassigner::plan_reassignment(
        &tasks,
        &mut workers,
        &HashSet::new(),
        1000,
        &policy,
    );
    assert_eq!(report.assigned.len(), 1);
    assert_eq!(report.assigned[0].target_node_id, "node-valid");

    // Duplicate task.id authorization must fail closed (cannot overwrite context).
    let root_kp = kp(31, 32);
    let coord_kp = kp(33, 34);
    let mut reg = TrustRegistry::new(1, "root-1", root_kp.public_key(), "root-d").unwrap();
    let enroll = CredentialEnrollment {
        key_id: "coord-1".into(),
        role: AuthorityRole::TaskCoordinator,
        permissions: max_permissions_for_role(AuthorityRole::TaskCoordinator),
        public_key: coord_kp.public_key(),
        trust_root_id: "coord-d".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let root_auth = root_kp
        .sign_protected(
            "root-1",
            1,
            "admit-c",
            10_000,
            &enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    reg.admit_credential(enroll, &root_auth, 100).unwrap();

    let (_pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4C01);
    let mut coord = MeshCoordinator::new("c-dup".into(), TaskAssignmentStrategy::Weighted)
        .with_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
        .unwrap();
    let task = Task {
        id: "t-dup".into(),
        wasm_call: WasmCall {
            module_path: "wasm-modules/sample.wasm".into(),
            function_name: "run".into(),
            inputs: vec![1, 2],
        },
        requirements: TaskRequirements::default(),
        reward_amount: 1.0,
    };
    let p1 = MeshCoordinator::canonical_task_authorization_payload(&task, "p1", 1, &vk_fp);
    let a1 = coord_kp
        .sign_protected("coord-1", 1, "a1", 10_000, &p1)
        .unwrap();
    coord
        .authorize_protected_task(&task, "p1", 1, &vk_fp, &a1, &mut reg, 100)
        .unwrap();
    let a2 = coord_kp
        .sign_protected("coord-1", 1, "a2", 10_000, &p1)
        .unwrap();
    assert!(coord
        .authorize_protected_task(&task, "p1", 1, &vk_fp, &a2, &mut reg, 101)
        .is_err());
}
