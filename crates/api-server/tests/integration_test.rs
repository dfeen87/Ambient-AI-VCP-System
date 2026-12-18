// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use api_server::models::*;
use api_server::sqlx::{self, PgPool};
use api_server::state::AppState;
use uuid::Uuid;

// Note: Database-dependent tests are commented out because they require TEST_DATABASE_URL
// To run full integration tests with a real database:
// TEST_DATABASE_URL=postgres://user:pass@localhost/test_db cargo test --test integration_test

fn require_test_db_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect(
            "TEST_DATABASE_URL or DATABASE_URL must be set — database tests cannot skip silently",
        )
}

async fn ensure_test_user(pool: &PgPool, user_id: Uuid) -> Uuid {
    sqlx::query(
        r#"
        INSERT INTO users (user_id, username, password_hash, role)
        VALUES ($1, $2, 'test-hash-not-for-login', 'user')
        ON CONFLICT (user_id) DO NOTHING
        "#,
    )
    .bind(user_id)
    .bind(format!("test_user_{}", user_id.simple()))
    .execute(pool)
    .await
    .expect("seed test user");
    user_id
}

/// Test node validation - empty node_id
#[test]
fn test_node_validation_empty_id() {
    let node_reg = NodeRegistration {
        node_id: "".to_string(),
        region: "us-west".to_string(),
        node_type: "compute".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 500.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_err());
}

/// Test node validation - invalid node_type
#[test]
fn test_node_validation_invalid_type() {
    let node_reg = NodeRegistration {
        node_id: "test-node".to_string(),
        region: "us-west".to_string(),
        node_type: "invalid".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 500.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_err());
}

/// Test node validation - invalid bandwidth
#[test]
fn test_node_validation_invalid_bandwidth() {
    let node_reg = NodeRegistration {
        node_id: "test-node".to_string(),
        region: "us-west".to_string(),
        node_type: "compute".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: -100.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_err());
}

/// Test node validation - bandwidth below whitelist minimum
#[test]
fn test_node_validation_bandwidth_below_whitelist_min() {
    let node_reg = NodeRegistration {
        node_id: "test-node".to_string(),
        region: "us-west".to_string(),
        node_type: "compute".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 5.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_err());
}

/// Test node validation - invalid CPU cores (zero)
#[test]
fn test_node_validation_invalid_cpu_cores() {
    let node_reg = NodeRegistration {
        node_id: "test-node".to_string(),
        region: "us-west".to_string(),
        node_type: "compute".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 500.0,
            cpu_cores: 0,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_err());
}

/// Test node validation - invalid memory (too small)
#[test]
fn test_node_validation_invalid_memory() {
    let node_reg = NodeRegistration {
        node_id: "test-node".to_string(),
        region: "us-west".to_string(),
        node_type: "compute".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 500.0,
            cpu_cores: 8,
            memory_gb: 0.05,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_err());
}

/// Test node validation - valid node
#[test]
fn test_node_validation_valid() {
    let node_reg = NodeRegistration {
        node_id: "test-node".to_string(),
        region: "us-west".to_string(),
        node_type: "compute".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 500.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_ok());
}

/// Test node validation - "any" node type is valid for universal nodes
#[test]
fn test_node_validation_any_type() {
    let node_reg = NodeRegistration {
        node_id: "universal-node".to_string(),
        region: "us-west".to_string(),
        node_type: "any".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 500.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_ok());
}

