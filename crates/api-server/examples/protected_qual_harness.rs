// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Deterministic non-production governance fixture & runtime verification harness
//! for hosted protected deployment qualification (`AMBIENT_PROTECTED_MODE=true`).

use anyhow::{Context, Result};
use api_server::{
    auth::{AuthConfig, Claims},
    db::{self, migrator},
    models::NodeCapabilities,
    sqlx,
    state::{build_api_task_context, AppState},
};
use base64::Engine;
use jsonwebtoken::{encode, EncodingKey, Header};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use trust_governance::{
    canonical_json_digest, canonical_revoke_credential_payload, max_permissions_for_role,
    AuthorityRole, CredentialEnrollment, HybridKeyPair, SecurityProfile, TrustRegistry,
    WorkerExecutionReceipt,
};
use uuid::Uuid;
use zk_prover::{
    test_fixtures::insecure_test_setup_with_seed, CommitmentConsistencyProver,
    EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
};

fn root_kp() -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds([61u8; 32], [62u8; 32]).expect("static root seed")
}

fn worker_kp() -> HybridKeyPair {
    HybridKeyPair::from_independent_seeds([63u8; 32], [64u8; 32]).expect("static worker seed")
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    match cmd {
        "seed-db" => seed_db().await,
        "sign-result" => sign_result(&args[2..]).await,
        "revoke-worker" => revoke_worker(args.get(2).map(String::as_str).unwrap_or("worker-qual-1")).await,
        "seed-cli-gov" => {
            let dir = PathBuf::from(
                args.get(2)
                    .context("usage: seed-cli-gov <governance_dir>")?,
            );
            seed_cli_gov(dir)
        }
        "smoke-gateway" => {
            let gw = args.get(2).context("usage: smoke-gateway <gw_addr> <proxy_addr>")?;
            let proxy = args.get(3).context("usage: smoke-gateway <gw_addr> <proxy_addr>")?;
            smoke_gateway(gw, proxy).await
        }
        _ => anyhow::bail!(
            "usage: protected_qual_harness <seed-db|sign-result|revoke-worker|seed-cli-gov|smoke-gateway> ..."
        ),
    }
}

async fn seed_db() -> Result<()> {
    let db_cfg =
        db::DatabaseConfig::from_env()?.context("DATABASE_URL must be configured for seed-db")?;
    let pool = db::create_pool(&db_cfg).await?;
    migrator().await?.run(&pool).await?;

    sqlx::query(
        "TRUNCATE TABLE worker_execution_receipts, authorized_task_contexts, trusted_verifier_keys, governance_replay_guard, governance_policy_versions, governance_credentials, task_assignments, tasks, nodes, refresh_tokens, api_keys, users CASCADE",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "UPDATE governance_state SET current_epoch = 1, checkpoint_seq = 0, min_epoch_hwm = 1 WHERE singleton_id = 1",
    )
    .execute(&pool)
    .await?;

    let root = root_kp();
    let worker = worker_kp();
    let mut reg = TrustRegistry::new(1, "root-qual", root.public_key(), "qual-root")?;
    let enroll = CredentialEnrollment {
        key_id: "worker-qual-1".into(),
        role: AuthorityRole::ExecutionWorker,
        permissions: max_permissions_for_role(AuthorityRole::ExecutionWorker),
        public_key: worker.public_key(),
        trust_root_id: "qual-worker-1".into(),
        valid_from_epoch: 1,
        valid_until_epoch: None,
    };
    let admit_auth = root.sign_protected(
        "root-qual",
        1,
        "admit-qual-w1",
        u64::MAX / 2,
        &enroll.canonical_payload("admit_credential", None),
    )?;
    reg.admit_credential(enroll, &admit_auth, 100)?;

    let app_state = AppState::new(Some(pool.clone()));
    app_state
        .set_trust_registry(reg)
        .await
        .map_err(|e| anyhow::anyhow!("set_trust_registry failed: {e:?}"))?;
    let (_pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4C15);
    app_state
        .register_trusted_vk(EXPERIMENTAL_COMMITMENT_CIRCUIT_ID, &vk)
        .await
        .map_err(|e| anyhow::anyhow!("register_trusted_vk failed: {e:?}"))?;

    // Insert deterministic non-production operator user matching AuthConfig JWT secret.
    let user_id = Uuid::parse_str("11111111-1111-4111-8111-111111111111")?;
    sqlx::query(
        "INSERT INTO users (user_id, username, email, password_hash, role) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(user_id)
    .bind("qual-operator")
    .bind("qual-operator@example.local")
    .bind("non-login-fixture-hash")
    .bind("admin")
    .execute(&pool)
    .await?;

    let _auth_cfg = AuthConfig::from_env()?;
    let jwt_secret = std::env::var("JWT_SECRET").context("JWT_SECRET must be set")?;
    let claims = Claims::new(
        user_id.to_string(),
        "qual-operator".to_string(),
        "admin".to_string(),
        24,
    );
    let jwt = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(jwt_secret.as_bytes()),
    )?;

    // Also sanity-check NodeCapabilities validates cleanly so fixtures match API constraints.
    NodeCapabilities {
        bandwidth_mbps: 500.0,
        cpu_cores: 8,
        memory_gb: 16.0,
        gpu_available: false,
    }
    .validate()
    .map_err(|e| anyhow::anyhow!("{e:?}"))?;

    println!(
        "{}",
        json!({
            "user_id": user_id.to_string(),
            "jwt": jwt,
            "vk_fingerprint": vk_fp,
            "circuit_id": EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
            "worker_key_id": "worker-qual-1",
            "epoch": 1,
        })
    );
    Ok(())
}

