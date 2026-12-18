// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use serde::{Deserialize, Serialize};

/// Sandbox capabilities configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxCapabilities {
    pub filesystem_access: bool,
    pub network_access: bool,
    pub crypto_allowed: bool,
}

impl Default for SandboxCapabilities {
    fn default() -> Self {
        Self {
            filesystem_access: false,
            network_access: false,
            crypto_allowed: true,
        }
    }
}

impl SandboxCapabilities {
    pub fn new(filesystem: bool, network: bool, crypto: bool) -> Self {
        Self {
            filesystem_access: filesystem,
            network_access: network,
            crypto_allowed: crypto,
        }
    }

    pub fn no_access() -> Self {
        Self {
            filesystem_access: false,
            network_access: false,
            crypto_allowed: false,
        }
    }

    /// Validate whether the requested capability combination can be safely isolated by WasmEdge.
    ///
    /// Security boundary analysis (Phase 4C.1):
    /// - `filesystem_access`: WasmEdge's built-in WASI host module shares a single descriptor table
    ///   between files, stdio (`fd 0/1/2` inherited handles), and sockets, and exposes host paths
    ///   without scoped preopen/quota attenuation in `SandboxCapabilities`. Rejected fail-closed.
    /// - `network_access`: WasmEdge's built-in WASI socket extensions bypass Ambient AI's
    ///   `StructuredEgressPolicy`, CIDR SSRF protections, and lease revocation. Rejected fail-closed.
    /// - `crypto_allowed`: Safely implemented via an isolated minimal host import (`random_get`)
    ///   backed directly by `ring::rand::SystemRandom`, with monolithic WasmEdge WASI disabled.
    pub fn validate_supported(&self) -> Result<(), String> {
        if self.filesystem_access {
            return Err(
                "Unsupported WASM capability 'filesystem_access=true': WasmEdge built-in WASI exposes inherited host descriptors and unattenuated descriptor tables; failing closed"
                    .to_string(),
            );
        }
        if self.network_access {
            return Err(
                "Unsupported WASM capability 'network_access=true': WasmEdge WASI sockets bypass structured egress policy and CIDR SSRF controls; failing closed"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// Explicit security classification of every guest-requested host import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasmImportCategory {
    /// Path and directory operations (`path_*`, `fd_readdir`, `fd_prestat_*`).
    Filesystem,
    /// Descriptor-based I/O (`fd_read`, `fd_write`, `fd_close`, `fd_fdstat_get`, `poll_oneoff`).
    /// Treated as dangerous/privileged even without `path_open` due to inherited stdio handles
    /// and shared file/socket descriptor confusion.
    DescriptorIo,
    /// Raw socket operations (`sock_*`, `wasi:sockets/*`).
    Network,
    /// Cryptographic / CSPRNG randomness (`wasi_snapshot_preview1::random_get`).
    CryptoRandom,
    /// Unsupported external cryptographic host plugin (`wasi_crypto*`).
    UnsupportedCryptoPlugin,
    /// Non-ambient runtime scheduling / clean exit services (`sched_yield`, `proc_exit`).
    PermittedRuntimeService,
    /// Host process environment/argument/signal access (`environ_*`, `args_*`, `proc_raise`, `clock_*`).
    HostEnvOrProcess,
    /// Any unrecognized module or symbol name (fails closed).
    UnknownOrUnsupported,
}

/// Classify an imported `(module_name, symbol_name)` explicitly.
pub fn classify_import(module_name: &str, symbol_name: &str) -> WasmImportCategory {
    if module_name == "wasi_snapshot_preview1" || module_name == "wasi_unstable" {
        return match symbol_name {
            "path_create_directory"
            | "path_filestat_get"
            | "path_filestat_set_size"
            | "path_filestat_set_times"
            | "path_link"
            | "path_open"
            | "path_readlink"
            | "path_remove_directory"
            | "path_rename"
            | "path_symlink"
            | "path_unlink_file"
            | "fd_advise"
            | "fd_allocate"
            | "fd_datasync"
            | "fd_fdstat_set_flags"
            | "fd_fdstat_set_rights"
            | "fd_filestat_get"
            | "fd_filestat_set_size"
            | "fd_filestat_set_times"
            | "fd_pread"
            | "fd_prestat_dir_name"
            | "fd_prestat_get"
            | "fd_pwrite"
            | "fd_readdir"
            | "fd_renumber"
            | "fd_seek"
            | "fd_sync"
            | "fd_tell" => WasmImportCategory::Filesystem,

            "fd_read" | "fd_write" | "fd_close" | "fd_fdstat_get" | "poll_oneoff" => {
                WasmImportCategory::DescriptorIo
            }

            "sock_open" | "sock_bind" | "sock_listen" | "sock_accept" | "sock_connect"
            | "sock_recv" | "sock_recv_from" | "sock_send" | "sock_send_to" | "sock_shutdown"
            | "sock_getpeeraddr" | "sock_getlocaladdr" | "sock_getsockopt" | "sock_setsockopt"
            | "sock_getaddrinfo" => WasmImportCategory::Network,

            "random_get" => WasmImportCategory::CryptoRandom,

            "sched_yield" | "proc_exit" => WasmImportCategory::PermittedRuntimeService,

            "environ_get" | "environ_sizes_get" | "args_get" | "args_sizes_get" | "proc_raise"
            | "clock_res_get" | "clock_time_get" => WasmImportCategory::HostEnvOrProcess,

            _ => WasmImportCategory::UnknownOrUnsupported,
        };
    }

    if module_name.starts_with("wasi:sockets") || module_name == "wasi_ephemeral_sock" {
        return WasmImportCategory::Network;
    }
    if module_name.starts_with("wasi:filesystem") {
        return WasmImportCategory::Filesystem;
    }
    if module_name.starts_with("wasi_crypto") || module_name.starts_with("wasi:crypto") {
        return WasmImportCategory::UnsupportedCryptoPlugin;
    }

    WasmImportCategory::UnknownOrUnsupported
}

/// Authorize a classified import against active [`SandboxCapabilities`].
///
/// Only explicit, non-ambient [`WasmImportCategory::PermittedRuntimeService`] and
/// (when `crypto_allowed == true`) [`WasmImportCategory::CryptoRandom`] imports are permitted.
/// All filesystem, descriptor I/O, network, host environment, and unknown imports fail closed.
pub fn authorize_import(
    module_name: &str,
    symbol_name: &str,
    capabilities: &SandboxCapabilities,
) -> Result<WasmImportCategory, String> {
    capabilities.validate_supported()?;
    let category = classify_import(module_name, symbol_name);
    match category {
        WasmImportCategory::PermittedRuntimeService => {
            if module_name == "wasi_snapshot_preview1" {
                Ok(category)
            } else {
                Err(format!(
                    "Unauthorized WASM import '{module_name}::{symbol_name}' (unsupported WASI version)"
                ))
            }
        }
        WasmImportCategory::CryptoRandom => {
            if capabilities.crypto_allowed && module_name == "wasi_snapshot_preview1" {
                Ok(category)
            } else {
                Err(format!(
                    "Unauthorized WASM import '{module_name}::{symbol_name}': crypto_allowed capability is disabled"
                ))
            }
        }
        WasmImportCategory::Filesystem => Err(format!(
            "Unauthorized WASM import '{module_name}::{symbol_name}' blocked: filesystem capability unsupported/denied"
        )),
        WasmImportCategory::DescriptorIo => Err(format!(
            "Unauthorized WASM import '{module_name}::{symbol_name}' blocked: inherited/shared descriptor I/O denied"
        )),
        WasmImportCategory::Network => Err(format!(
            "Unauthorized WASM import '{module_name}::{symbol_name}' blocked: network capability unsupported/denied"
        )),
        WasmImportCategory::HostEnvOrProcess => Err(format!(
            "Unauthorized WASM import '{module_name}::{symbol_name}' blocked: host environment/process inspection denied"
        )),
        WasmImportCategory::UnsupportedCryptoPlugin | WasmImportCategory::UnknownOrUnsupported => {
            Err(format!(
                "Unauthorized WASM import '{module_name}::{symbol_name}' blocked: unknown or unsupported host service"
            ))
        }
    }
}