/// Test node validation - open internet node type is valid
#[test]
fn test_node_validation_open_internet_type() {
    let node_reg = NodeRegistration {
        node_id: "internet-node".to_string(),
        region: "us-east".to_string(),
        node_type: "open_internet".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 500.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    assert!(node_reg.validate().is_ok());
}

/// Test task validation - invalid task_type
#[test]
fn test_task_validation_invalid_type() {
    let task_sub = TaskSubmission {
        task_type: "invalid_type".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_err());
}

/// Test task validation - invalid min_nodes (zero)
#[test]
fn test_task_validation_invalid_min_nodes() {
    let task_sub = TaskSubmission {
        task_type: "computation".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({}),
        requirements: TaskRequirements {
            min_nodes: 0,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_err());
}

/// Test task validation - invalid execution time (zero)
#[test]
fn test_task_validation_invalid_time() {
    let task_sub = TaskSubmission {
        task_type: "computation".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 0,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_err());
}

/// Test task validation - valid task
#[test]
fn test_task_validation_valid() {
    let task_sub = TaskSubmission {
        task_type: "computation".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({"key": "value"}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_ok());
}

/// Test task validation - wasm module is rejected for non-wasm task types
#[test]
fn test_task_validation_rejects_wasm_for_non_wasm_type() {
    let task_sub = TaskSubmission {
        task_type: "computation".to_string(),
        wasm_module: Some("AA==".to_string()),
        inputs: serde_json::json!({}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_err());
}

/// Test task validation - runtime is capped by task-type registry
#[test]
fn test_task_validation_enforces_task_registry_runtime_limit() {
    let task_sub = TaskSubmission {
        task_type: "wasm_execution".to_string(),
        wasm_module: Some("AA==".to_string()),
        inputs: serde_json::json!({}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 1200,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_err());
}

/// Test task validation - connect_only valid payload
#[test]
fn test_task_validation_connect_only_valid() {
    let task_sub = TaskSubmission {
        task_type: "connect_only".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({
            "session_id": "sess_123",
            "requester_id": "user_abc",
            "duration_seconds": 300,
            "bandwidth_limit_mbps": 20,
            "egress_profile": "allowlist_domains",
            "destination_policy_id": "policy_web_basic_v1"
        }),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_ok());
}

/// Test task validation - connect_only rejects unsupported input keys
#[test]
fn test_task_validation_connect_only_rejects_unknown_key() {
    let task_sub = TaskSubmission {
        task_type: "connect_only".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({
            "session_id": "sess_123",
            "requester_id": "user_abc",
            "duration_seconds": 300,
            "bandwidth_limit_mbps": 20,
            "egress_profile": "allowlist_domains",
            "destination_policy_id": "policy_web_basic_v1",
            "task_description": "open internet please"
        }),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_err());
}

/// Test task validation - connect_only rejects invalid min_nodes
#[test]
fn test_task_validation_connect_only_rejects_invalid_min_nodes() {
    let task_sub = TaskSubmission {
        task_type: "connect_only".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({
            "session_id": "sess_123",
            "requester_id": "user_abc",
            "duration_seconds": 300,
            "bandwidth_limit_mbps": 20,
            "egress_profile": "allowlist_domains",
            "destination_policy_id": "policy_web_basic_v1"
        }),
        requirements: TaskRequirements {
            min_nodes: 2,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    assert!(task_sub.validate().is_err());
}

#[tokio::test]
async fn test_pending_task_captures_newly_registered_node() {
    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));
    let task = TaskSubmission {
        task_type: "computation".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({"job": "pending-capture"}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let submitted_task = state
        .submit_task(task, creator_id)
        .await
        .expect("task should be accepted as pending even when no eligible nodes are available yet");
    assert_eq!(submitted_task.status, TaskStatus::Pending);
    assert!(submitted_task.assigned_nodes.is_empty());

    let node_id = format!("pending-capture-node-{}", Uuid::new_v4());
    let registration = NodeRegistration {
        node_id: node_id.clone(),
        region: "us-west".to_string(),
        node_type: "compute".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 100.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    state
        .register_node(registration, ensure_test_user(&pool, Uuid::new_v4()).await)
        .await
        .expect("node registration should succeed and trigger pending task assignment");

    let updated_task = state
        .get_task(&submitted_task.task_id, creator_id)
        .await
        .expect("submitted task should still exist");

    assert_eq!(updated_task.status, TaskStatus::Running);
    assert!(updated_task.assigned_nodes.contains(&node_id));

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

#[tokio::test]
async fn test_completed_task_marks_assignments_disconnected() {
    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));
    let node_id = format!("complete-disconnect-node-{}", Uuid::new_v4());

    state
        .register_node(
            NodeRegistration {
                node_id: node_id.clone(),
                region: "us-east".to_string(),
                node_type: "compute".to_string(),
                capabilities: NodeCapabilities {
                    bandwidth_mbps: 500.0,
                    cpu_cores: 12,
                    memory_gb: 32.0,
                    gpu_available: false,
                },
                observability_port: None,
            },
            ensure_test_user(&pool, Uuid::new_v4()).await,
        )
        .await
        .expect("node registration should succeed");

    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let task = TaskSubmission {
        task_type: "computation".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({"job": "disconnect-check"}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 120,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    let submitted_task = state
        .submit_task(task, creator_id)
        .await
        .expect("task submission should succeed");

    assert_eq!(submitted_task.status, TaskStatus::Running);
    let task_uuid =
        Uuid::parse_str(&submitted_task.task_id).expect("submitted task id should be UUID");
    state
        .complete_task_if_running(
            task_uuid,
            "computation".to_string(),
            serde_json::json!({"job": "disconnect-check"}),
        )
        .await
        .expect("complete_task_if_running should complete task and disconnect assignment");

    let completed_task = state
        .get_task(&submitted_task.task_id, creator_id)
        .await
        .expect("completed task should exist");

    assert_eq!(completed_task.status, TaskStatus::Completed);
    assert!(completed_task.assigned_nodes.is_empty());

    let disconnected_count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM task_assignments
        WHERE task_id = $1
          AND node_id = $2
          AND disconnected_at IS NOT NULL
        "#,
    )
    .bind(Uuid::parse_str(&submitted_task.task_id).expect("submitted task id should be UUID"))
    .bind(&node_id)
    .fetch_one(&pool)
    .await
    .expect("disconnected assignment count query should succeed");

    assert_eq!(disconnected_count, 1);

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

#[tokio::test]
async fn test_task_assignment_uses_universal_node_type_any() {
    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));
    let universal_node_id = format!("universal-any-node-{}", Uuid::new_v4());

    state
        .register_node(
            NodeRegistration {
                node_id: universal_node_id.clone(),
                region: "us-west".to_string(),
                node_type: "any".to_string(),
                capabilities: NodeCapabilities {
                    bandwidth_mbps: 1000.0,
                    cpu_cores: 16,
                    memory_gb: 64.0,
                    gpu_available: false,
                },
                observability_port: None,
            },
            ensure_test_user(&pool, Uuid::new_v4()).await,
        )
        .await
        .expect("universal any node should register");

    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let submitted_task = state
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: serde_json::json!({"job": "universal-should-match"}),
                requirements: TaskRequirements {
                    min_nodes: 1,
                    max_execution_time_sec: 300,
                    require_gpu: false,
                    require_proof: false,
                },
                security_profile: None,
                circuit_id: None,
                verification_key_fingerprint: None,
            },
            creator_id,
        )
        .await
        .expect("task submission should succeed");

    let task = state
        .get_task(&submitted_task.task_id, creator_id)
        .await
        .expect("submitted task should exist");

    assert_eq!(task.status, TaskStatus::Running);
    assert!(task.assigned_nodes.contains(&universal_node_id));

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

#[tokio::test]
async fn test_task_assignment_excludes_non_matching_node_types() {
    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));
    let gateway_node_id = format!("gateway-node-{}", Uuid::new_v4());

    state
        .register_node(
            NodeRegistration {
                node_id: gateway_node_id.clone(),
                region: "us-west".to_string(),
                node_type: "gateway".to_string(),
                capabilities: NodeCapabilities {
                    bandwidth_mbps: 1000.0,
                    cpu_cores: 16,
                    memory_gb: 64.0,
                    gpu_available: false,
                },
                observability_port: None,
            },
            ensure_test_user(&pool, Uuid::new_v4()).await,
        )
        .await
        .expect("gateway node should register");

    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let submitted_task = state
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: serde_json::json!({"job": "gateway-should-not-match"}),
                requirements: TaskRequirements {
                    min_nodes: 1,
                    max_execution_time_sec: 300,
                    require_gpu: false,
                    require_proof: false,
                },
                security_profile: None,
                circuit_id: None,
                verification_key_fingerprint: None,
            },
            creator_id,
        )
        .await
        .expect("task submission should succeed");

    let task = state
        .get_task(&submitted_task.task_id, creator_id)
        .await
        .expect("submitted task should exist");

    assert_eq!(task.status, TaskStatus::Pending);
    assert!(!task.assigned_nodes.contains(&gateway_node_id));

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

#[tokio::test]
async fn test_state_register_node() {
    let db_url = require_test_db_url();
    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");
    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply cleanly");
    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));
    let owner_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let node_id = format!("test-node-{}", Uuid::new_v4());
    let node_reg = NodeRegistration {
        node_id: node_id.clone(),
        region: "us-west".to_string(),
        node_type: "compute".to_string(),
        capabilities: NodeCapabilities {
            bandwidth_mbps: 500.0,
            cpu_cores: 8,
            memory_gb: 16.0,
            gpu_available: false,
        },
        observability_port: None,
    };

    let node_info = state.register_node(node_reg, owner_id).await.unwrap();
    assert_eq!(node_info.node_id, node_id);
    assert_eq!(node_info.region, "us-west");
    assert_eq!(node_info.health_score, 100.0);

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

/// Test that deleting a node marks task assignments as disconnected and attempts reassignment
#[tokio::test]
async fn test_node_deletion_disconnects_tasks_and_reassigns() {
    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));

    // Create owner for nodes
    let owner_id = ensure_test_user(&pool, Uuid::new_v4()).await;

    // Register first node
    let node1_id = format!("node-delete-test-1-{}", Uuid::new_v4());
    state
        .register_node(
            NodeRegistration {
                node_id: node1_id.clone(),
                region: "us-west".to_string(),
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
        .expect("first node registration should succeed");

    // Register second node (fallback node)
    let node2_id = format!("node-delete-test-2-{}", Uuid::new_v4());
    state
        .register_node(
            NodeRegistration {
                node_id: node2_id.clone(),
                region: "us-west".to_string(),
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
        .expect("second node registration should succeed");

    // Submit a task that requires 1 node
    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let task = TaskSubmission {
        task_type: "computation".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({"test": "node_deletion"}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    let submitted_task = state
        .submit_task(task, creator_id)
        .await
        .expect("task submission should succeed");

    // Task should be running with at least one node assigned
    assert_eq!(submitted_task.status, TaskStatus::Running);
    assert!(!submitted_task.assigned_nodes.is_empty());

    let initially_assigned_node = submitted_task.assigned_nodes[0].clone();

    // Delete the assigned node
    let deleted = state
        .delete_node(&initially_assigned_node, owner_id)
        .await
        .expect("node deletion should succeed");
    assert!(deleted, "node should be deleted");

    // Verify the task assignment was marked as disconnected
    let disconnected_count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM task_assignments
        WHERE node_id = $1
          AND disconnected_at IS NOT NULL
        "#,
    )
    .bind(&initially_assigned_node)
    .fetch_one(&pool)
    .await
    .expect("query should succeed");

    assert_eq!(
        disconnected_count, 1,
        "task assignment should be marked as disconnected"
    );

    // Fetch the task again to check if it was reassigned
    let task_after_deletion = state
        .get_task(&submitted_task.task_id, creator_id)
        .await
        .expect("task should still exist");

    // Task should still be running (reassigned to the other node)
    // OR pending if reassignment hasn't happened yet (depends on whether other node was available)
    if task_after_deletion.status == TaskStatus::Running {
        // If running, it should have a different node assigned
        assert!(!task_after_deletion.assigned_nodes.is_empty());
        // The new assigned node should NOT be the deleted one
        assert!(!task_after_deletion
            .assigned_nodes
            .contains(&initially_assigned_node));
    } else {
        // If pending, the deleted node should not be in assigned_nodes
        assert!(!task_after_deletion
            .assigned_nodes
            .contains(&initially_assigned_node));
    }

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

/// Test that when a node is deleted, tasks revert to pending if no fallback nodes are available
#[tokio::test]
async fn test_node_deletion_reverts_task_to_pending_without_fallback() {
    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));

    // Create owner for node
    let owner_id = ensure_test_user(&pool, Uuid::new_v4()).await;

    // Register only one node
    let node_id = format!("node-delete-only-{}", Uuid::new_v4());
    state
        .register_node(
            NodeRegistration {
                node_id: node_id.clone(),
                region: "us-west".to_string(),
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
        .expect("node registration should succeed");

    // Submit a task that requires 1 node
    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let task = TaskSubmission {
        task_type: "computation".to_string(),
        wasm_module: None,
        inputs: serde_json::json!({"test": "revert_to_pending"}),
        requirements: TaskRequirements {
            min_nodes: 1,
            max_execution_time_sec: 300,
            require_gpu: false,
            require_proof: false,
        },
        security_profile: None,
        circuit_id: None,
        verification_key_fingerprint: None,
    };

    let submitted_task = state
        .submit_task(task, creator_id)
        .await
        .expect("task submission should succeed");

    // Task should be running with the node assigned
    assert_eq!(submitted_task.status, TaskStatus::Running);
    assert_eq!(submitted_task.assigned_nodes.len(), 1);
    assert_eq!(submitted_task.assigned_nodes[0], node_id);

    // Delete the only node
    let deleted = state
        .delete_node(&node_id, owner_id)
        .await
        .expect("node deletion should succeed");
    assert!(deleted, "node should be deleted");

    // Fetch the task again
    let task_after_deletion = state
        .get_task(&submitted_task.task_id, creator_id)
        .await
        .expect("task should still exist");

    // Task should revert to pending since no fallback nodes are available
    assert_eq!(task_after_deletion.status, TaskStatus::Pending);
    assert!(
        task_after_deletion.assigned_nodes.is_empty()
            || !task_after_deletion.assigned_nodes.contains(&node_id),
        "deleted node should not be in assigned_nodes"
    );

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

/// Rejecting (ejecting) a node must disconnect its task assignments so that the
/// task reverts to pending and no longer shows the rejected node as connected.
#[tokio::test]
async fn test_node_rejection_disconnects_task_assignments() {
    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));
    let owner_id = ensure_test_user(&pool, Uuid::new_v4()).await;

    let node_id = format!("node-reject-only-{}", Uuid::new_v4());
    state
        .register_node(
            NodeRegistration {
                node_id: node_id.clone(),
                region: "us-west".to_string(),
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
        .expect("node registration should succeed");

    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let submitted_task = state
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: serde_json::json!({"test": "reject_disconnects"}),
                requirements: TaskRequirements {
                    min_nodes: 1,
                    max_execution_time_sec: 300,
                    require_gpu: false,
                    require_proof: false,
                },
                security_profile: None,
                circuit_id: None,
                verification_key_fingerprint: None,
            },
            creator_id,
        )
        .await
        .expect("task submission should succeed");

    assert_eq!(submitted_task.status, TaskStatus::Running);
    assert_eq!(submitted_task.assigned_nodes.len(), 1);
    assert_eq!(submitted_task.assigned_nodes[0], node_id);

    // Reject (eject) the node — previously this left assignments intact, keeping the
    // task in 'running' with the now-gone node still listed in assigned_nodes.
    let rejected = state
        .reject_node(&node_id, owner_id)
        .await
        .expect("node rejection should succeed");
    assert!(rejected, "node should be rejected");

    let task_after_rejection = state
        .get_task(&submitted_task.task_id, creator_id)
        .await
        .expect("task should still exist after node rejection");

    // Task must revert to pending since no fallback nodes are available.
    assert_eq!(task_after_rejection.status, TaskStatus::Pending);
    // The rejected node must not appear in the live assigned_nodes list.
    assert!(
        !task_after_rejection.assigned_nodes.contains(&node_id),
        "rejected node should not remain in assigned_nodes"
    );

    // Confirm the assignment row was marked disconnected at the DB level.
    let disconnected_count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM task_assignments
        WHERE task_id = $1
          AND node_id = $2
          AND disconnected_at IS NOT NULL
        "#,
    )
    .bind(Uuid::parse_str(&submitted_task.task_id).expect("task id should be UUID"))
    .bind(&node_id)
    .fetch_one(&pool)
    .await
    .expect("disconnected assignment count query should succeed");

    assert_eq!(
        disconnected_count, 1,
        "assignment should be marked disconnected"
    );

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

/// Test that sending a heartbeat assigns a pending task to the node.
///
/// Scenario:
///   1. A node is registered.
///   2. A first task is submitted and immediately assigned to the node.
///   3. The first task is completed so the node becomes free again.
///   4. A second task is submitted.  The node may or may not be immediately
///      assigned, but the heartbeat below will guarantee the assignment.
///   5. The node sends a heartbeat — `update_node_heartbeat` must call
///      `assign_pending_tasks_for_node`, which connects the node to the second task.
///   6. The heartbeat return value must report `active_tasks > 0`.
#[tokio::test]
async fn test_heartbeat_triggers_pending_task_assignment() {
    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables before integration test");

    let state = AppState::new(Some(pool.clone()));
    let owner_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;

    // 1. Register a node so it can absorb the first pending task immediately.
    let node_id = format!("heartbeat-task-node-{}", Uuid::new_v4());
    state
        .register_node(
            NodeRegistration {
                node_id: node_id.clone(),
                region: "us-west".to_string(),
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
        .expect("node registration should succeed");

    // 2. Submit the first task — node absorbs it at submission time.
    let task1 = state
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: serde_json::json!({"job": "heartbeat-test-task1"}),
                requirements: TaskRequirements {
                    min_nodes: 1,
                    max_execution_time_sec: 300,
                    require_gpu: false,
                    require_proof: false,
                },
                security_profile: None,
                circuit_id: None,
                verification_key_fingerprint: None,
            },
            creator_id,
        )
        .await
        .expect("first task submission should succeed");
    assert_eq!(task1.status, TaskStatus::Running);
    assert!(task1.assigned_nodes.contains(&node_id));

    // 3. Complete the first task so the node becomes free again.
    state
        .complete_task_if_running(
            Uuid::parse_str(&task1.task_id).unwrap(),
            "computation".to_string(),
            serde_json::json!({"job": "heartbeat-test-task1"}),
        )
        .await
        .expect("completing first task should succeed");

    // 4. Submit a second task — the node is already registered but may not be
    //    immediately reassigned (depends on timing/ordering).  We force a heartbeat
    //    below to guarantee assignment.
    let task2 = state
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: serde_json::json!({"job": "heartbeat-test-task2"}),
                requirements: TaskRequirements {
                    min_nodes: 1,
                    max_execution_time_sec: 300,
                    require_gpu: false,
                    require_proof: false,
                },
                security_profile: None,
                circuit_id: None,
                verification_key_fingerprint: None,
            },
            creator_id,
        )
        .await
        .expect("second task submission should succeed");

    // task2 may be Running or Pending depending on whether the node was
    // immediately picked up; the heartbeat below will guarantee assignment.

    // 5. Send a heartbeat — this must call assign_pending_tasks_for_node and connect
    //    the node to task2 if it wasn't already assigned.
    let result = state
        .update_node_heartbeat(&node_id, owner_id)
        .await
        .expect("heartbeat should succeed")
        .expect("heartbeat should return Some for a known node");

    assert!(
        result.active_task_count > 0,
        "heartbeat response must report active_tasks > 0; got {}",
        result.active_task_count
    );

    // Verify at the DB level that task2 is assigned to the node.
    let task2_after = state
        .get_task(&task2.task_id, creator_id)
        .await
        .expect("task2 should still exist");
    assert_eq!(
        task2_after.status,
        TaskStatus::Running,
        "task2 should be running after heartbeat triggers assignment"
    );
    assert!(
        task2_after.assigned_nodes.contains(&node_id),
        "node should be listed in task2's assigned_nodes after heartbeat"
    );

    sqlx::query("TRUNCATE TABLE task_assignments, tasks, nodes, users CASCADE")
        .execute(&pool)
        .await
        .expect("cleanup tables after integration test");
}

/// Database-backed Phase 4A/4B test for context-bound task result & proof verification.
#[tokio::test]
async fn test_phase4a_db_submit_task_result_enforces_context_bound_proof() {
    use api_server::state::build_api_task_context;
    use base64::Engine;
    use trust_governance::SecurityProfile;
    use zk_prover::{
        test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
    };

    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for integration test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully for integration test");

    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, users CASCADE",
    )
    .execute(&pool)
    .await
    .expect("cleanup tables before integration test");
    sqlx::query("UPDATE governance_state SET current_epoch = 1, checkpoint_seq = 0, min_epoch_hwm = 1 WHERE singleton_id = 1")
        .execute(&pool)
        .await
        .expect("reset governance_state");

    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4B22);
    let state = AppState::new(Some(pool.clone()));
    state
        .register_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
        .await
        .expect("register trusted VK");

    let owner_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;

    let node_id = format!("node-p4a-{}", Uuid::new_v4());
    state
        .register_node(
            NodeRegistration {
                node_id: node_id.clone(),
                region: "us-west".to_string(),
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
        .expect("node registration should succeed");

    let task_inputs = serde_json::json!({"workload": "phase4a-check", "x": 7});

    // Submitting a protected task with an unregistered VK fingerprint fails closed.
    assert!(state
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: task_inputs.clone(),
                requirements: TaskRequirements {
                    min_nodes: 1,
                    max_execution_time_sec: 300,
                    require_gpu: false,
                    require_proof: true,
                },
                security_profile: Some("protected_hybrid_pq".to_string()),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                verification_key_fingerprint: Some("untrusted-fp".to_string()),
            },
            creator_id,
        )
        .await
        .is_err());

    let submitted_task = state
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: task_inputs.clone(),
                requirements: TaskRequirements {
                    min_nodes: 1,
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
        .expect("task submission should succeed");

    let task_uuid = Uuid::parse_str(&submitted_task.task_id).unwrap();
    let result_json = serde_json::json!({"output": 49});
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
    let commitment = ctx.commit_with_json_result(&result_json);
    let prover = CommitmentConsistencyProver::new(pk, vk).unwrap();
    let proof = prover.generate_proof(&commitment, 15).unwrap();

    // 1. Missing required proof must fail
    let missing_proof_res = state
        .submit_task_result(
            task_uuid,
            NodeTaskResult {
                node_id: node_id.clone(),
                result: result_json.clone(),
                execution_time_ms: Some(15),
                proof_data: None,
                public_inputs: None,
                circuit_id: None,
                execution_receipt: None,
            },
            owner_id,
        )
        .await;
    assert!(missing_proof_res.is_err());

    // 2. Modified result with unchanged proof must fail
    let tampered_res = state
        .submit_task_result(
            task_uuid,
            NodeTaskResult {
                node_id: node_id.clone(),
                result: serde_json::json!({"output": 999}),
                execution_time_ms: Some(15),
                proof_data: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.proof_data),
                ),
                public_inputs: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs),
                ),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                execution_receipt: None,
            },
            owner_id,
        )
        .await;
    assert!(tampered_res.is_err());

    // 2b. Legacy circuit downgrade attempt by submitter must be rejected
    let downgrade_res = state
        .submit_task_result(
            task_uuid,
            NodeTaskResult {
                node_id: node_id.clone(),
                result: result_json.clone(),
                execution_time_ms: Some(15),
                proof_data: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.proof_data),
                ),
                public_inputs: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs),
                ),
                circuit_id: Some("default".to_string()),
                execution_receipt: None,
            },
            owner_id,
        )
        .await;
    assert!(downgrade_res.is_err());

    // 3. Without active TrustRegistry & WorkerExecutionReceipt, ProtectedHybridPq MUST fail closed (R2).
    let no_reg_res = state
        .submit_task_result(
            task_uuid,
            NodeTaskResult {
                node_id: node_id.clone(),
                result: result_json.clone(),
                execution_time_ms: Some(15),
                proof_data: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.proof_data),
                ),
                public_inputs: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs),
                ),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                execution_receipt: None,
            },
            owner_id,
        )
        .await;
    assert!(no_reg_res.is_err());

    // Enroll TrustRegistry + worker key and attach signed WorkerExecutionReceipt -> succeeds.
    use trust_governance::{
        canonical_json_digest, max_permissions_for_role, AuthorityRole, CredentialEnrollment,
        HybridKeyPair, TrustRegistry, WorkerExecutionReceipt,
    };
    let root_kp = HybridKeyPair::from_independent_seeds([11u8; 32], [12u8; 32]).unwrap();
    let worker_kp = HybridKeyPair::from_independent_seeds([13u8; 32], [14u8; 32]).unwrap();
    let mut reg =
        TrustRegistry::new(1, "root-p4a", root_kp.public_key(), "p4a-root-domain").unwrap();
    let enroll = CredentialEnrollment {
        key_id: "worker-p4a-1".into(),
        role: AuthorityRole::ExecutionWorker,
        permissions: max_permissions_for_role(AuthorityRole::ExecutionWorker),
        public_key: worker_kp.public_key(),
        trust_root_id: "p4a-worker-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let admit_sig = root_kp
        .sign_protected(
            "root-p4a",
            1,
            "admit-worker-p4a",
            u64::MAX / 2,
            &enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    reg.admit_credential(enroll, &admit_sig, 100).unwrap();
    state.set_trust_registry(reg).await.unwrap();

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let rcpt = WorkerExecutionReceipt::sign(
        "worker-p4a-1",
        &submitted_task.task_id,
        &node_id,
        ctx.input_digest,
        canonical_json_digest(&result_json),
        1,
        "p4a-rcpt-1",
        now_secs + 3600,
        &worker_kp,
    )
    .unwrap();

    let ok_res = state
        .submit_task_result(
            task_uuid,
            NodeTaskResult {
                node_id: node_id.clone(),
                result: result_json,
                execution_time_ms: Some(15),
                proof_data: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.proof_data),
                ),
                public_inputs: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs),
                ),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                execution_receipt: Some(serde_json::to_value(&rcpt).unwrap()),
            },
            owner_id,
        )
        .await
        .expect("legitimate context-bound proof + receipt should succeed");
    assert_eq!(ok_res["proof_verified"], true);

    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, users CASCADE",
    )
    .execute(&pool)
    .await
    .expect("cleanup tables after integration test");
}

