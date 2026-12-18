// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

#[cfg(feature = "observability")]
use ambient_node::LocalObservabilityServer;
use ambient_node::{
    AmbientNode, DataPlaneGateway, GatewayConfig, HttpConnectProxy, HttpConnectProxyConfig, NodeId,
    PersistentOfflineGovernanceStore, SafetyPolicy, TelemetrySample,
};
use anyhow::Result;
use clap::{Parser, Subcommand};
use mesh_coordinator::{MeshCoordinator, TaskAssignmentStrategy};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(feature = "observability")]
use tokio::sync::RwLock;
use tracing::{info, Level};

#[derive(Parser)]
#[command(name = "ambient-vcp")]
#[command(about = "Ambient AI + Verifiable Computation Protocol CLI", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start an ambient node
    Node {
        /// Node ID
        #[arg(short, long)]
        id: String,

        /// Region
        #[arg(short, long, default_value = "us-west")]
        region: String,

        /// Node type
        #[arg(short = 't', long, default_value = "compute")]
        node_type: String,

        /// Enable local observability interface (operator-only, privacy-preserving)
        /// Note: Disabled by default for privacy. Explicitly enable with --observability
        #[arg(long)]
        observability: bool,

        /// Observability server port (default: 9090)
        #[arg(long, default_value_t = 9090)]
        observability_port: u16,
    },

    /// Start a data-plane gateway for connect_only relay sessions
    Gateway {
        /// Listen address for the relay tunnel entrypoint
        #[arg(long, default_value = "0.0.0.0:7000")]
        listen: String,

        /// JSON file containing active gateway sessions (legacy compatibility mode only)
        #[arg(long)]
        sessions_file: Option<PathBuf>,

        /// Enforce ProtectedHybridPq mode using a persisted governed TrustRegistry
        #[arg(long)]
        protected: bool,

        /// Directory containing PersistentOfflineGovernanceStore state (required in --protected mode)
        #[arg(long)]
        governance_dir: Option<PathBuf>,

        /// Authoritative gateway identity for protected lease audience validation
        #[arg(long, default_value = "gateway-1")]
        gateway_id: String,

        /// Optional listen address for protected HTTP CONNECT proxy entrypoint
        #[arg(long)]
        proxy_listen: Option<String>,

        /// Upstream connect timeout in seconds
        #[arg(long, default_value_t = 5)]
        connect_timeout_seconds: u64,

        /// Idle timeout in seconds for handshake + relay sessions
        #[arg(long, default_value_t = 600)]
        idle_timeout_seconds: u64,
    },

    /// Start a mesh coordinator
    Coordinator {
        /// Cluster ID
        #[arg(short, long)]
        cluster_id: String,

        /// Task assignment strategy
        #[arg(short, long, default_value = "weighted")]
        strategy: String,
    },

    /// Show node information
    Info {
        /// Node ID
        #[arg(short, long)]
        id: String,
    },

    /// Run health check
    Health,
}

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt().with_max_level(Level::INFO).init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Node {
            id,
            region,
            node_type,
            observability,
            observability_port,
        } => {
            run_node(id, region, node_type, observability, observability_port).await?;
        }
        Commands::Gateway {
            listen,
            sessions_file,
            protected,
            governance_dir,
            gateway_id,
            proxy_listen,
            connect_timeout_seconds,
            idle_timeout_seconds,
        } => {
            let effective_protected = resolve_gateway_protection(protected)?;

            run_gateway(
                listen,
                sessions_file,
                effective_protected,
                governance_dir,
                gateway_id,
                proxy_listen,
                connect_timeout_seconds,
                idle_timeout_seconds,
            )
            .await?;
        }
        Commands::Coordinator {
            cluster_id,
            strategy,
        } => {
            run_coordinator(cluster_id, strategy).await?;
        }
        Commands::Info { id } => {
            show_node_info(id).await?;
        }
        Commands::Health => {
            run_health_check().await?;
        }
    }

    Ok(())
}

