# Phase 4C — Native WasmEdge Runtime Qualification

**Historical code candidate:** `f5b81c1fce3deb5fcbd8d0810ae29db267fab218`
**Current verified checkpoint:** `5a4a1d3cce52896f5379a4630d5786a3cc752030` ([run 758](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/50317883779))
**Prior Broken Baseline:** `3d3733b52e269197f17368bfa3c44f66f3951fa5` (5 SDK compilation failures against `wasmedge-sdk@0.13.2` / WasmEdge `0.13.5`)  
**Hosted Qualification Job:** CI Run [`49924226880` / Job `153870639741`](https://github.com/dfeen87/Ambient-AI-VCP-System/actions/runs/49924226880/job/153870639741)

---

> The test matrix below records the historical run on `f5b81c1`. Later run `49937339193` exposed a native start-function stall and Docker cleanup failure. The subsequent correction rejects **all** WASM start sections before native loading, including benign starts; it does not prove native interruption of start functions or general execution termination. See [the corrective note](../phase4c1/CI_BLOCKER_CORRECTIVE_NOTE.md). Run 758 passed native and Docker qualification on the verified checkpoint.

## 1. Root Cause & Remediation Summary

The prior workspace compiled under default features (`wasm-runtime` disabled), masking 5 compilation failures against pinned `wasmedge-sdk@0.13.2` + `wasmedge-types@0.4.4`:

| Broken Reference at `3d3733b` | Corrected `wasmedge-sdk@0.13.2` Interface in `crates/wasm-engine/src/lib.rs` |
| :--- | :--- |
| `CommonConfigOptions::with_bulk_memory_operations` | `CommonConfigOptions::default().bulk_memory_operations(true).threads(false)` |
| `RuntimeConfigOptions` / `HostRegistrationConfigOptions` / `StatisticsConfigOptions` chaining | Separate `ConfigBuilder` stages enforcing `max_memory_pages(memory_mb * 16)`, `wasi(enable_wasi)`, and `StatisticsConfigOptions::default().instruction_counting(true)` |
| `vm.load_wasm_from_file(...)` | `Module::from_file(Some(&config), &call.module_path)?` + explicit `vm.register_module(Some("module"), module)?` |
| `vm.validate(...)` & wrong import check | Pre-instantiation inspection via `module.imports()`, blocking disallowed WASI or host imports before VM execution; `VmBuilder::new().with_config(config).build()?` |
| `vm.run_func(..., params!(...))` wrong arity | Typed `FuncType::args()` inspection encoding JSON numeric arguments into `WasmVal::from_i32(...)` via `tokio::task::spawn_blocking`, using `vm.run_func_with_timeout(Some("module"), ..., call_timeout)` on glibc Linux or `vm.run_func` otherwise, wrapped by outer `tokio::time::timeout` |

Additionally:
- Implemented real repeated execution check in `WasmEngine::verify_call_determinism` ([lib.rs](../../../crates/wasm-engine/src/lib.rs#L334)) rather than a stubbed return value.
- Gated `test_wasm_runtime_disabled_path_returns_runtime_error_for_existing_module` with `#[cfg(not(feature = "wasm-runtime"))]` and replaced `.unwrap()` on the process-env test `Mutex` with `.unwrap_or_else(|e| e.into_inner())` in `f5b81c1` after observing mutex poisoning in run `49923262983`.

---

## 2. Substantive Sandbox Security Claims

- **Intended controls:** Confined module paths, default-deny WASI/host imports, memory limits, instruction costs and timeouts are exercised by bounded tests. These tests do not establish general deterministic execution, native process isolation, universal termination, or absence of host mutation.
- **Assumptions:** Pinned WasmEdge `0.13.5` C shared library (`libwasmedge.so`) installed via integrity-verified SHA-256 tarball (`.github/actions/setup-rust-wasmedge/action.yml` & `Dockerfile`), and guest calls operate within declared `WasmLimits`.
- **Authoritative Enforcement Boundary:**
  - Path confinement: `WasmEngine::validate_module_path` (canonicalized workspace/module root prefix check).
  - Config, import filter, and execution VM: `WasmEngine::execute_wasmedge` ([lib.rs](../../../crates/wasm-engine/src/lib.rs#L142)), `Statistics::set_cost_table(&[1u64; 512])`, `set_cost_limit(max_instructions)`.
- **Implementation Paths:**
  - `crates/wasm-engine/src/lib.rs`
  - `crates/wasm-engine/src/limits.rs`
  - `crates/wasm-engine/src/sandbox.rs`

---

## 3. Positive & Negative Verification Matrix (`--features wasm-runtime`)

Executed natively against WasmEdge `0.13.5` in Hosted CI Run `49924226880` (`runtime-qualification / Native WasmEdge Runtime Qualification`, job `153870639741`):

```text
running 6 tests
test limits::tests::test_default_limits ... ok
test limits::tests::test_strict_limits ... ok
test tests::test_engine_creation ... ok
test tests::test_module_not_found ... ok
test tests::test_module_path_rejected_outside_roots ... ok
test tests::test_wasmedge_positive_execution_and_negative_sandbox_boundaries ... ok
test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.01s
```

Inside `test_wasmedge_positive_execution_and_negative_sandbox_boundaries` and sibling unit tests, **9 concrete runtime scenarios** were exercised:

| Scenario | Classification | Expected Outcome | Observed Result |
| :--- | :--- | :--- | :--- |
| Valid WASM module execution (`const 42`) | Positive witness | Returns `[42]` without error | Passed (`ok`) |
| Deterministic I/O correspondence (`add(17, 25)` repeated via `verify_call_determinism`) | Positive witness | Identical output (`42`) and `Ok(true)` | Passed (`ok`) |
| Invalid / corrupt WASM bytes | Negative boundary | Clean `Err(...)` during load/validation | Passed (`ok`) |
| Module path traversal / escape outside configured roots | Negative boundary | Rejected before WasmEdge load | Passed (`ok`) |
| WASI filesystem/network disabled (`filesystem_access=false, network_access=false`) on WASI-importing module | Negative sandbox | Default-deny pre-instantiation rejection (`wasi_snapshot_preview1` blocked) | Passed (`ok`) |
| Unauthorized custom host import (`env::forbidden_host_call`) | Negative sandbox | Pre-instantiation rejection of unauthorized import | Passed (`ok`) |
| Linear memory expansion exceeding strict limit (`16` pages = `1 MiB`) | Negative resource limit | `memory.grow` capped / rejected cleanly | Passed (`ok`) |
| Infinite loop infinite instruction spin | Negative compute limit | Returned a failed result under the configured cost limit and timeout; the timing does not isolate the mechanism | Passed (`ok`) |
| Unsupported runtime variant (`Wasmer`) & zero-limit rejection | Negative failure propagation | Explicit `WasmError`, no silent fallback | Passed (`ok`) |

Without `--features wasm-runtime` (Core CI + macOS local verification), `wasm-engine` passes `6/6` tests including `test_wasm_runtime_disabled_path_returns_runtime_error_for_existing_module` verifying fail-closed `RuntimeError` when native WASM support is not compiled in.

---

## 4. Residual Limitations

- The historical eight-advisory `wasmedge-sys` build dependency path was removed by a local patch. The patch rejects `standalone`; see [dependency disposition](DEPENDENCY_ADVISORY_DISPOSITION.md).
- WasmEdge C-level `run_func_with_timeout` is enabled under `target_env = "gnu"`; non-glibc hosts rely on WasmEdge instruction cost metering plus outer `tokio::time::timeout` (the outer timeout can stop waiting without proving that a native worker has stopped).