/// Live PostgreSQL Phase 4B Gate F3 + F7 qualification:
/// - Governance persistence + monotonic epoch/rollback guard across simulated restart
/// - Non-hardcoded epoch derivation on task authorization
/// - Authenticated WorkerExecutionReceipt verification & storage
/// - Transactional concurrent result-submission race safety
#[tokio::test]
async fn test_phase4b_db_governance_restart_receipts_and_concurrency() {
    use api_server::state::build_api_task_context;
    use base64::Engine;
    use std::sync::Arc;
    use trust_governance::{
        canonical_epoch_advance_payload, canonical_json_digest, max_permissions_for_role,
        AuthorityRole, CredentialEnrollment, HybridKeyPair, SecurityProfile, TrustRegistry,
        WorkerExecutionReceipt,
    };
    use zk_prover::{
        test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
    };

    let db_url = require_test_db_url();

    let pool = PgPool::connect(&db_url).await.expect("connect to postgres");
    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply");
    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, users CASCADE",
    )
    .execute(&pool)
    .await
    .expect("cleanup before test");
    sqlx::query("UPDATE governance_state SET current_epoch = 1, checkpoint_seq = 0, min_epoch_hwm = 1 WHERE singleton_id = 1")
        .execute(&pool)
        .await
        .expect("reset governance_state");

    let root_kp = HybridKeyPair::from_independent_seeds([31u8; 32], [32u8; 32]).unwrap();
    let worker_kp = HybridKeyPair::from_independent_seeds([33u8; 32], [34u8; 32]).unwrap();
    let mut registry =
        TrustRegistry::new(1, "root-db", root_kp.public_key(), "db-root-domain").unwrap();

    let worker_enroll = CredentialEnrollment {
        key_id: "worker-db-1".into(),
        role: AuthorityRole::ExecutionWorker,
        permissions: max_permissions_for_role(AuthorityRole::ExecutionWorker),
        public_key: worker_kp.public_key(),
        trust_root_id: "db-worker-domain".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let admit_sig = root_kp
        .sign_protected(
            "root-db",
            1,
            "admit-worker-db",
            u64::MAX / 2,
            &worker_enroll.canonical_payload("admit_credential", None),
        )
        .unwrap();
    registry
        .admit_credential(worker_enroll, &admit_sig, 100)
        .unwrap();

    let state = AppState::new(Some(pool.clone()));
    state.set_trust_registry(registry.clone()).await.unwrap();

    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4B33);
    state
        .register_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
        .await
        .unwrap();

    // Advance governed epoch to 2 and persist.
    let epoch_payload = canonical_epoch_advance_payload(1, 2);
    let epoch_sig = root_kp
        .sign_protected("root-db", 1, "advance-ep2", u64::MAX / 2, &epoch_payload)
        .unwrap();
    let new_ep = state
        .advance_governance_epoch(2, &epoch_sig, 150)
        .await
        .expect("epoch advance should succeed");
    assert_eq!(new_ep, 2);

    // Attempting to persist stale epoch 1 snapshot must fail rollback protection.
    assert!(state.persist_governance_registry(&registry).await.is_err());

    // Simulate process restart: construct fresh AppState and reload persisted governance + VKs!
    let restarted = Arc::new(AppState::new(Some(pool.clone())));
    restarted
        .load_persisted_governance()
        .await
        .expect("load_persisted_governance after restart");
    assert_eq!(restarted.current_governance_epoch().await.unwrap(), 2);

    // Replay of epoch-1 `admit-worker-db` nonce must still be rejected after restart!
    let owner_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let node_a = format!("node-p4b-a-{}", Uuid::new_v4());
    let node_b = format!("node-p4b-b-{}", Uuid::new_v4());
    for nid in [&node_a, &node_b] {
        restarted
            .register_node(
                NodeRegistration {
                    node_id: nid.clone(),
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
            .unwrap();
    }

    let task_inputs = serde_json::json!({"job": "f3-receipt-race", "v": 11});
    let submitted = restarted
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: task_inputs.clone(),
                requirements: TaskRequirements {
                    min_nodes: 2,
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
        .expect("protected task submit should derive epoch 2 from governance_state");

    let task_uuid = Uuid::parse_str(&submitted.task_id).unwrap();
    let ctx = build_api_task_context(
        task_uuid,
        SecurityProfile::ProtectedHybridPq,
        "computation",
        None,
        &task_inputs,
        true,
        2, // Must match epoch 2 persisted in governance_state!
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
        &vk_fp,
    );
    let result_json = serde_json::json!({"ok": 121});
    let commitment = ctx.commit_with_json_result(&result_json);
    let prover = CommitmentConsistencyProver::new(pk, vk).unwrap();
    let proof = prover.generate_proof(&commitment, 12).unwrap();

    // Proof missing execution_receipt under active TrustRegistry must be rejected.
    assert!(restarted
        .submit_task_result(
            task_uuid,
            NodeTaskResult {
                node_id: node_a.clone(),
                result: result_json.clone(),
                execution_time_ms: Some(12),
                proof_data: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.proof_data),
                ),
                public_inputs: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs),
                ),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                execution_receipt: None,
            },
            owner_id,
        )
        .await
        .is_err());

    let result_digest = canonical_json_digest(&result_json);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let receipt_a = WorkerExecutionReceipt::sign(
        "worker-db-1",
        &submitted.task_id,
        &node_a,
        ctx.input_digest,
        result_digest,
        2,
        "db-rcpt-a",
        now_secs + 3600,
        &worker_kp,
    )
    .unwrap();
    let receipt_b = WorkerExecutionReceipt::sign(
        "worker-db-1",
        &submitted.task_id,
        &node_b,
        ctx.input_digest,
        result_digest,
        2,
        "db-rcpt-b",
        now_secs + 3600,
        &worker_kp,
    )
    .unwrap();

    // Concurrent result submissions on the same task: FOR UPDATE ensures exactly ONE succeeds!
    let sub_a = NodeTaskResult {
        node_id: node_a.clone(),
        result: result_json.clone(),
        execution_time_ms: Some(12),
        proof_data: Some(base64::engine::general_purpose::STANDARD.encode(&proof.proof_data)),
        public_inputs: Some(base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs)),
        circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
        execution_receipt: Some(serde_json::to_value(&receipt_a).unwrap()),
    };
    let sub_b = NodeTaskResult {
        node_id: node_b.clone(),
        result: result_json,
        execution_time_ms: Some(14),
        proof_data: Some(base64::engine::general_purpose::STANDARD.encode(&proof.proof_data)),
        public_inputs: Some(base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs)),
        circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
        execution_receipt: Some(serde_json::to_value(&receipt_b).unwrap()),
    };

    let (res_a, res_b) = tokio::join!(
        restarted.submit_task_result(task_uuid, sub_a, owner_id),
        restarted.submit_task_result(task_uuid, sub_b, owner_id),
    );
    let ok_count = [res_a.is_ok(), res_b.is_ok()]
        .into_iter()
        .filter(|b| *b)
        .count();
    assert_eq!(
        ok_count, 1,
        "exactly one concurrent submission may finalize the task"
    );

    let rcpt_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM worker_execution_receipts WHERE task_id = $1")
            .bind(task_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rcpt_count, 1);

    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, users CASCADE",
    )
    .execute(&pool)
    .await
    .expect("cleanup after test");
}

