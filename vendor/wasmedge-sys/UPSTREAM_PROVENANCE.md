# Upstream Provenance & Minimal Security Patch — `wasmedge-sys`

- **Crate:** `wasmedge-sys`
- **Pinned Version:** `0.17.5` (compatible with `wasmedge-sdk@0.13.2` and WasmEdge C SDK `0.13.5`)
- **Upstream Repository:** `https://github.com/WasmEdge/wasmedge-rust-sdk`
- **Immutable Upstream Revision (`.cargo_vcs_info.json`):** `e914908b2fc7b1aa9452d99d6e370c28d7fe7524` (`crates/wasmedge-sys`)
- **License:** `Apache-2.0` (preserved verbatim in `vendor/wasmedge-sys/LICENSE` from upstream `wasmedge-rust-sdk` tag `0.13.2`/`0.17.5`)

## Reason for Patching (`[patch.crates-io]`)

Upstream `wasmedge-sys@0.17.5` (and newer upstream releases through `0.21.1`) declares optional `[build-dependencies.reqwest] = "0.11"` to support an HTTP archive downloader gated behind `feature = "standalone"`. Cargo unconditionally resolves optional `[build-dependencies]` into `Cargo.lock`, introducing 8 RustSec CVEs (`reqwest@0.11.27` -> `h2@0.3.27`, `rustls@0.21.12`, `rustls-webpki@0.101.7`, `webpki-roots@0.25.4`) plus `rustls-pemfile@1.0.4`.

## Minimal Diff Summary

1. **`Cargo.toml`:** Removed unused standalone archive build-dependencies (`reqwest`, `flate2`, `sha256`, `tar`).
2. **`build.rs`:** Added `#[cfg(feature = "standalone")] compile_error!(...)` so the unsupported build-time downloader fails closed at compile time and cannot execute silently.
3. **`build_standalone.rs`:** Replaced the HTTP archive downloader with a fail-closed panic stub.
4. **No runtime C FFI wrapper files (`src/`) were altered.** System/CI/Docker WasmEdge `0.13.5` installation with SHA-256 verification remains unchanged.
