// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use api_server::models::*;
use api_server::sqlx::{self, PgPool};
use api_server::state::{build_api_task_context, AppState};
use base64::Engine;
use std::sync::Arc;
use trust_governance::{
    max_permissions_for_role, AuthorityRole, CredentialEnrollment, HybridKeyPair, SecurityProfile,
    TrustRegistry, WorkerExecutionReceipt,
};
use uuid::Uuid;
use zk_prover::{
    test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
    EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
};

async fn seed_user(pool: &PgPool, user_id: Uuid) -> Uuid {
    sqlx::query(
        r#"
        INSERT INTO users (user_id, username, password_hash, role)
        VALUES ($1, $2, 'load-test-hash', 'user')
        ON CONFLICT (user_id) DO NOTHING
        "#,
    )
    .bind(user_id)
    .bind(format!("load_user_{}", user_id.simple()))
    .execute(pool)
    .await
    .expect("seed load-test user");
    user_id
}

#[tokio::test]
async fn concurrent_protected_submissions_and_registrations_preserve_db_invariants() {
    let db_url = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL must be set — load_test cannot silently skip");

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to PostgreSQL for load_test");
    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("apply migrations for load_test");

    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, users CASCADE",
    )
    .execute(&pool)
    .await
    .expect("truncate tables");
    sqlx::query(
        "UPDATE governance_state SET current_epoch = 1, checkpoint_seq = 0, min_epoch_hwm = 1 WHERE singleton_id = 1",
    )
    .execute(&pool)
    .await
    .expect("reset governance_state");

    let root_kp = HybridKeyPair::from_independent_seeds([41u8; 32], [42u8; 32]).unwrap();
    let worker_kp = HybridKeyPair::from_independent_seeds([43u8; 32], [44u8; 32]).unwrap();
    let mut reg = TrustRegistry::new(1, "root-load", root_kp.public_key(), "load-root").unwrap();
    let enroll = CredentialEnrollment {
        key_id: "worker-load-1".into(),
        role: AuthorityRole::ExecutionWorker,
        permissions: max_permissions_for_role(AuthorityRole::ExecutionWorker),
        public_key: worker_kp.public_key(),
        trust_root_id: "load-worker".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let sig = root_kp
        .sign_protected(
            "root-load",
            1,
            "admit-worker-load",
            u64::MAX / 2,
            &enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    reg.admit_credential(enroll, &sig, 100).unwrap();

    let state = Arc::new(AppState::new(Some(pool.clone())));
    state.set_trust_registry(reg).await.unwrap();
    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4B88);
    state
        .register_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
        .await
        .unwrap();

    let owner_id = seed_user(&pool, Uuid::new_v4()).await;
    let creator_id = seed_user(&pool, Uuid::new_v4()).await;

    // 1. Register 16 nodes concurrently
    let mut reg_handles = Vec::new();
    let mut node_ids = Vec::new();
    for idx in 0..16usize {
        let nid = format!("load-node-{idx}-{}", Uuid::new_v4().simple());
        node_ids.push(nid.clone());
        let st = state.clone();
        reg_handles.push(tokio::spawn(async move {
            st.register_node(
                NodeRegistration {
                    node_id: nid,
                    region: "us-east".to_string(),
                    node_type: "compute".to_string(),
                    capabilities: NodeCapabilities {
                        bandwidth_mbps: 500.0,
                        cpu_cores: 8,
                        memory_gb: 16.0,
                        gpu_available: false,
                    },
                    observability_port: None,
                },
                owner_id,
            )
            .await
        }));
    }
    for h in reg_handles {
        h.await.unwrap().expect("concurrent node registration");
    }

    // 2. Submit a protected task requiring 16 nodes and contend with 16 parallel submissions
    let task_inputs = serde_json::json!({"batch": "load-16x"});
    let submitted = state
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: task_inputs.clone(),
                requirements: TaskRequirements {
                    min_nodes: 16,
                    max_execution_time_sec: 300,
                    require_gpu: false,
                    require_proof: true,
                },
                security_profile: Some("protected_hybrid_pq".to_string()),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                verification_key_fingerprint: Some(vk_fp.clone()),
            },
            creator_id,
        )
        .await
        .expect("submit task with 16 workers");
    let task_uuid = Uuid::parse_str(&submitted.task_id).unwrap();

    let ctx = build_api_task_context(
        task_uuid,
        SecurityProfile::ProtectedHybridPq,
        "computation",
        None,
        &task_inputs,
        true,
        1,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
        &vk_fp,
    );
    let result_json = serde_json::json!({"sum": 16});
    let result_digest = trust_governance::canonical_json_digest(&result_json);
    let commitment = ctx.commit_with_json_result(&result_json);
    let prover = CommitmentConsistencyProver::new(pk, vk).unwrap();
    let proof = prover.generate_proof(&commitment, 5).unwrap();
    let proof_b64 = base64::engine::general_purpose::STANDARD.encode(&proof.proof_data);
    let pi_b64 = base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let mut race_handles = Vec::new();
    for (idx, nid) in node_ids.into_iter().enumerate() {
        let st = state.clone();
        let tid_str = submitted.task_id.clone();
        let rj = result_json.clone();
        let pb = proof_b64.clone();
        let pib = pi_b64.clone();
        let receipt = WorkerExecutionReceipt::sign(
            "worker-load-1",
            &tid_str,
            &nid,
            ctx.input_digest,
            result_digest,
            1,
            format!("load-rcpt-{idx}"),
            now_secs + 3600,
            &worker_kp,
        )
        .unwrap();
        race_handles.push(tokio::spawn(async move {
            st.submit_task_result(
                task_uuid,
                NodeTaskResult {
                    node_id: nid,
                    result: rj,
                    execution_time_ms: Some(5),
                    proof_data: Some(pb),
                    public_inputs: Some(pib),
                    circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                    execution_receipt: Some(serde_json::to_value(&receipt).unwrap()),
                },
                owner_id,
            )
            .await
        }));
    }

    let mut ok_count = 0usize;
    for h in race_handles {
        if h.await.unwrap().is_ok() {
            ok_count += 1;
        }
    }
    assert_eq!(
        ok_count, 1,
        "exactly one of 16 concurrent result submitters may finalize the task"
    );

    let stored_receipts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM worker_execution_receipts WHERE task_id = $1")
            .bind(task_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_receipts, 1);

    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, users CASCADE",
    )
    .execute(&pool)
    .await
    .expect("cleanup load_test tables");
}
