// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[cfg(feature = "wasm-runtime")]
use wasmedge_sdk::{
    config::{
        CommonConfigOptions, ConfigBuilder, HostRegistrationConfigOptions, RuntimeConfigOptions,
        StatisticsConfigOptions,
    },
    ExternalInstanceType, Module, Statistics, ValType, VmBuilder, WasmValue,
};

pub mod limits;
pub mod sandbox;
pub mod trace;

pub use limits::*;
pub use sandbox::*;
pub use trace::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WasmRuntime {
    WasmEdge,
    Wasmer,
    WAVM,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasmCall {
    pub module_path: String,
    pub function_name: String,
    pub inputs: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasmResult {
    pub output: Vec<u8>,
    pub execution_time_ms: u64,
    pub gas_used: u64,
    pub success: bool,
    pub error: Option<String>,
}

pub struct WasmEngine {
    _runtime: WasmRuntime,
    limits: SandboxLimits,
    capabilities: SandboxCapabilities,
}

impl WasmEngine {
    pub fn new(runtime: WasmRuntime, limits: SandboxLimits) -> Self {
        Self {
            _runtime: runtime,
            limits,
            capabilities: SandboxCapabilities::default(),
        }
    }

    /// Configure explicit sandbox capability flags (default-deny for filesystem & network).
    pub fn with_capabilities(mut self, capabilities: SandboxCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Active sandbox capabilities for this engine instance.
    pub fn capabilities(&self) -> &SandboxCapabilities {
        &self.capabilities
    }

    pub async fn execute(&self, call: WasmCall) -> Result<WasmResult> {
        let start = Instant::now();

        if self.limits.memory_mb == 0 || self.limits.timeout_seconds == 0 {
            return Ok(WasmResult {
                output: vec![],
                execution_time_ms: 0,
                gas_used: 0,
                success: false,
                error: Some(
                    "Invalid sandbox limits: memory_mb and timeout_seconds must be > 0".to_string(),
                ),
            });
        }

        let canonical_module_path = match canonicalize_module_path(&call.module_path) {
            Ok(p) => p,
            Err(_) => {
                return Ok(WasmResult {
                    output: vec![],
                    execution_time_ms: 0,
                    gas_used: 0,
                    success: false,
                    error: Some(format!("Module not found: {}", call.module_path)),
                })
            }
        };

        let mut call = call;
        call.module_path = canonical_module_path.to_string_lossy().to_string();

        if !std::path::Path::new(&call.module_path).exists() {
            return Ok(WasmResult {
                output: vec![],
                execution_time_ms: 0,
                gas_used: 0,
                success: false,
                error: Some(format!("Module not found: {}", call.module_path)),
            });
        }

        #[cfg(feature = "wasm-runtime")]
        {
            match self._runtime {
                WasmRuntime::WasmEdge => self.execute_wasmedge(&call, start).await,
                _ => Err(anyhow::anyhow!(
                    "Runtime not implemented: {:?}",
                    self._runtime
                )),
            }
        }

        #[cfg(not(feature = "wasm-runtime"))]
        {
            let execution_time = start.elapsed().as_millis() as u64;
            Ok(WasmResult {
                output: vec![],
                execution_time_ms: execution_time,
                gas_used: 0,
                success: false,
                error: Some(
                    "WASM runtime not enabled. Build with --features wasm-runtime".to_string(),
                ),
            })
        }
    }

    #[cfg(feature = "wasm-runtime")]
    async fn execute_wasmedge(&self, call: &WasmCall, start: Instant) -> Result<WasmResult> {
        let max_pages = self.limits.memory_mb.saturating_mul(16).max(1);
        let enable_wasi = self.capabilities.filesystem_access || self.capabilities.network_access;

        let common_options = CommonConfigOptions::default()
            .bulk_memory_operations(true)
            .threads(false);
        let runtime_options = RuntimeConfigOptions::default().max_memory_pages(max_pages);
        let host_options = HostRegistrationConfigOptions::default().wasi(enable_wasi);
        let stat_options = StatisticsConfigOptions::new()
            .count_instructions(true)
            .measure_cost(self.limits.gas_metering_enabled)
            .measure_time(true);

        let config = ConfigBuilder::new(common_options)
            .with_runtime_config(runtime_options)
            .with_host_registration_config(host_options)
            .with_statistics_config(stat_options)
            .build()
            .map_err(|e| anyhow::anyhow!("Failed to build WasmEdge config: {e}"))?;

        let module = Module::from_file(Some(&config), &call.module_path)
            .map_err(|e| anyhow::anyhow!("WASM module load/validation failed: {e}"))?;

        // Enforce import sandbox policy prior to instantiation:
        // default-deny all host/WASI imports when filesystem & network capabilities are false.
        for imp in module.imports() {
            let mod_name = imp.module_name();
            let sym_name = imp.name();
            let permitted = enable_wasi && mod_name == "wasi_snapshot_preview1";
            if !permitted {
                return Ok(WasmResult {
                    output: vec![],
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    gas_used: 0,
                    success: false,
                    error: Some(format!(
                        "Unauthorized WASM import '{mod_name}::{sym_name}' blocked by sandbox policy"
                    )),
                });
            }
        }

        // Encode inputs strictly according to exported function parameter arity/types.
        let arg_values: Vec<WasmValue> = match module.get_export(&call.function_name) {
            Some(ExternalInstanceType::Func(func_ty)) => {
                let param_types = func_ty.args().unwrap_or(&[]);
                if param_types.is_empty() {
                    Vec::new()
                } else if param_types.iter().all(|t| *t == ValType::I32)
                    && call.inputs.len() == param_types.len() * 4
                {
                    call.inputs
                        .chunks_exact(4)
                        .map(|chunk| {
                            WasmValue::from_i32(i32::from_le_bytes([
                                chunk[0], chunk[1], chunk[2], chunk[3],
                            ]))
                        })
                        .collect()
                } else {
                    return Ok(WasmResult {
                        output: vec![],
                        execution_time_ms: start.elapsed().as_millis() as u64,
                        gas_used: 0,
                        success: false,
                        error: Some(format!(
                            "Input encoding mismatch for function '{}' (expected {} args)",
                            call.function_name,
                            param_types.len()
                        )),
                    });
                }
            }
            Some(other) => {
                return Ok(WasmResult {
                    output: vec![],
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    gas_used: 0,
                    success: false,
                    error: Some(format!(
                        "Export '{}' is a {other}, not an executable function",
                        call.function_name
                    )),
                });
            }
            None => {
                return Ok(WasmResult {
                    output: vec![],
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    gas_used: 0,
                    success: false,
                    error: Some(format!(
                        "Exported function '{}' not found in WASM module",
                        call.function_name
                    )),
                });
            }
        };

        let mut stat = Statistics::new()
            .map_err(|e| anyhow::anyhow!("Failed to create WasmEdge statistics: {e}"))?;
        if self.limits.gas_metering_enabled {
            let cost_table = vec![1u64; 512];
            stat.set_cost_table(&cost_table);
            stat.set_cost_limit(self.limits.max_instructions.max(1));
        }

        let vm = VmBuilder::new()
            .with_config(config)
            .with_statistics(stat)
            .build()
            .map_err(|e| anyhow::anyhow!("Failed to construct WasmEdge VM: {e}"))?;
        let vm = vm
            .register_module(Some("module"), module)
            .map_err(|e| anyhow::anyhow!("Failed to instantiate WASM module: {e}"))?;

        let max_duration = std::time::Duration::from_secs(self.limits.timeout_seconds as u64);
        let func_name = call.function_name.clone();
        let max_instructions = self.limits.max_instructions;

        let exec_future = tokio::task::spawn_blocking(move || {
            #[cfg(all(target_os = "linux", not(target_env = "musl")))]
            let run_res =
                vm.run_func_with_timeout(Some("module"), &func_name, arg_values, max_duration);
            #[cfg(not(all(target_os = "linux", not(target_env = "musl"))))]
            let run_res = vm.run_func(Some("module"), &func_name, arg_values);
            let measured_cost = vm
                .statistics()
                .map(|s| s.cost().max(s.count()))
                .unwrap_or(0);
            (run_res, measured_cost)
        });

        let result = tokio::time::timeout(max_duration, exec_future).await;
        let execution_time = start.elapsed().as_millis() as u64;

        match result {
            Err(_) => Ok(WasmResult {
                output: vec![],
                execution_time_ms: execution_time,
                gas_used: max_instructions,
                success: false,
                error: Some("Timeout exceeded - execution cancelled".to_string()),
            }),
            Ok(Err(join_err)) => Err(anyhow::anyhow!(
                "WasmEdge execution task panicked or cancelled: {join_err}"
            )),
            Ok(Ok((Ok(returns), measured_cost))) => {
                let output = if returns.is_empty() {
                    vec![0u8]
                } else {
                    returns[0].to_i32().to_le_bytes().to_vec()
                };
                Ok(WasmResult {
                    output,
                    execution_time_ms: execution_time,
                    gas_used: measured_cost.min(max_instructions),
                    success: true,
                    error: None,
                })
            }
            Ok(Ok((Err(e), measured_cost))) => Ok(WasmResult {
                output: vec![],
                execution_time_ms: execution_time,
                gas_used: measured_cost.min(max_instructions),
                success: false,
                error: Some(e.to_string()),
            }),
        }
    }

    pub async fn execute_with_trace(&self, call: WasmCall) -> Result<(WasmResult, ExecutionTrace)> {
        let result = self.execute(call.clone()).await?;

        let trace = ExecutionTrace {
            module_hash: Self::hash_module(&call.module_path)?,
            function_name: call.function_name,
            inputs: call.inputs,
            outputs: result.output.clone(),
            execution_time_ms: result.execution_time_ms,
            gas_used: result.gas_used,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs(),
        };

        Ok((result, trace))
    }

    /// Verify deterministic execution correspondence by executing the call twice
    /// against the same canonicalized module hash and asserting identical outputs.
    pub async fn verify_call_determinism(&self, call: &WasmCall) -> Result<bool> {
        let hash_before =
            Self::hash_module(&canonicalize_module_path(&call.module_path)?.to_string_lossy())?;
        let first = self.execute(call.clone()).await?;
        let second = self.execute(call.clone()).await?;
        let hash_after =
            Self::hash_module(&canonicalize_module_path(&call.module_path)?.to_string_lossy())?;
        Ok(hash_before == hash_after
            && first.success
            && first.success == second.success
            && first.output == second.output)
    }

    fn hash_module(module_path: &str) -> Result<String> {
        use sha3::{Digest, Sha3_256};
        let bytes = std::fs::read(module_path)?;
        let mut hasher = Sha3_256::new();
        hasher.update(&bytes);
        Ok(format!("{:x}", hasher.finalize()))
    }

    pub fn limits(&self) -> &SandboxLimits {
        &self.limits
    }
}

fn canonicalize_module_path(path: &str) -> Result<std::path::PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    let roots =
        std::env::var("WASM_ALLOWED_ROOTS").unwrap_or_else(|_| "./wasm-modules,./tmp".to_string());
    let allowed = roots
        .split(',')
        .filter_map(|r| std::fs::canonicalize(r.trim()).ok())
        .any(|root| canonical.starts_with(root));
    if !allowed {
        return Err(anyhow::anyhow!("Module path outside allowed roots"));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn with_allowed_roots<T>(roots: &str, test: impl FnOnce() -> T) -> T {
        let _guard = env_lock();
        let previous = std::env::var("WASM_ALLOWED_ROOTS").ok();
        std::env::set_var("WASM_ALLOWED_ROOTS", roots);
        let output = test();
        if let Some(value) = previous {
            std::env::set_var("WASM_ALLOWED_ROOTS", value);
        } else {
            std::env::remove_var("WASM_ALLOWED_ROOTS");
        }
        output
    }

    #[test]
    fn test_engine_creation() {
        let limits = SandboxLimits::default();
        let engine = WasmEngine::new(WasmRuntime::WasmEdge, limits);
        assert_eq!(engine.limits().memory_mb, 512);
    }

    #[test]
    fn test_module_not_found() {
        with_allowed_roots(".", || {
            let limits = SandboxLimits::default();
            let engine = WasmEngine::new(WasmRuntime::WasmEdge, limits);
            let rt = tokio::runtime::Runtime::new().unwrap();
            let result = rt.block_on(async {
                engine
                    .execute(WasmCall {
                        module_path: "nonexistent.wasm".to_string(),
                        function_name: "test".to_string(),
                        inputs: vec![],
                    })
                    .await
            });

            assert!(result.is_ok());
            let wasm_result = result.unwrap();
            assert!(!wasm_result.success);
            assert!(wasm_result.error.is_some());
        });
    }

    #[cfg(not(feature = "wasm-runtime"))]
    #[test]
    fn test_wasm_runtime_disabled_path_returns_runtime_error_for_existing_module() {
        with_allowed_roots(".", || {
            let limits = SandboxLimits::default();
            let engine = WasmEngine::new(WasmRuntime::WasmEdge, limits);

            let rt = tokio::runtime::Runtime::new().unwrap();
            let result = rt.block_on(async {
                engine
                    .execute(WasmCall {
                        module_path: "Cargo.toml".to_string(),
                        function_name: "test".to_string(),
                        inputs: vec![],
                    })
                    .await
            });

            assert!(result.is_ok());
            let wasm_result = result.unwrap();
            assert!(!wasm_result.success);
            assert!(wasm_result
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("WASM runtime not enabled"));
        });
    }
    #[test]
    fn test_module_path_rejected_outside_roots() {
        with_allowed_roots("./wasm-modules", || {
            let err = canonicalize_module_path("Cargo.toml").unwrap_err();
            assert!(err.to_string().contains("outside allowed roots"));
        });
    }

    #[cfg(feature = "wasm-runtime")]
    #[test]
    fn test_wasmedge_positive_execution_and_negative_sandbox_boundaries() {
        // Minimal valid WASM binary exporting `compute() -> i32 { 42 }`.
        const VALID_WASM_RETURN_42: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + version
            0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, // type section: () -> i32
            0x03, 0x02, 0x01, 0x00, // func section: [0]
            0x07, 0x0b, 0x01, 0x07, b'c', b'o', b'm', b'p', b'u', b't', b'e', 0x00,
            0x00, // export "compute" -> func 0
            0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x2a, 0x0b, // code: i32.const 42; end
        ];

        let tmp_dir = std::path::PathBuf::from("./tmp");
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let valid_path = tmp_dir.join(format!("valid_42_{}.wasm", std::process::id()));
        let bad_path = tmp_dir.join(format!("corrupt_{}.wasm", std::process::id()));
        std::fs::write(&valid_path, VALID_WASM_RETURN_42).unwrap();
        std::fs::write(&bad_path, b"not-a-valid-wasm-module").unwrap();

        with_allowed_roots("./tmp", || {
            let engine = WasmEngine::new(WasmRuntime::WasmEdge, SandboxLimits::default());
            let rt = tokio::runtime::Runtime::new().unwrap();

            // 1. Positive native WasmEdge execution witness
            let (ok_res, trace) = rt
                .block_on(engine.execute_with_trace(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .expect("valid WASM execution should succeed");
            assert!(ok_res.success, "expected success, got: {:?}", ok_res.error);
            assert_eq!(ok_res.output, 42i32.to_le_bytes());
            assert_eq!(trace.outputs, 42i32.to_le_bytes());

            // 2. Negative: non-existent exported function must return success=false
            let bad_fn = rt
                .block_on(engine.execute(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "nonexistent_export".to_string(),
                    inputs: vec![],
                }))
                .expect("unknown export returns WasmResult");
            assert!(!bad_fn.success);
            assert!(bad_fn.error.is_some());

            // 3. Negative: invalid/corrupt WASM bytecode fails validation cleanly
            let bad_mod = rt.block_on(engine.execute(WasmCall {
                module_path: bad_path.to_string_lossy().to_string(),
                function_name: "compute".to_string(),
                inputs: vec![],
            }));
            assert!(bad_mod.is_err());

            // 4. Negative: path outside WASM_ALLOWED_ROOTS rejected
            let escape_res = rt
                .block_on(engine.execute(WasmCall {
                    module_path: "./Cargo.toml".to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(!escape_res.success);

            // 5. Positive: deterministic input/output correspondence (add(i32, i32) -> i32)
            let add_wasm = wasmedge_sdk::wat2wasm(
                br#"(module (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))"#,
            )
            .expect("compile valid WAT add module");
            let add_path = tmp_dir.join(format!("add_{}.wasm", std::process::id()));
            std::fs::write(&add_path, &add_wasm).unwrap();
            let mut inputs_17_25 = Vec::new();
            inputs_17_25.extend_from_slice(&17i32.to_le_bytes());
            inputs_17_25.extend_from_slice(&25i32.to_le_bytes());
            let add_call = WasmCall {
                module_path: add_path.to_string_lossy().to_string(),
                function_name: "add".to_string(),
                inputs: inputs_17_25,
            };
            let add_res = rt.block_on(engine.execute(add_call.clone())).unwrap();
            assert!(add_res.success, "add should succeed: {:?}", add_res.error);
            assert_eq!(add_res.output, 42i32.to_le_bytes());
            assert!(rt
                .block_on(engine.verify_call_determinism(&add_call))
                .unwrap());
            let _ = std::fs::remove_file(&add_path);

            // 6. Negative: unauthorized filesystem & network WASI imports blocked under default sandbox
            for (label, wat_src) in [
                (
                    "wasi_fs",
                    br#"(module (import "wasi_snapshot_preview1" "path_open" (func (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32))) (func (export "compute") (result i32) i32.const 1))"# as &[u8],
                ),
                (
                    "wasi_net",
                    br#"(module (import "wasi_snapshot_preview1" "sock_accept" (func (param i32 i32 i32) (result i32))) (func (export "compute") (result i32) i32.const 1))"#,
                ),
                (
                    "arbitrary_host",
                    br#"(module (import "host" "exfiltrate" (func (param i32) (result i32))) (func (export "compute") (result i32) i32.const 1))"#,
                ),
            ] {
                let wasm_bytes = wasmedge_sdk::wat2wasm(wat_src).unwrap();
                let imp_path = tmp_dir.join(format!("imp_{}_{}.wasm", label, std::process::id()));
                std::fs::write(&imp_path, &wasm_bytes).unwrap();
                let res = rt
                    .block_on(engine.execute(WasmCall {
                        module_path: imp_path.to_string_lossy().to_string(),
                        function_name: "compute".to_string(),
                        inputs: vec![],
                    }))
                    .unwrap();
                assert!(!res.success, "{label} unauthorized import must be blocked");
                assert!(
                    res.error
                        .as_deref()
                        .unwrap_or_default()
                        .contains("Unauthorized WASM import"),
                    "unexpected error for {label}: {:?}",
                    res.error
                );
                let _ = std::fs::remove_file(&imp_path);
            }

            // 7. Negative: memory growth beyond SandboxLimits::memory_mb (1 MiB = 16 pages) fails
            let mem_wasm = wasmedge_sdk::wat2wasm(
                br#"(module (memory 1) (func (export "grow_bomb") (result i32) (if (result i32) (i32.eq (memory.grow (i32.const 32)) (i32.const -1)) (then (unreachable)) (else (i32.const 1)))))"#,
            )
            .unwrap();
            let mem_path = tmp_dir.join(format!("mem_bomb_{}.wasm", std::process::id()));
            std::fs::write(&mem_path, &mem_wasm).unwrap();
            let mem_engine =
                WasmEngine::new(WasmRuntime::WasmEdge, SandboxLimits::new(1, 5, 100_000));
            let mem_res = rt
                .block_on(mem_engine.execute(WasmCall {
                    module_path: mem_path.to_string_lossy().to_string(),
                    function_name: "grow_bomb".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(!mem_res.success, "memory growth past 1 MiB must fail");
            assert!(mem_res.error.is_some());
            let _ = std::fs::remove_file(&mem_path);

            // 8. Negative: infinite loop interrupted by cost/instruction limit
            let loop_wasm = wasmedge_sdk::wat2wasm(
                br#"(module (func (export "spin") (result i32) (loop $l br $l) i32.const 0))"#,
            )
            .unwrap();
            let loop_path = tmp_dir.join(format!("spin_{}.wasm", std::process::id()));
            std::fs::write(&loop_path, &loop_wasm).unwrap();
            let gas_engine = WasmEngine::new(WasmRuntime::WasmEdge, SandboxLimits::new(16, 2, 500));
            let loop_res = rt
                .block_on(gas_engine.execute(WasmCall {
                    module_path: loop_path.to_string_lossy().to_string(),
                    function_name: "spin".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(
                !loop_res.success,
                "infinite loop must terminate via cost/timeout bound"
            );
            assert!(loop_res.error.is_some());
            let _ = std::fs::remove_file(&loop_path);

            // 9. Negative: unsupported runtime & zero resource limits fail closed
            let unsupported = WasmEngine::new(WasmRuntime::Wasmer, SandboxLimits::default());
            let unsup_res = rt.block_on(unsupported.execute(WasmCall {
                module_path: valid_path.to_string_lossy().to_string(),
                function_name: "compute".to_string(),
                inputs: vec![],
            }));
            assert!(unsup_res.is_err());

            let zero_mem = WasmEngine::new(WasmRuntime::WasmEdge, SandboxLimits::new(0, 5, 1000));
            let zero_res = rt
                .block_on(zero_mem.execute(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(!zero_res.success);
        });

        let _ = std::fs::remove_file(&valid_path);
        let _ = std::fs::remove_file(&bad_path);
    }
}
