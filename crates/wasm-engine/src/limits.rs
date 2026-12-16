// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use serde::{Deserialize, Serialize};

fn default_max_module_bytes() -> usize {
    16 * 1024 * 1024 // 16 MiB
}

fn default_max_concurrent_executions() -> usize {
    8
}

/// Resource limits for WASM sandbox
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxLimits {
    pub memory_mb: u32,
    pub timeout_seconds: u32,
    pub max_instructions: u64,
    pub gas_metering_enabled: bool,
    #[serde(default = "default_max_module_bytes")]
    pub max_module_bytes: usize,
    #[serde(default = "default_max_concurrent_executions")]
    pub max_concurrent_executions: usize,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            memory_mb: 512,
            timeout_seconds: 30,
            max_instructions: 10_000_000_000, // 10 billion
            gas_metering_enabled: true,
            max_module_bytes: default_max_module_bytes(),
            max_concurrent_executions: default_max_concurrent_executions(),
        }
    }
}

impl SandboxLimits {
    pub fn new(memory_mb: u32, timeout_seconds: u32, max_instructions: u64) -> Self {
        Self {
            memory_mb,
            timeout_seconds,
            max_instructions,
            gas_metering_enabled: true,
            max_module_bytes: default_max_module_bytes(),
            max_concurrent_executions: default_max_concurrent_executions(),
        }
    }

    pub fn with_max_module_bytes(mut self, max_module_bytes: usize) -> Self {
        self.max_module_bytes = max_module_bytes;
        self
    }

    pub fn with_max_concurrent_executions(mut self, max_concurrent_executions: usize) -> Self {
        self.max_concurrent_executions = max_concurrent_executions;
        self
    }

    pub fn strict() -> Self {
        Self {
            memory_mb: 256,
            timeout_seconds: 10,
            max_instructions: 1_000_000_000,
            gas_metering_enabled: true,
            max_module_bytes: 4 * 1024 * 1024,
            max_concurrent_executions: 4,
        }
    }

    pub fn relaxed() -> Self {
        Self {
            memory_mb: 1024,
            timeout_seconds: 60,
            max_instructions: 50_000_000_000,
            gas_metering_enabled: true,
            max_module_bytes: 64 * 1024 * 1024,
            max_concurrent_executions: 16,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_limits() {
        let limits = SandboxLimits::default();
        assert_eq!(limits.memory_mb, 512);
        assert_eq!(limits.timeout_seconds, 30);
        assert!(limits.gas_metering_enabled);
        assert_eq!(limits.max_module_bytes, 16 * 1024 * 1024);
        assert_eq!(limits.max_concurrent_executions, 8);
    }

    #[test]
    fn test_strict_limits() {
        let limits = SandboxLimits::strict();
        assert_eq!(limits.memory_mb, 256);
        assert_eq!(limits.timeout_seconds, 10);
        assert_eq!(limits.max_module_bytes, 4 * 1024 * 1024);
        assert_eq!(limits.max_concurrent_executions, 4);
    }
}