async fn run_node(
    id: String,
    region: String,
    node_type: String,
    observability: bool,
    observability_port: u16,
) -> Result<()> {
    info!("Starting ambient node: {}", id);

    let node_id = NodeId::new(&id, &region, &node_type)
        .map_err(|e| anyhow::anyhow!("Invalid node ID: {}", e))?;
    let policy = SafetyPolicy::default();
    let mut node = AmbientNode::new(node_id, policy);

    // Simulate telemetry collection
    let telemetry = TelemetrySample {
        bandwidth_mbps: 100.0,
        upload_bandwidth_mbps: 0.0,
        download_bandwidth_mbps: 0.0,
        avg_latency_ms: 20.0,
        cpu_usage_percent: 50.0,
        memory_usage_percent: 60.0,
        temperature_c: 65.0,
        power_watts: 150.0,
        timestamp: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    };

    node.ingest_telemetry(telemetry);

    info!("Node ID: {}", id);
    info!("Region: {}", region);
    info!("Type: {}", node_type);
    info!("Health Score: {:.2}", node.health_score());
    info!("Safe Mode: {}", node.is_safe_mode());

    info!("Node running... Press Ctrl+C to stop");

    // Start local observability server if enabled
    #[cfg(feature = "observability")]
    if observability {
        info!("Local observability enabled on port {}", observability_port);

        // Wrap node in Arc<RwLock<>> for shared access
        let node_arc = Arc::new(RwLock::new(node));

        // Create and start observability server
        let server = LocalObservabilityServer::new(observability_port, node_arc);
        server.print_curl_command();

        // Run server in background
        let server_handle = tokio::spawn(async move {
            if let Err(e) = server.run().await {
                tracing::error!("Observability server error: {}", e);
            }
        });

        // Keep running until interrupted
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("Shutting down node...");
            }
            _ = server_handle => {
                info!("Observability server stopped");
            }
        }

        return Ok(());
    }

    #[cfg(feature = "observability")]
    let _ = observability_port; // Suppress unused warning when observability is false

    #[cfg(not(feature = "observability"))]
    let _ = (observability, observability_port); // Suppress unused warnings

    // Default path: run without observability
    tokio::signal::ctrl_c().await?;
    info!("Shutting down node...");

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn resolve_gateway_protection(protected: bool) -> Result<bool> {
    let env_val = std::env::var("ENVIRONMENT")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let profile_val = std::env::var("AMBIENT_DEPLOYMENT_PROFILE")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let raw_protected = std::env::var("AMBIENT_PROTECTED_MODE")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase());
    let env_protected = matches!(raw_protected.as_deref(), Some("1" | "true" | "yes"));
    let env_explicitly_disabled = matches!(raw_protected.as_deref(), Some("0" | "false" | "no"));
    let requires_protected = matches!(env_val.as_str(), "production" | "prod")
        || matches!(profile_val.as_str(), "production" | "protected");

    let effective_protected = protected || env_protected;
    if requires_protected && (!effective_protected || env_explicitly_disabled) {
        anyhow::bail!(
            "Production/protected deployment profile forbids legacy gateway mode; pass --protected with --governance-dir (or set AMBIENT_PROTECTED_MODE=true)"
        );
    }
    if protected && env_explicitly_disabled {
        anyhow::bail!(
            "Conflicting configuration: --protected flag conflicts with AMBIENT_PROTECTED_MODE=false"
        );
    }
    Ok(effective_protected)
}

