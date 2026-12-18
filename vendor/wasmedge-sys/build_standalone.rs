use super::debug;

/// Phase 4C.1 Security Patch:
/// Upstream `wasmedge-sys@0.17.5` declared `[build-dependencies] reqwest = "0.11"` (and
/// archive helpers `flate2`, `sha256`, `tar`) solely for the optional `standalone` download feature.
/// Because Ambient AI VCP installs WasmEdge 0.13.5 via integrity-verified installers/Docker
/// stages and `build.rs` blocks `feature = "standalone"` at compile time via `compile_error!`,
/// this stub fails closed and removes all unmaintained/vulnerable TLS build-dependency crates.
pub fn get_standalone_libwasmedge() -> std::path::PathBuf {
    debug!("standalone WasmEdge download path is disabled by security policy");
    panic!("wasmedge-sys/standalone is disabled; install integrity-verified WasmEdge 0.13.5 on the host")
}