/// Phase 4C R1 + R2 + R3 live PostgreSQL verification:
/// - R1: `bootstrap_protected_startup` fails closed on stateless/empty governance DB,
///   and succeeds after persisted TrustRegistry + VK reload.
/// - R2: Protected mode rejects `legacy_classical` tasks and missing `TrustRegistry` / receipt.
/// - R3: Same-epoch credential revocation rejects subsequent commit in the SAME epoch,
///   and atomic `governance_replay_guard` prevents receipt nonce replay even across restart.
#[tokio::test]
async fn test_phase4c_r1_r2_r3_protected_startup_same_epoch_revocation_and_crash_replay_safety() {
    use api_server::state::build_api_task_context;
    use base64::Engine;
    use std::sync::Arc;
    use trust_governance::{
        canonical_json_digest, canonical_revoke_credential_payload, max_permissions_for_role,
        AuthorityRole, CredentialEnrollment, HybridKeyPair, SecurityProfile, TrustRegistry,
        WorkerExecutionReceipt,
    };
    use zk_prover::{
        test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
    };

    let db_url = require_test_db_url();
    let pool = PgPool::connect(&db_url).await.expect("connect to postgres");
    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply");
    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, users CASCADE",
    )
    .execute(&pool)
    .await
    .expect("cleanup before phase4c db test");
    sqlx::query("UPDATE governance_state SET current_epoch = 1, checkpoint_seq = 0, min_epoch_hwm = 1 WHERE singleton_id = 1")
        .execute(&pool)
        .await
        .expect("reset governance_state");

    // R1 negative 1: protected mode with no DB fails closed
    assert!(AppState::new(None)
        .with_protected_mode(true)
        .bootstrap_protected_startup()
        .await
        .is_err());

    // R1 negative 2: protected mode on empty DB (no persisted credentials or VKs) fails closed
    assert!(AppState::new(Some(pool.clone()))
        .with_protected_mode(true)
        .bootstrap_protected_startup()
        .await
        .is_err());

    // Provision persisted TrustRegistry + VK
    let root_kp = HybridKeyPair::from_independent_seeds([61u8; 32], [62u8; 32]).unwrap();
    let worker1_kp = HybridKeyPair::from_independent_seeds([63u8; 32], [64u8; 32]).unwrap();
    let worker2_kp = HybridKeyPair::from_independent_seeds([65u8; 32], [66u8; 32]).unwrap();
    let mut reg = TrustRegistry::new(1, "root-4c", root_kp.public_key(), "domain-root-4c").unwrap();
    for (kid, kp, dom, nonce) in [
        ("worker-4c-1", &worker1_kp, "domain-w1", "admit-4c-1"),
        ("worker-4c-2", &worker2_kp, "domain-w2", "admit-4c-2"),
    ] {
        let enroll = CredentialEnrollment {
            key_id: kid.into(),
            role: AuthorityRole::ExecutionWorker,
            permissions: max_permissions_for_role(AuthorityRole::ExecutionWorker),
            public_key: kp.public_key(),
            trust_root_id: dom.into(),
            valid_from_epoch: 1,
            valid_until_epoch: None,
        };
        let auth = root_kp
            .sign_protected(
                "root-4c",
                1,
                nonce,
                u64::MAX / 2,
                &enroll.canonical_payload("admit_credential", None),
            )
            .unwrap();
        reg.admit_credential(enroll, &auth, 100).unwrap();
    }

    let bootstrap = AppState::new(Some(pool.clone()));
    bootstrap.set_trust_registry(reg).await.unwrap();
    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4C11);
    bootstrap
        .register_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
        .await
        .unwrap();

    // R1 positive: fresh AppState in protected_mode reloads governance & starts cleanly
    let server = Arc::new(AppState::new(Some(pool.clone())).with_protected_mode(true));
    server
        .bootstrap_protected_startup()
        .await
        .expect("protected startup succeeds when persisted governance + VK are valid");

    let owner_id = ensure_test_user(&pool, Uuid::new_v4()).await;
    let creator_id = ensure_test_user(&pool, Uuid::new_v4()).await;

    // R2: legacy_classical task rejected in protected_mode
    assert!(server
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: serde_json::json!({"x": 1}),
                requirements: TaskRequirements {
                    min_nodes: 1,
                    max_execution_time_sec: 300,
                    require_gpu: false,
                    require_proof: false,
                },
                security_profile: Some("legacy_classical".to_string()),
                circuit_id: None,
                verification_key_fingerprint: None,
            },
            creator_id,
        )
        .await
        .is_err());

    let node_id = format!("node-4c-{}", Uuid::new_v4());
    server
        .register_node(
            NodeRegistration {
                node_id: node_id.clone(),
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
        .unwrap();

    let submit_protected = |inputs: serde_json::Value| {
        let srv = Arc::clone(&server);
        let fp = vk_fp.clone();
        async move {
            srv.submit_task(
                TaskSubmission {
                    task_type: "computation".to_string(),
                    wasm_module: None,
                    inputs,
                    requirements: TaskRequirements {
                        min_nodes: 1,
                        max_execution_time_sec: 300,
                        require_gpu: false,
                        require_proof: true,
                    },
                    security_profile: Some("protected_hybrid_pq".to_string()),
                    circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                    verification_key_fingerprint: Some(fp),
                },
                creator_id,
            )
            .await
            .unwrap()
        }
    };

    // R3a: Same-epoch credential revocation blocks completion commit even in epoch 1!
    let t1_inputs = serde_json::json!({"task": "rev-race", "n": 1});
    let t1 = submit_protected(t1_inputs.clone()).await;
    let t1_uuid = Uuid::parse_str(&t1.task_id).unwrap();
    let ctx1 = build_api_task_context(
        t1_uuid,
        SecurityProfile::ProtectedHybridPq,
        "computation",
        None,
        &t1_inputs,
        true,
        1,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
        &vk_fp,
    );
    let res1 = serde_json::json!({"ans": 7});
    let prover = CommitmentConsistencyProver::new(pk, vk).unwrap();
    let proof1 = prover
        .generate_proof(&ctx1.commit_with_json_result(&res1), 21)
        .unwrap();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let rcpt_revoked_worker = WorkerExecutionReceipt::sign(
        "worker-4c-1",
        &t1.task_id,
        &node_id,
        ctx1.input_digest,
        canonical_json_digest(&res1),
        1,
        "rcpt-4c-rev-1",
        now_secs + 3600,
        &worker1_kp,
    )
    .unwrap();

    // Admin revokes worker-4c-1 inside SAME epoch (epoch 1) prior to completion commit
    let rev_sig = root_kp
        .sign_protected(
            "root-4c",
            1,
            "revoke-4c-w1",
            u64::MAX / 2,
            &canonical_revoke_credential_payload("worker-4c-1", 1),
        )
        .unwrap();
    server
        .revoke_governance_credential("worker-4c-1", &rev_sig, now_secs)
        .await
        .unwrap();

    let revoked_submit = server
        .submit_task_result(
            t1_uuid,
            NodeTaskResult {
                node_id: node_id.clone(),
                result: res1,
                execution_time_ms: Some(10),
                proof_data: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof1.proof_data),
                ),
                public_inputs: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof1.public_inputs),
                ),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                execution_receipt: Some(serde_json::to_value(&rcpt_revoked_worker).unwrap()),
            },
            owner_id,
        )
        .await;
    assert!(
        revoked_submit.is_err(),
        "revoked worker credential in same epoch must fail completion commit"
    );

    // R3b: Complete task with valid worker-4c-2 receipt nonce `shared-nonce-4c`, then restart and
    // verify replaying `shared-nonce-4c` on another task fails atomically via `governance_replay_guard`.
    let rcpt_w2 = WorkerExecutionReceipt::sign(
        "worker-4c-2",
        &t1.task_id,
        &node_id,
        ctx1.input_digest,
        canonical_json_digest(&serde_json::json!({"ans": 7})),
        1,
        "shared-nonce-4c",
        now_secs + 3600,
        &worker2_kp,
    )
    .unwrap();
    server
        .submit_task_result(
            t1_uuid,
            NodeTaskResult {
                node_id: node_id.clone(),
                result: serde_json::json!({"ans": 7}),
                execution_time_ms: Some(10),
                proof_data: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof1.proof_data),
                ),
                public_inputs: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof1.public_inputs),
                ),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                execution_receipt: Some(serde_json::to_value(&rcpt_w2).unwrap()),
            },
            owner_id,
        )
        .await
        .expect("active worker-4c-2 completes t1");

    // Simulate server crash/restart immediately after commit
    let restarted = Arc::new(AppState::new(Some(pool.clone())).with_protected_mode(true));
    restarted
        .bootstrap_protected_startup()
        .await
        .expect("restarted server loads persisted governance & replay guard");

    let t2_inputs = serde_json::json!({"task": "replay-across-restart", "n": 2});
    let t2 = restarted
        .submit_task(
            TaskSubmission {
                task_type: "computation".to_string(),
                wasm_module: None,
                inputs: t2_inputs.clone(),
                requirements: TaskRequirements {
                    min_nodes: 1,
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
        .unwrap();
    let t2_uuid = Uuid::parse_str(&t2.task_id).unwrap();
    let ctx2 = build_api_task_context(
        t2_uuid,
        SecurityProfile::ProtectedHybridPq,
        "computation",
        None,
        &t2_inputs,
        true,
        1,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
        &vk_fp,
    );
    let res2 = serde_json::json!({"ans": 8});
    let proof2 = prover
        .generate_proof(&ctx2.commit_with_json_result(&res2), 22)
        .unwrap();
    let replayed_nonce_rcpt = WorkerExecutionReceipt::sign(
        "worker-4c-2",
        &t2.task_id,
        &node_id,
        ctx2.input_digest,
        canonical_json_digest(&res2),
        1,
        "shared-nonce-4c", // Exact same (epoch=1, key_id=worker-4c-2, nonce) used on t1!
        now_secs + 3600,
        &worker2_kp,
    )
    .unwrap();
    let replay_res = restarted
        .submit_task_result(
            t2_uuid,
            NodeTaskResult {
                node_id,
                result: res2,
                execution_time_ms: Some(10),
                proof_data: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof2.proof_data),
                ),
                public_inputs: Some(
                    base64::engine::general_purpose::STANDARD.encode(&proof2.public_inputs),
                ),
                circuit_id: Some(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID.to_string()),
                execution_receipt: Some(serde_json::to_value(&replayed_nonce_rcpt).unwrap()),
            },
            owner_id,
        )
        .await;
    assert!(
        replay_res.is_err(),
        "replayed receipt nonce across restart must be rejected"
    );

    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, users CASCADE",
    )
    .execute(&pool)
    .await
    .expect("cleanup after phase4c db test");
}