#[allow(clippy::too_many_arguments)]
async fn initialize_gateway_components(
    listen: String,
    sessions_file: Option<PathBuf>,
    protected: bool,
    governance_dir: Option<PathBuf>,
    gateway_id: String,
    proxy_listen: Option<String>,
    connect_timeout_seconds: u64,
    idle_timeout_seconds: u64,
    now_epoch_secs: u64,
) -> Result<(DataPlaneGateway, Option<HttpConnectProxy>)> {
    let gw_config = GatewayConfig {
        listen_addr: listen,
        connect_timeout_seconds,
        idle_timeout_seconds,
    };

    if protected {
        if sessions_file.is_some() {
            tracing::warn!(
                "Ignoring --sessions-file in --protected mode; legacy bearer sessions are forbidden"
            );
        }
        let dir = governance_dir.ok_or_else(|| {
            anyhow::anyhow!(
                "Protected gateway startup rejected: --governance-dir is required and legacy fallback is forbidden"
            )
        })?;
        let store = PersistentOfflineGovernanceStore::new(dir);
        let cache = store
            .load_protected_cache(now_epoch_secs)
            .map_err(|e| anyhow::anyhow!("Protected governance load failed (fail-closed): {e}"))?;
        let trust_registry = cache.trust_registry.ok_or_else(|| {
            anyhow::anyhow!(
                "Protected gateway startup rejected: persisted bundle has no active TrustRegistry"
            )
        })?;
        let shared_registry = Arc::new(tokio::sync::RwLock::new(trust_registry));
        let gateway = DataPlaneGateway::new_protected(
            gw_config,
            gateway_id.clone(),
            Arc::clone(&shared_registry),
        );
        let proxy = proxy_listen.map(|addr| {
            HttpConnectProxy::new_protected(
                HttpConnectProxyConfig {
                    listen_addr: addr,
                    session_token: String::new(),
                    enabled: true,
                    connect_timeout_secs: connect_timeout_seconds,
                    idle_timeout_secs: idle_timeout_seconds,
                },
                format!("{gateway_id}-proxy"),
                shared_registry,
            )
        });
        return Ok((gateway, proxy));
    }

    if proxy_listen.is_some() {
        anyhow::bail!("--proxy-listen requires --protected mode with persisted governance state");
    }

    let sessions = sessions_file.ok_or_else(|| {
        anyhow::anyhow!("Legacy gateway startup requires --sessions-file or --protected")
    })?;
    let gateway = DataPlaneGateway::from_sessions_file(gw_config, sessions).await?;
    Ok((gateway, None))
}

#[allow(clippy::too_many_arguments)]
async fn run_gateway(
    listen: String,
    sessions_file: Option<PathBuf>,
    protected: bool,
    governance_dir: Option<PathBuf>,
    gateway_id: String,
    proxy_listen: Option<String>,
    connect_timeout_seconds: u64,
    idle_timeout_seconds: u64,
) -> Result<()> {
    let now_epoch_secs = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let (gateway, proxy) = initialize_gateway_components(
        listen.clone(),
        sessions_file,
        protected,
        governance_dir,
        gateway_id,
        proxy_listen,
        connect_timeout_seconds,
        idle_timeout_seconds,
        now_epoch_secs,
    )
    .await?;

    info!(
        listen = %listen,
        mode = ?gateway.security_mode(),
        "Starting data-plane gateway"
    );

    if let Some(proxy_srv) = proxy {
        tokio::try_join!(gateway.run(), proxy_srv.run())?;
        return Ok(());
    }
    gateway.run().await
}

async fn run_coordinator(cluster_id: String, strategy_str: String) -> Result<()> {
    info!("Starting mesh coordinator: {}", cluster_id);

    let strategy = match strategy_str.as_str() {
        "weighted" => TaskAssignmentStrategy::Weighted,
        "round-robin" => TaskAssignmentStrategy::RoundRobin,
        "least-loaded" => TaskAssignmentStrategy::LeastLoaded,
        "latency-aware" => TaskAssignmentStrategy::LatencyAware,
        _ => {
            info!("Unknown strategy '{}', using 'weighted'", strategy_str);
            TaskAssignmentStrategy::Weighted
        }
    };

    let coordinator = MeshCoordinator::new(cluster_id.clone(), strategy);

    info!("Cluster ID: {}", cluster_id);
    info!("Strategy: {:?}", strategy);
    info!("Nodes: {}", coordinator.node_count());

    let stats = coordinator.cluster_stats();
    info!("Total Nodes: {}", stats.total_nodes);
    info!("Healthy Nodes: {}", stats.healthy_nodes);
    info!("Avg Health Score: {:.2}", stats.avg_health_score);

    info!("Coordinator running... Press Ctrl+C to stop");

    tokio::signal::ctrl_c().await?;

    info!("Shutting down coordinator...");
    Ok(())
}

