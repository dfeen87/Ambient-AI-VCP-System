// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::io::Read;
#[cfg(feature = "wasm-runtime")]
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
#[cfg(feature = "wasm-runtime")]
use std::time::Duration;
use std::time::Instant;
#[cfg(feature = "wasm-runtime")]
use tokio::sync::Semaphore;

#[cfg(feature = "wasm-runtime")]
use wasmedge_sdk::{
    config::{
        CommonConfigOptions, ConfigBuilder, HostRegistrationConfigOptions, RuntimeConfigOptions,
        StatisticsConfigOptions,
    },
    error::HostFuncError,
    Caller, CallingFrame, ExternalInstanceType, ImportObjectBuilder, Module, NeverType, Statistics,
    ValType, VmBuilder, WasmValue,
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

#[cfg(feature = "wasm-runtime")]
struct ActiveWorkerGuard {
    counter: Arc<AtomicUsize>,
}

#[cfg(feature = "wasm-runtime")]
impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct WasmEngine {
    _runtime: WasmRuntime,
    limits: SandboxLimits,
    capabilities: SandboxCapabilities,
    #[cfg(feature = "wasm-runtime")]
    concurrency_gate: Arc<Semaphore>,
    #[cfg(feature = "wasm-runtime")]
    active_workers: Arc<AtomicUsize>,
    #[cfg(all(test, feature = "wasm-runtime"))]
    timeout_override: Option<Duration>,
    #[cfg(all(test, feature = "wasm-runtime"))]
    test_blocking_delay: Option<Duration>,
}

impl WasmEngine {
    pub fn new(runtime: WasmRuntime, limits: SandboxLimits) -> Self {
        #[cfg(feature = "wasm-runtime")]
        let permits = limits.max_concurrent_executions.max(1);
        Self {
            _runtime: runtime,
            limits,
            capabilities: SandboxCapabilities::default(),
            #[cfg(feature = "wasm-runtime")]
            concurrency_gate: Arc::new(Semaphore::new(permits)),
            #[cfg(feature = "wasm-runtime")]
            active_workers: Arc::new(AtomicUsize::new(0)),
            #[cfg(all(test, feature = "wasm-runtime"))]
            timeout_override: None,
            #[cfg(all(test, feature = "wasm-runtime"))]
            test_blocking_delay: None,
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

    /// Number of native blocking WASM execution tasks currently active or winding down.
    ///
    /// Note: Even after an async `tokio::time::timeout` drops its awaiting future, this counter
    /// remains non-zero and the concurrency semaphore permit remains held until the native OS
    /// thread genuinely exits `execute_wasmedge`.
    pub fn active_native_executions(&self) -> usize {
        #[cfg(feature = "wasm-runtime")]
        {
            self.active_workers.load(Ordering::SeqCst)
        }
        #[cfg(not(feature = "wasm-runtime"))]
        {
            0
        }
    }

    #[cfg(all(test, feature = "wasm-runtime"))]
    fn with_test_timing_overrides(
        mut self,
        timeout_override: Option<Duration>,
        blocking_delay: Option<Duration>,
    ) -> Self {
        self.timeout_override = timeout_override;
        self.test_blocking_delay = blocking_delay;
        self
    }

    pub async fn execute(&self, call: WasmCall) -> Result<WasmResult> {
        let start = Instant::now();

        if self.limits.memory_mb == 0
            || self.limits.timeout_seconds == 0
            || self.limits.max_module_bytes == 0
            || self.limits.max_concurrent_executions == 0
        {
            return Ok(WasmResult {
                output: vec![],
                execution_time_ms: 0,
                gas_used: 0,
                success: false,
                error: Some(
                    "Invalid sandbox limits: memory_mb, timeout_seconds, max_module_bytes, and max_concurrent_executions must be > 0"
                        .to_string(),
                ),
            });
        }

        if !self.limits.gas_metering_enabled {
            return Ok(WasmResult {
                output: vec![],
                execution_time_ms: 0,
                gas_used: 0,
                success: false,
                error: Some(
                    "Invalid sandbox limits: instruction cost metering (gas_metering_enabled=true) is mandatory"
                        .to_string(),
                ),
            });
        }

        if let Err(cap_err) = self.capabilities.validate_supported() {
            return Ok(WasmResult {
                output: vec![],
                execution_time_ms: 0,
                gas_used: 0,
                success: false,
                error: Some(cap_err),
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

        let module_bytes = match read_bounded_module_bytes(
            std::path::Path::new(&call.module_path),
            self.limits.max_module_bytes,
        ) {
            Ok(b) => b,
            Err(err) => {
                return Ok(WasmResult {
                    output: vec![],
                    execution_time_ms: 0,
                    gas_used: 0,
                    success: false,
                    error: Some(err),
                });
            }
        };

        #[cfg(feature = "wasm-runtime")]
        {
            match self._runtime {
                WasmRuntime::WasmEdge => self.execute_wasmedge(&call, module_bytes, start).await,
                _ => Err(anyhow::anyhow!(
                    "Runtime not implemented: {:?}",
                    self._runtime
                )),
            }
        }

        #[cfg(not(feature = "wasm-runtime"))]
        {
            let _ = module_bytes;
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
    async fn execute_wasmedge(
        &self,
        call: &WasmCall,
        module_bytes: Vec<u8>,
        start: Instant,
    ) -> Result<WasmResult> {
        let permit = match Arc::clone(&self.concurrency_gate).try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                return Ok(WasmResult {
                    output: vec![],
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    gas_used: 0,
                    success: false,
                    error: Some(format!(
                        "WASM sandbox concurrency limit exceeded ({} max active executions)",
                        self.limits.max_concurrent_executions
                    )),
                });
            }
        };

        let max_pages = self.limits.memory_mb.saturating_mul(16).max(1);
        let capabilities = self.capabilities;
        let func_name = call.function_name.clone();
        let inputs = call.inputs.clone();
        let max_instructions = self.limits.max_instructions.max(1);
        let max_duration = {
            #[cfg(test)]
            {
                self.timeout_override
                    .unwrap_or_else(|| Duration::from_secs(self.limits.timeout_seconds as u64))
            }
            #[cfg(not(test))]
            {
                Duration::from_secs(self.limits.timeout_seconds as u64)
            }
        };
        #[cfg(test)]
        let test_delay = self.test_blocking_delay;

        let active_counter = Arc::clone(&self.active_workers);
        active_counter.fetch_add(1, Ordering::SeqCst);

        // Execute the ENTIRE WasmEdge lifecycle (parse, validate, import classify, host-import
        // binding, module instantiation (start sections are rejected), and exported
        // call) inside the task holding `permit` and `ActiveWorkerGuard`.
        let exec_future = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _guard = ActiveWorkerGuard {
                counter: active_counter,
            };

            #[cfg(test)]
            if let Some(delay) = test_delay {
                std::thread::sleep(delay);
            }

            // Built-in WasmEdge monolithic WASI is permanently disabled (`wasi(false)`).
            let common_options = CommonConfigOptions::default()
                .bulk_memory_operations(true)
                .threads(false);
            let runtime_options = RuntimeConfigOptions::default().max_memory_pages(max_pages);
            let host_options = HostRegistrationConfigOptions::default().wasi(false);
            let stat_options = StatisticsConfigOptions::new()
                .count_instructions(true)
                .measure_cost(true)
                .measure_time(true);

            let config = ConfigBuilder::new(common_options)
                .with_runtime_config(runtime_options)
                .with_host_registration_config(host_options)
                .with_statistics_config(stat_options)
                .build()
                .map_err(|e| anyhow::anyhow!("Failed to build WasmEdge config: {e}"))?;

            // WasmEdge 0.13.5 can hang while instantiating a guest start function.
            // Its exported-function timeout does not cover registration. Reject all
            // start sections before any native module loading or instantiation.
            if module_has_start_section(&module_bytes)? {
                return Ok((
                    Err(anyhow::anyhow!(
                        "WASM start sections are unsupported: automatic initialization cannot be safely bounded"
                    )),
                    0u64,
                ));
            }

            let module = Module::from_bytes(Some(&config), &module_bytes)
                .map_err(|e| anyhow::anyhow!("WASM module load/validation failed: {e}"))?;

            if let Some(initial_pages) = max_declared_initial_memory_pages(&module_bytes) {
                if initial_pages > max_pages {
                    return Ok((
                        Err(anyhow::anyhow!(
                            "WASM module initial memory ({initial_pages} pages) exceeds sandbox limit ({max_pages} pages)"
                        )),
                        0u64,
                    ));
                }
            }

            // Classify and authorize every single import independently prior to instantiation.
            let mut needs_wasi_import_module = false;
            for imp in module.imports() {
                let mod_name = imp.module_name();
                let sym_name = imp.name();
                if let Err(reason) = authorize_import(&mod_name, &sym_name, &capabilities) {
                    return Ok((Err(anyhow::anyhow!(reason)), 0u64));
                }
                if mod_name == "wasi_snapshot_preview1" {
                    needs_wasi_import_module = true;
                }
            }

            let arg_values: Vec<WasmValue> = match module.get_export(&func_name) {
                Some(ExternalInstanceType::Func(func_ty)) => {
                    let param_types = func_ty.args().unwrap_or(&[]);
                    if param_types.is_empty() {
                        Vec::new()
                    } else if param_types.iter().all(|t| *t == ValType::I32)
                        && inputs.len() == param_types.len() * 4
                    {
                        inputs
                            .chunks_exact(4)
                            .map(|chunk| {
                                WasmValue::from_i32(i32::from_le_bytes([
                                    chunk[0], chunk[1], chunk[2], chunk[3],
                                ]))
                            })
                            .collect()
                    } else {
                        return Ok((
                            Err(anyhow::anyhow!(
                                "Input encoding mismatch for function '{}' (expected {} args)",
                                func_name,
                                param_types.len()
                            )),
                            0u64,
                        ));
                    }
                }
                Some(other) => {
                    return Ok((
                        Err(anyhow::anyhow!(
                            "Export '{}' is a {other}, not an executable function",
                            func_name
                        )),
                        0u64,
                    ));
                }
                None => {
                    return Ok((
                        Err(anyhow::anyhow!(
                            "Exported function '{}' not found in WASM module",
                            func_name
                        )),
                        0u64,
                    ));
                }
            };

            let mut stat = Statistics::new()
                .map_err(|e| anyhow::anyhow!("Failed to create WasmEdge statistics: {e}"))?;
            let cost_table = vec![1u64; 512];
            stat.set_cost_table(&cost_table);
            stat.set_cost_limit(max_instructions);

            let mut vm = VmBuilder::new()
                .with_config(config)
                .with_statistics(stat)
                .build()
                .map_err(|e| anyhow::anyhow!("Failed to construct WasmEdge VM: {e}"))?;

            // Keep isolated minimal host import module alive across VM execution.
            let wasi_import = if needs_wasi_import_module {
                let mut builder = ImportObjectBuilder::new()
                    .with_func::<(), i32, NeverType>("sched_yield", host_wasi_sched_yield, None)
                    .map_err(|e| anyhow::anyhow!("Failed to bind sched_yield import: {e}"))?
                    .with_func::<i32, (), NeverType>("proc_exit", host_wasi_proc_exit, None)
                    .map_err(|e| anyhow::anyhow!("Failed to bind proc_exit import: {e}"))?;
                if capabilities.crypto_allowed {
                    builder = builder
                        .with_func::<(i32, i32), i32, NeverType>(
                            "random_get",
                            host_wasi_random_get,
                            None,
                        )
                        .map_err(|e| anyhow::anyhow!("Failed to bind random_get import: {e}"))?;
                }
                let imp_obj = builder
                    .build::<NeverType>("wasi_snapshot_preview1", None)
                    .map_err(|e| {
                        anyhow::anyhow!("Failed to build isolated WASI import module: {e}")
                    })?;
                vm.register_import_module(&imp_obj).map_err(|e| {
                    anyhow::anyhow!("Failed to register isolated WASI import module: {e}")
                })?;
                Some(imp_obj)
            } else {
                None
            };

            // Start sections have been rejected before native loading. Do not rely on
            // exported-function timeout or instruction metering to interrupt registration.
            let vm = match vm.register_module(Some("module"), module) {
                Ok(registered) => registered,
                Err(e) => {
                    return Ok((
                        Err(anyhow::anyhow!(
                            "Failed to instantiate/start WASM module: {e}"
                        )),
                        max_instructions,
                    ));
                }
            };

            #[cfg(all(target_os = "linux", not(target_env = "musl")))]
            let run_res =
                vm.run_func_with_timeout(Some("module"), &func_name, arg_values, max_duration);
            #[cfg(not(all(target_os = "linux", not(target_env = "musl"))))]
            let run_res = vm.run_func(Some("module"), &func_name, arg_values);

            let measured_cost = vm
                .statistics()
                .map(|s| s.cost().max(s.count()))
                .unwrap_or(0);
            drop(vm);
            drop(wasi_import);
            Ok((run_res.map_err(|e| anyhow::anyhow!("{e}")), measured_cost))
        });

        let result = tokio::time::timeout(max_duration, exec_future).await;
        let execution_time = start.elapsed().as_millis() as u64;

        match result {
            Err(_) => {
                let remaining_workers = self.active_native_executions();
                Ok(WasmResult {
                    output: vec![],
                    execution_time_ms: execution_time,
                    gas_used: max_instructions,
                    success: false,
                    error: Some(format!(
                        "Timeout exceeded - waiting future cancelled (active_native_workers={remaining_workers}; slot held until worker exit)"
                    )),
                })
            }
            Ok(Err(join_err)) => Err(anyhow::anyhow!(
                "WasmEdge execution task panicked or cancelled: {join_err}"
            )),
            Ok(Ok(Err(fatal_err))) => Err(fatal_err),
            Ok(Ok(Ok((Ok(returns), measured_cost)))) => {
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
            Ok(Ok(Ok((Err(e), measured_cost)))) => Ok(WasmResult {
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

#[cfg(feature = "wasm-runtime")]
fn host_wasi_sched_yield(
    _frame: CallingFrame,
    _inputs: Vec<WasmValue>,
    _data: *mut std::os::raw::c_void,
) -> std::result::Result<Vec<WasmValue>, HostFuncError> {
    std::thread::yield_now();
    Ok(vec![WasmValue::from_i32(0)])
}

#[cfg(feature = "wasm-runtime")]
fn host_wasi_proc_exit(
    _frame: CallingFrame,
    inputs: Vec<WasmValue>,
    _data: *mut std::os::raw::c_void,
) -> std::result::Result<Vec<WasmValue>, HostFuncError> {
    let code = inputs.first().map(|v| v.to_i32() as u32).unwrap_or(1);
    Err(HostFuncError::User(code))
}

#[cfg(feature = "wasm-runtime")]
fn host_wasi_random_get(
    frame: CallingFrame,
    inputs: Vec<WasmValue>,
    _data: *mut std::os::raw::c_void,
) -> std::result::Result<Vec<WasmValue>, HostFuncError> {
    use ring::rand::{SecureRandom, SystemRandom};

    const WASI_EINVAL: i32 = 28;
    const WASI_EIO: i32 = 29;
    const WASI_EOVERFLOW: i32 = 61;
    const MAX_RANDOM_GET_BYTES: usize = 64 * 1024;

    if inputs.len() != 2 || inputs[0].ty() != ValType::I32 || inputs[1].ty() != ValType::I32 {
        return Ok(vec![WasmValue::from_i32(WASI_EINVAL)]);
    }

    let ptr = inputs[0].to_i32();
    let len = inputs[1].to_i32();
    if ptr < 0 || len < 0 {
        return Ok(vec![WasmValue::from_i32(WASI_EINVAL)]);
    }
    let ptr_u = ptr as u32;
    let len_usize = len as usize;
    if len_usize > MAX_RANDOM_GET_BYTES {
        return Ok(vec![WasmValue::from_i32(WASI_EOVERFLOW)]);
    }

    let caller = Caller::from(frame);
    let Some(mut mem) = caller.memory(0) else {
        return Ok(vec![WasmValue::from_i32(WASI_EIO)]);
    };
    let end = (ptr_u as u64).saturating_add(len_usize as u64);
    if end > mem.size() {
        return Ok(vec![WasmValue::from_i32(WASI_EOVERFLOW)]);
    }

    let mut random_bytes = vec![0u8; len_usize];
    if SystemRandom::new().fill(&mut random_bytes).is_err() {
        return Ok(vec![WasmValue::from_i32(WASI_EIO)]);
    }
    if mem.write(&random_bytes, ptr_u).is_err() {
        return Ok(vec![WasmValue::from_i32(WASI_EIO)]);
    }

    Ok(vec![WasmValue::from_i32(0)])
}

fn read_bounded_module_bytes(
    path: &std::path::Path,
    max_module_bytes: usize,
) -> std::result::Result<Vec<u8>, String> {
    let meta =
        std::fs::metadata(path).map_err(|_| format!("Module not found: {}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("Module path is not a file: {}", path.display()));
    }
    if meta.len() > max_module_bytes as u64 {
        return Err(format!(
            "WASM module exceeds maximum allowed size ({} > {} bytes)",
            meta.len(),
            max_module_bytes
        ));
    }
    let file =
        std::fs::File::open(path).map_err(|_| format!("Module not found: {}", path.display()))?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_module_bytes));
    let mut limited = file.take((max_module_bytes as u64).saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed reading WASM module: {e}"))?;
    if buf.len() > max_module_bytes {
        return Err(format!(
            "WASM module exceeds maximum allowed size (> {} bytes)",
            max_module_bytes
        ));
    }
    Ok(buf)
}

/// Check the raw core-WASM section envelope before native loading. A start section
/// is forbidden regardless of its body, since registration has no qualified interrupt.
/// Reject invalid headers, overflowing section lengths and truncated sections rather
/// than treating a parse error as evidence that no start function is present.
#[cfg(any(feature = "wasm-runtime", test))]
fn module_has_start_section(bytes: &[u8]) -> Result<bool> {
    anyhow::ensure!(
        bytes.starts_with(b"\0asm\x01\0\0\0"),
        "Invalid core WASM header"
    );
    let mut pos = 8usize;
    let mut has_start = false;
    while pos < bytes.len() {
        let id = bytes[pos];
        pos += 1;
        let mut len = 0u32;
        let mut terminated = false;
        for shift in (0..35).step_by(7) {
            let byte = *bytes
                .get(pos)
                .ok_or_else(|| anyhow::anyhow!("Truncated WASM section length"))?;
            pos += 1;
            anyhow::ensure!(
                shift != 28 || byte & 0xf0 == 0,
                "Overflowing WASM section length"
            );
            len |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                terminated = true;
                break;
            }
        }
        anyhow::ensure!(terminated, "Invalid WASM section length");
        pos = pos
            .checked_add(len as usize)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| anyhow::anyhow!("Truncated WASM section payload"))?;
        has_start |= id == 8;
    }
    Ok(has_start)
}

/// Inspect the WebAssembly Memory Section (section id `5`) to return the maximum declared
/// initial linear-memory size (in 64 KiB pages) before module instantiation.
#[cfg(any(feature = "wasm-runtime", test))]
fn max_declared_initial_memory_pages(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 8 || &bytes[0..8] != b"\0asm\x01\0\0\0" {
        return None;
    }
    let mut pos = 8usize;
    let read_uleb32 = |data: &[u8], idx: &mut usize| -> Option<u32> {
        let mut res = 0u32;
        let mut shift = 0u32;
        loop {
            let b = *data.get(*idx)?;
            *idx += 1;
            res |= ((b & 0x7f) as u32).checked_shl(shift)?;
            if (b & 0x80) == 0 {
                return Some(res);
            }
            shift += 7;
            if shift >= 35 {
                return None;
            }
        }
    };

    while pos < bytes.len() {
        let sec_id = *bytes.get(pos)?;
        pos += 1;
        let sec_len = read_uleb32(bytes, &mut pos)? as usize;
        let sec_end = pos.checked_add(sec_len)?;
        if sec_end > bytes.len() {
            return None;
        }
        if sec_id == 5 {
            let mut mpos = pos;
            let count = read_uleb32(bytes, &mut mpos)?;
            let mut max_init = 0u32;
            for _ in 0..count {
                let flags = *bytes.get(mpos)?;
                mpos += 1;
                let init = read_uleb32(bytes, &mut mpos)?;
                max_init = max_init.max(init);
                if (flags & 0x01) != 0 {
                    let _ = read_uleb32(bytes, &mut mpos)?;
                }
            }
            return Some(max_init);
        }
        pos = sec_end;
    }
    None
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
        // Verify memory section pre-check parses `(memory 32)` -> Some(32)
        const MEM32: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // header
            0x05, 0x03, 0x01, 0x00, 0x20, // memory section: 1 memory, min=32
        ];
        assert_eq!(max_declared_initial_memory_pages(MEM32), Some(32));
    }

    #[test]
    fn test_start_section_envelope_fail_closed() {
        const HEADER: &[u8] = b"\0asm\x01\0\0\0";
        let module = |suffix: &[u8]| [HEADER, suffix].concat();
        assert!(!module_has_start_section(HEADER).unwrap());
        // A section ID byte in a custom-section payload is not a start section.
        assert!(!module_has_start_section(&module(&[0, 2, 0, 8])).unwrap());
        assert!(module_has_start_section(&module(&[8, 1, 0])).unwrap());
        assert!(module_has_start_section(&module(&[0, 2, 0, 8, 8, 1, 0])).unwrap());
        assert!(module_has_start_section(b"not wasm").is_err());
        assert!(module_has_start_section(&module(&[0, 0x80])).is_err());
        assert!(module_has_start_section(&module(&[0, 0xff, 0xff, 0xff, 0xff, 0x10])).is_err());
        assert!(module_has_start_section(&module(&[0, 4, 0, 8])).is_err());
    }

    #[test]
    fn test_capability_classification_and_mutation_sensitivity() {
        // Explicit import taxonomy verification (filesystem, descriptor I/O, network, crypto, runtime service, host env, unknown)
        assert_eq!(
            classify_import("wasi_snapshot_preview1", "path_open"),
            WasmImportCategory::Filesystem
        );
        assert_eq!(
            classify_import("wasi_snapshot_preview1", "fd_read"),
            WasmImportCategory::DescriptorIo
        );
        assert_eq!(
            classify_import("wasi_snapshot_preview1", "sock_connect"),
            WasmImportCategory::Network
        );
        assert_eq!(
            classify_import("wasi_snapshot_preview1", "random_get"),
            WasmImportCategory::CryptoRandom
        );
        assert_eq!(
            classify_import("wasi_snapshot_preview1", "sched_yield"),
            WasmImportCategory::PermittedRuntimeService
        );
        assert_eq!(
            classify_import("wasi_snapshot_preview1", "environ_get"),
            WasmImportCategory::HostEnvOrProcess
        );
        assert_eq!(
            classify_import("host", "exfiltrate"),
            WasmImportCategory::UnknownOrUnsupported
        );

        // Exhaustively check all 8 Boolean combinations of (filesystem_access, network_access, crypto_allowed)
        let mut supported_count = 0usize;
        let mut rejected_count = 0usize;
        for fs in [false, true] {
            for net in [false, true] {
                for crypto in [false, true] {
                    let caps = SandboxCapabilities::new(fs, net, crypto);
                    let res = caps.validate_supported();
                    if !fs && !net {
                        assert!(res.is_ok(), "({fs},{net},{crypto}) must be supported");
                        supported_count += 1;

                        // `random_get` succeeds ONLY when crypto=true; mutating crypto -> false rejects it.
                        let rng_res =
                            authorize_import("wasi_snapshot_preview1", "random_get", &caps);
                        assert_eq!(rng_res.is_ok(), crypto);

                        // Descriptor, filesystem, network, env, and unknown imports ALWAYS fail closed.
                        for (m, s) in [
                            ("wasi_snapshot_preview1", "path_open"),
                            ("wasi_snapshot_preview1", "fd_prestat_get"),
                            ("wasi_snapshot_preview1", "fd_read"),
                            ("wasi_snapshot_preview1", "fd_write"),
                            ("wasi_snapshot_preview1", "poll_oneoff"),
                            ("wasi_snapshot_preview1", "sock_open"),
                            ("wasi_snapshot_preview1", "sock_accept"),
                            ("wasi_snapshot_preview1", "environ_get"),
                            ("wasi_snapshot_preview1", "args_get"),
                            ("host", "exfiltrate"),
                        ] {
                            assert!(
                                authorize_import(m, s, &caps).is_err(),
                                "import {m}::{s} must be blocked under ({fs},{net},{crypto})"
                            );
                        }
                    } else {
                        assert!(res.is_err(), "({fs},{net},{crypto}) must fail closed");
                        assert!(
                            authorize_import("wasi_snapshot_preview1", "sched_yield", &caps)
                                .is_err()
                        );
                        rejected_count += 1;
                    }
                }
            }
        }
        assert_eq!(supported_count, 2);
        assert_eq!(rejected_count, 6);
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
            assert_eq!(engine.active_native_executions(), 0);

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

            // 6. All 8 Boolean capability combinations & fine-grained WASI import isolation
            let rng_wasm = wasmedge_sdk::wat2wasm(
                br#"(module
                    (import "wasi_snapshot_preview1" "random_get" (func $rng (param i32 i32) (result i32)))
                    (memory 1)
                    (func (export "compute") (result i32)
                        (i32.const 0) (i32.const 8) (call $rng)
                        (drop)
                        (i32.const 77)))"#,
            )
            .unwrap();
            let rng_path = tmp_dir.join(format!("rng_{}.wasm", std::process::id()));
            std::fs::write(&rng_path, &rng_wasm).unwrap();

            for fs in [false, true] {
                for net in [false, true] {
                    for crypto in [false, true] {
                        let caps = SandboxCapabilities::new(fs, net, crypto);
                        let cap_engine =
                            WasmEngine::new(WasmRuntime::WasmEdge, SandboxLimits::default())
                                .with_capabilities(caps);
                        let res = rt
                            .block_on(cap_engine.execute(WasmCall {
                                module_path: valid_path.to_string_lossy().to_string(),
                                function_name: "compute".to_string(),
                                inputs: vec![],
                            }))
                            .unwrap();
                        if !fs && !net {
                            assert!(
                                res.success,
                                "compute should pass for ({fs},{net},{crypto}): {:?}",
                                res.error
                            );
                            let rng_res = rt
                                .block_on(cap_engine.execute(WasmCall {
                                    module_path: rng_path.to_string_lossy().to_string(),
                                    function_name: "compute".to_string(),
                                    inputs: vec![],
                                }))
                                .unwrap();
                            assert_eq!(
                                rng_res.success, crypto,
                                "random_get must match crypto={crypto}, got {:?}",
                                rng_res.error
                            );
                            if crypto {
                                assert_eq!(rng_res.output, 77i32.to_le_bytes());
                            }
                        } else {
                            assert!(
                                !res.success,
                                "unsupported cap combo ({fs},{net},{crypto}) must fail closed"
                            );
                        }
                    }
                }
            }
            let _ = std::fs::remove_file(&rng_path);

            // 7. Negative: descriptor, filesystem, network, host-env, and unknown imports blocked even with crypto_allowed=true
            for (label, wat_src) in [
                (
                    "wasi_fs",
                    br#"(module (import "wasi_snapshot_preview1" "path_open" (func (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32))) (func (export "compute") (result i32) i32.const 1))"# as &[u8],
                ),
                (
                    "wasi_fd_read",
                    br#"(module (import "wasi_snapshot_preview1" "fd_read" (func (param i32 i32 i32 i32) (result i32))) (func (export "compute") (result i32) i32.const 1))"#,
                ),
                (
                    "wasi_fd_prestat",
                    br#"(module (import "wasi_snapshot_preview1" "fd_prestat_get" (func (param i32 i32) (result i32))) (func (export "compute") (result i32) i32.const 1))"#,
                ),
                (
                    "wasi_environ",
                    br#"(module (import "wasi_snapshot_preview1" "environ_get" (func (param i32 i32) (result i32))) (func (export "compute") (result i32) i32.const 1))"#,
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

            // 8. Negative: excessive initial memory & memory growth beyond SandboxLimits::memory_mb (1 MiB = 16 pages) fail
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
            let _ = std::fs::remove_file(&mem_path);

            let init_mem_wasm = wasmedge_sdk::wat2wasm(
                br#"(module (memory 32) (func (export "compute") (result i32) i32.const 1))"#,
            )
            .unwrap();
            let init_mem_path = tmp_dir.join(format!("init_mem_{}.wasm", std::process::id()));
            std::fs::write(&init_mem_path, &init_mem_wasm).unwrap();
            let init_mem_res = rt
                .block_on(mem_engine.execute(WasmCall {
                    module_path: init_mem_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(
                !init_mem_res.success,
                "excessive initial memory (32 pages > 16) must fail"
            );
            let _ = std::fs::remove_file(&init_mem_path);

            // 9. Negative: exported infinite loop must terminate; automatic start functions
            // must be rejected before instantiation, since native start interruption is unqualified.
            eprintln!("WASM qualification: exported infinite loop and recovery");
            let loop_wasm = wasmedge_sdk::wat2wasm(
                br#"(module (func (export "spin") (result i32) (loop $l br $l) i32.const 0))"#,
            )
            .unwrap();
            let loop_path = tmp_dir.join(format!("spin_{}.wasm", std::process::id()));
            std::fs::write(&loop_path, &loop_wasm).unwrap();
            let gas_engine = WasmEngine::new(WasmRuntime::WasmEdge, SandboxLimits::new(16, 2, 500));
            for attempt in 0..3 {
                eprintln!("WASM qualification: exported infinite loop attempt {attempt}");
                let loop_res = rt
                    .block_on(gas_engine.execute(WasmCall {
                        module_path: loop_path.to_string_lossy().to_string(),
                        function_name: "spin".to_string(),
                        inputs: vec![],
                    }))
                    .unwrap();
                assert!(
                    !loop_res.success,
                    "infinite loop must be rejected by the execution budget"
                );
                assert_eq!(gas_engine.active_native_executions(), 0);
            }
            // Repeated failure does not prevent clean recovery on valid call!
            let rec_res = rt
                .block_on(gas_engine.execute(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(rec_res.success && rec_res.output == 42i32.to_le_bytes());
            assert_eq!(gas_engine.active_native_executions(), 0);
            let _ = std::fs::remove_file(&loop_path);

            eprintln!("WASM qualification: start section rejection");
            let start_loop_wasm = wasmedge_sdk::wat2wasm(
                br#"(module (func $start_spin (loop $l br $l)) (start $start_spin) (func (export "compute") (result i32) i32.const 42))"#,
            )
            .unwrap();
            let start_loop_path = tmp_dir.join(format!("start_spin_{}.wasm", std::process::id()));
            std::fs::write(&start_loop_path, &start_loop_wasm).unwrap();
            let start_res = rt
                .block_on(gas_engine.execute(WasmCall {
                    module_path: start_loop_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(
                !start_res.success,
                "infinite (start) function must be rejected before instantiation"
            );
            assert!(start_res
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("WASM start sections are unsupported"));
            assert_eq!(gas_engine.active_native_executions(), 0);
            let _ = std::fs::remove_file(&start_loop_path);

            // A benign start function is equally unsupported: no selective execution
            // of automatic initialization until native cancellation is qualified.
            let benign_start = wasmedge_sdk::wat2wasm(
                br#"(module (func $init nop) (start $init) (func (export "compute") (result i32) i32.const 42))"#,
            )
            .unwrap();
            let benign_path = tmp_dir.join(format!("start_benign_{}.wasm", std::process::id()));
            std::fs::write(&benign_path, &benign_start).unwrap();
            let benign_res = rt
                .block_on(gas_engine.execute(WasmCall {
                    module_path: benign_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(!benign_res.success);
            assert!(benign_res
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("WASM start sections are unsupported"));
            assert_eq!(gas_engine.active_native_executions(), 0);
            let _ = std::fs::remove_file(&benign_path);
            eprintln!("WASM qualification: resource and concurrency bounds");

            // 10. Negative: oversized module, disabled instruction metering, concurrency saturation & residual background containment
            let tiny_size_engine = WasmEngine::new(
                WasmRuntime::WasmEdge,
                SandboxLimits::default().with_max_module_bytes(16),
            );
            let oversize_res = rt
                .block_on(tiny_size_engine.execute(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(!oversize_res.success);
            assert!(oversize_res
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("maximum allowed size"));

            let mut unmetered_limits = SandboxLimits::default();
            unmetered_limits.gas_metering_enabled = false;
            let unmetered_engine = WasmEngine::new(WasmRuntime::WasmEdge, unmetered_limits);
            let unmetered_res = rt
                .block_on(unmetered_engine.execute(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(!unmetered_res.success);
            assert!(unmetered_res
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("gas_metering_enabled=true"));

            // Residual timed-out background worker containment & concurrency saturation
            let slow_engine = WasmEngine::new(
                WasmRuntime::WasmEdge,
                SandboxLimits::default().with_max_concurrent_executions(1),
            )
            .with_test_timing_overrides(
                Some(Duration::from_millis(20)),
                Some(Duration::from_millis(120)),
            );
            let timed_out_res = rt
                .block_on(slow_engine.execute(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(!timed_out_res.success);
            assert!(timed_out_res
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("active_native_workers=1"));
            assert_eq!(slow_engine.active_native_executions(), 1);

            // Second execution while residual native worker still unwinding is rejected by concurrency gate!
            let busy_res = rt
                .block_on(slow_engine.execute(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(!busy_res.success);
            assert!(busy_res
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("concurrency limit exceeded"));

            // After residual worker finishes, active count returns to 0 and clean recovery works!
            std::thread::sleep(Duration::from_millis(150));
            assert_eq!(slow_engine.active_native_executions(), 0);
            let clean_after =
                slow_engine.with_test_timing_overrides(Some(Duration::from_secs(2)), None);
            let rec2 = rt
                .block_on(clean_after.execute(WasmCall {
                    module_path: valid_path.to_string_lossy().to_string(),
                    function_name: "compute".to_string(),
                    inputs: vec![],
                }))
                .unwrap();
            assert!(rec2.success);

            // 11. Negative: unsupported runtime & zero resource limits fail closed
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