async fn sign_result(args: &[String]) -> Result<()> {
    let task_id_str = args.first().context("missing task_id")?;
    let node_id = args.get(1).context("missing node_id")?;
    let inputs_str = args.get(2).context("missing inputs JSON")?;
    let result_str = args.get(3).context("missing result JSON")?;
    let nonce = args.get(4).context("missing nonce")?;
    let epoch: u64 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(1);
    let expires_offset: i64 = args.get(6).and_then(|s| s.parse().ok()).unwrap_or(3600);

    let task_uuid = Uuid::parse_str(task_id_str)?;
    let inputs: serde_json::Value = serde_json::from_str(inputs_str)?;
    let result: serde_json::Value = serde_json::from_str(result_str)?;
    let (pk, vk, vk_fp) = insecure_test_setup_with_seed(0x4C15);

    let ctx = build_api_task_context(
        task_uuid,
        SecurityProfile::ProtectedHybridPq,
        "computation",
        None,
        &inputs,
        true,
        epoch,
        EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
        &vk_fp,
    );
    let prover = CommitmentConsistencyProver::new(pk, vk)?;
    let proof = prover.generate_proof(&ctx.commit_with_json_result(&result), 21)?;

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let expires_at = if expires_offset >= 0 {
        now_secs.saturating_add(expires_offset as u64)
    } else {
        now_secs.saturating_sub(expires_offset.unsigned_abs())
    };
    let receipt = WorkerExecutionReceipt::sign(
        "worker-qual-1",
        task_id_str,
        node_id,
        ctx.input_digest,
        canonical_json_digest(&result),
        epoch,
        nonce,
        expires_at,
        &worker_kp(),
    )?;

    let proof_b64 = base64::engine::general_purpose::STANDARD.encode(&proof.proof_data);
    let inputs_b64 = base64::engine::general_purpose::STANDARD.encode(&proof.public_inputs);
    println!(
        "{}",
        json!({
            "node_id": node_id,
            "result": result,
            "execution_time_ms": 15,
            "proof_data": proof_b64,
            "public_inputs": inputs_b64,
            "circuit_id": EXPERIMENTAL_COMMITMENT_CIRCUIT_ID,
            "execution_receipt": serde_json::to_value(&receipt)?,
        })
    );
    Ok(())
}

async fn revoke_worker(key_id: &str) -> Result<()> {
    let db_cfg = db::DatabaseConfig::from_env()?
        .context("DATABASE_URL must be configured for revoke-worker")?;
    let pool = db::create_pool(&db_cfg).await?;
    let state = Arc::new(AppState::new(Some(pool)).with_protected_mode(true));
    state
        .bootstrap_protected_startup()
        .await
        .map_err(|e| anyhow::anyhow!("bootstrap failed: {e:?}"))?;
    let epoch = state
        .current_governance_epoch()
        .await
        .map_err(|e| anyhow::anyhow!("epoch read failed: {e:?}"))?;
    let rev_sig = root_kp().sign_protected(
        "root-qual",
        epoch,
        format!("rev-qual-{key_id}"),
        u64::MAX / 2,
        &canonical_revoke_credential_payload(key_id, epoch),
    )?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    state
        .revoke_governance_credential(key_id, &rev_sig, now_secs)
        .await
        .map_err(|e| anyhow::anyhow!("revoke failed: {e:?}"))?;
    println!("revoked {key_id} in epoch {epoch}");
    Ok(())
}

fn seed_cli_gov(dir: PathBuf) -> Result<()> {
    std::fs::create_dir_all(&dir)?;
    let root = root_kp();
    let reg = TrustRegistry::new(1, "root-qual", root.public_key(), "qual-root")?;
    let mut cache = ambient_node::LocalPolicyCache::new_protected(reg);
    cache
        .upsert_egress_policy(ambient_node::EgressPolicy {
            id: "pol-cli-qual".into(),
            allowed_destinations: vec!["https://api.trusted.example".into()],
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let store = ambient_node::PersistentOfflineGovernanceStore::new(dir);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    store.save_cache(&cache, "root-qual", "snap-qual-1", now_secs + 3600, &root)?;
    Ok(())
}

async fn smoke_gateway(gw_addr: &str, proxy_addr: &str) -> Result<()> {
    // 1. DataPlaneGateway in ProtectedHybridPq rejects legacy/unknown handshakes with EOF.
    let mut gw_conn = TcpStream::connect(gw_addr).await?;
    let legacy_req = serde_json::json!({
        "session_id": "legacy-unknown",
        "session_token": "legacy-token",
        "destination": "127.0.0.1:80",
    })
    .to_string();
    gw_conn.write_all(legacy_req.as_bytes()).await?;
    gw_conn.write_all(b"\n").await?;
    let mut buf = [0u8; 32];
    let n = gw_conn.read(&mut buf).await.unwrap_or(0);
    anyhow::ensure!(
        n == 0,
        "protected gateway unexpectedly accepted unauthenticated legacy handshake"
    );

    // 2. HttpConnectProxy in ProtectedHybridPq returns 407 Proxy Authentication Required on unauthenticated CONNECT.
    let mut px_conn = TcpStream::connect(proxy_addr).await?;
    px_conn
        .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
        .await?;
    let mut resp = [0u8; 128];
    let m = px_conn.read(&mut resp).await?;
    let txt = String::from_utf8_lossy(&resp[..m]);
    anyhow::ensure!(
        txt.starts_with("HTTP/1.1 407"),
        "expected HTTP/1.1 407 from protected CONNECT proxy, got: {txt}"
    );
    Ok(())
}