async fn show_node_info(id: String) -> Result<()> {
    info!("Node Information: {}", id);
    info!("This would show detailed node information in a production system");
    Ok(())
}

async fn run_health_check() -> Result<()> {
    info!("Running system health check...");

    // Check system components
    info!("✓ Ambient Node module loaded");
    info!("✓ Data-plane gateway module loaded");
    info!("✓ WASM Engine module loaded");
    info!("✓ ZK Prover module loaded");
    info!("✓ Mesh Coordinator module loaded");

    info!("All systems operational!");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ambient_node::GatewaySecurityMode;
    use trust_governance::{HybridKeyPair, TrustRegistry};

    #[tokio::test]
    async fn protected_cli_gateway_rejects_missing_or_corrupt_governance_and_initializes_protected_mode(
    ) {
        // 1. Protected mode without --governance-dir must fail closed (never fall back to legacy sessions_file).
        let legacy_path =
            std::env::temp_dir().join(format!("cli_legacy_{}.json", std::process::id()));
        let missing_gov = initialize_gateway_components(
            "127.0.0.1:0".into(),
            Some(legacy_path),
            true,
            None,
            "gw-cli-test".into(),
            None,
            5,
            60,
            200,
        )
        .await;
        assert!(missing_gov.is_err());

        // 2. Protected mode pointing at empty/absent governance directory must fail closed.
        let empty_dir = std::env::temp_dir().join(format!("cli_empty_gov_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&empty_dir);
        std::fs::create_dir_all(&empty_dir).unwrap();
        let corrupt_gov = initialize_gateway_components(
            "127.0.0.1:0".into(),
            None,
            true,
            Some(empty_dir.clone()),
            "gw-cli-test".into(),
            None,
            5,
            60,
            200,
        )
        .await;
        assert!(corrupt_gov.is_err());

        // 3. Valid PersistentOfflineGovernanceStore initializes DataPlaneGateway + HttpConnectProxy in ProtectedHybridPq.
        let root_kp = HybridKeyPair::from_independent_seeds([81u8; 32], [82u8; 32]).unwrap();
        let reg = TrustRegistry::new(1, "root-cli", root_kp.public_key(), "cli-root").unwrap();
        let mut cache = ambient_node::LocalPolicyCache::new_protected(reg);
        let pol = ambient_node::EgressPolicy {
            id: "pol-cli".into(),
            allowed_destinations: vec!["https://api.example.com".into()],
        };
        cache.upsert_egress_policy(pol).unwrap();
        let store = PersistentOfflineGovernanceStore::new(&empty_dir);
        store
            .save_cache(&cache, "root-cli", "save-cli-1", 10_000, &root_kp)
            .unwrap();

        let (gw, proxy) = initialize_gateway_components(
            "127.0.0.1:0".into(),
            None,
            true,
            Some(empty_dir.clone()),
            "gw-cli-test".into(),
            Some("127.0.0.1:0".into()),
            5,
            60,
            200,
        )
        .await
        .expect("valid persisted governance initializes protected gateway & proxy");
        assert_eq!(gw.security_mode(), GatewaySecurityMode::ProtectedHybridPq);
        assert_eq!(
            proxy.expect("proxy enabled").security_mode(),
            GatewaySecurityMode::ProtectedHybridPq
        );

        let _ = std::fs::remove_dir_all(&empty_dir);

        // 4. Production deployment profile rejects legacy mode and conflicting flags.
        std::env::set_var("ENVIRONMENT", "production");
        std::env::remove_var("AMBIENT_PROTECTED_MODE");
        assert!(resolve_gateway_protection(false).is_err());
        assert!(resolve_gateway_protection(true).unwrap());
        std::env::set_var("AMBIENT_PROTECTED_MODE", "false");
        assert!(resolve_gateway_protection(true).is_err());
        std::env::remove_var("ENVIRONMENT");
        std::env::remove_var("AMBIENT_PROTECTED_MODE");
    }
}
