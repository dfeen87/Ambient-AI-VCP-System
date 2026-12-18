# Multi-stage build for Ambient AI VCP API Server
# Aligned with rust-toolchain.toml (1.93.1) and WasmEdge 0.13.5 with SHA-256 verification.
FROM rust:1.93.1-slim-bookworm AS builder
WORKDIR /app

ARG WASMEDGE_VERSION=0.13.5
ARG WASMEDGE_X86_64_SHA256=0a27084e3a8d19e4075229dc6a7a389d8b1df83ac18a4156e3e45872126d350d
ARG WASMEDGE_AARCH64_SHA256=7b9cff6eb79f30fa781136935175d4da52113771325e594b62addb5c96494102

# Install build dependencies, Node.js 20 LTS, and integrity-verified WasmEdge 0.13.5
RUN apt-get update && \
    apt-get install -y --no-install-recommends curl ca-certificates libssl-dev pkg-config git python3 nodejs npm && \
    rm -rf /var/lib/apt/lists/* && \
    arch="$(uname -m)" && \
    case "${arch}" in \
      x86_64)  we_arch="x86_64";  we_sha="${WASMEDGE_X86_64_SHA256}" ;; \
      aarch64) we_arch="aarch64"; we_sha="${WASMEDGE_AARCH64_SHA256}" ;; \
      *) echo "Unsupported architecture: ${arch}" >&2; exit 1 ;; \
    esac && \
    curl -sSfL "https://github.com/WasmEdge/WasmEdge/releases/download/${WASMEDGE_VERSION}/WasmEdge-${WASMEDGE_VERSION}-ubuntu20.04_${we_arch}.tar.gz" -o /tmp/wasmedge.tar.gz && \
    echo "${we_sha}  /tmp/wasmedge.tar.gz" | sha256sum -c - && \
    tar -xzf /tmp/wasmedge.tar.gz -C /usr/local --strip-components=1 && \
    rm -f /tmp/wasmedge.tar.gz

# Copy workspace manifests, lockfile, and minimal vendored patches
COPY Cargo.toml Cargo.lock ./
COPY vendor ./vendor
COPY crates ./crates

# Generate self-hosted font assets required by embedded api-server assets
RUN cd crates/api-server && npm install --no-audit --no-fund

# Build the API server with locked dependencies
RUN cargo build --release --locked --bin api-server

# Runtime stage
FROM debian:bookworm-slim AS runtime
WORKDIR /app

# Install runtime dependencies including wget for HEALTHCHECK
RUN apt-get update && \
    apt-get install -y --no-install-recommends libssl3 ca-certificates wget && \
    rm -rf /var/lib/apt/lists/*

# Copy the API server binary from builder
COPY --from=builder /app/target/release/api-server /app/api-server
# Copy WasmEdge shared libraries into runtime image
COPY --from=builder /usr/local/lib/libwasmedge.so* /usr/local/lib/
RUN ldconfig

# Copy migrations directory
COPY crates/api-server/migrations /app/migrations
# Copy self-hosted font assets (generated during the build stage by npm)
COPY --from=builder /app/crates/api-server/assets/fonts /app/crates/api-server/assets/fonts

# Create non-root user
RUN useradd -m -u 1000 ambient && \
    chown -R ambient:ambient /app
USER ambient

# Expose port (Render.com uses PORT env var)
EXPOSE 10000

# Health check using wget (explicitly installed above)
HEALTHCHECK --interval=30s --timeout=10s --start-period=40s --retries=3 \
    CMD wget -q -O /dev/null http://127.0.0.1:10000/api/v1/health || exit 1

# Run the API server
CMD ["/app/api-server"]
