// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Task assignment strategy
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub enum TaskAssignmentStrategy {
    /// Select based on weighted health scores
    #[default]
    Weighted,
    /// Round-robin selection
    RoundRobin,
    /// Select least loaded node
    LeastLoaded,
    /// Select lowest latency node
    LatencyAware,
}

/// Schedulability classification for bounded workload reassignment (Phase 4B Section 3).
///
/// Explicitly separates workloads meeting unit-capacity preemptive EDF premises from
/// heterogeneous indivisible non-preemptive workloads, where unit-capacity EDF optimality
/// theorems do NOT automatically apply.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorkloadSchedulabilityClass {
    /// Divisible unit-capacity workload slices compatible with classical preemptive EDF premises.
    UnitCapacityPreemptive,
    /// Heterogeneous indivisible WASM workload: EDF ordering is a bounded heuristic only and
    /// admission requires explicit capacity + slack feasibility verification per candidate host.
    HeterogeneousIndivisibleNonPreemptive,
}

/// Snapshot of a worker node's remaining capacity and health at reassignment planning time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkerCapacitySnapshot {
    pub node_id: String,
    pub available_compute_mb: u32,
    pub queued_exec_ms: u64,
    pub estimated_latency_ms: f64,
    pub health_score: f64,
    pub bandwidth_mbps: f64,
    pub available: bool,
}

/// Task candidate for recovery/failover reassignment after worker loss or outage.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReassignableTask {
    pub task_id: String,
    pub required_compute_mb: u32,
    pub estimated_exec_ms: u64,
    pub deadline_ms: u64,
    pub prior_node_id: Option<String>,
    pub reassignment_count: u32,
    pub schedulability_class: WorkloadSchedulabilityClass,
}

/// Bounded reassignment safety and resource constraints.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReassignmentPolicy {
    /// Hard upper bound on migrations per task to prevent livelock/ping-ponging.
    pub max_reassignments_per_task: u32,
    /// Conservative transport + warm-up migration overhead charged to projected completion.
    pub migration_overhead_ms: u64,
    pub min_health_score: f64,
    pub min_bandwidth_mbps: f64,
    pub max_latency_ms: f64,
}

impl Default for ReassignmentPolicy {
    fn default() -> Self {
        Self {
            max_reassignments_per_task: 2,
            migration_overhead_ms: 25,
            min_health_score: 0.5,
            min_bandwidth_mbps: 10.0,
            max_latency_ms: 200.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReassignmentDecision {
    pub task_id: String,
    pub target_node_id: String,
    pub projected_completion_ms: u64,
    pub slack_ms: u64,
    pub schedulability_class: WorkloadSchedulabilityClass,
    pub schedulability_basis: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ReassignmentRejectionReason {
    MaxReassignmentsExceeded {
        attempts: u32,
        limit: u32,
    },
    NoEligibleWorkerWithCapacity {
        required_compute_mb: u32,
    },
    DeadlineInfeasible {
        min_projected_completion_ms: u64,
        deadline_ms: u64,
        schedulability_class: WorkloadSchedulabilityClass,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReassignmentRejection {
    pub task_id: String,
    pub reason: ReassignmentRejectionReason,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ReassignmentBatchReport {
    pub assigned: Vec<ReassignmentDecision>,
    pub rejected: Vec<ReassignmentRejection>,
}

/// Deterministic bounded deadline-aware workload reassigner.
pub struct BoundedDeadlineReassigner;

impl BoundedDeadlineReassigner {
    /// Plan bounded recovery assignments across `workers` for tasks needing migration.
    ///
    /// Guarantees:
    /// - Tasks with `reassignment_count >= policy.max_reassignments_per_task` are rejected
    ///   (prevents infinite retry/migration loops under sustained infrastructure failure).
    /// - Worker memory (`available_compute_mb`) and queue depth (`queued_exec_ms`) are
    ///   updated eagerly on every accepted placement so heterogeneous capacity cannot be over-committed.
    /// - Never returns an assignment whose projected completion exceeds `task.deadline_ms`.
    /// - Explicitly labels whether `UnitCapacityPreemptive` premises hold vs
    ///   `HeterogeneousIndivisibleNonPreemptive` feasibility checking.
    pub fn plan_reassignment(
        tasks_needing_recovery: &[ReassignableTask],
        workers: &mut [WorkerCapacitySnapshot],
        unavailable_nodes: &HashSet<String>,
        now_ms: u64,
        policy: &ReassignmentPolicy,
    ) -> ReassignmentBatchReport {
        let mut ordered: Vec<&ReassignableTask> = tasks_needing_recovery.iter().collect();
        // Deterministic earliest-deadline ordering; ties broken by estimated_exec_ms, then task_id.
        ordered.sort_by(|a, b| {
            a.deadline_ms
                .cmp(&b.deadline_ms)
                .then_with(|| a.estimated_exec_ms.cmp(&b.estimated_exec_ms))
                .then_with(|| a.task_id.cmp(&b.task_id))
        });

        let mut report = ReassignmentBatchReport::default();

        let policy_valid = policy.min_health_score.is_finite()
            && policy.min_bandwidth_mbps.is_finite()
            && policy.max_latency_ms.is_finite()
            && policy.max_latency_ms >= 0.0;

        for task in ordered {
            if task.reassignment_count >= policy.max_reassignments_per_task {
                report.rejected.push(ReassignmentRejection {
                    task_id: task.task_id.clone(),
                    reason: ReassignmentRejectionReason::MaxReassignmentsExceeded {
                        attempts: task.reassignment_count,
                        limit: policy.max_reassignments_per_task,
                    },
                });
                continue;
            }

            if !policy_valid {
                report.rejected.push(ReassignmentRejection {
                    task_id: task.task_id.clone(),
                    reason: ReassignmentRejectionReason::NoEligibleWorkerWithCapacity {
                        required_compute_mb: task.required_compute_mb,
                    },
                });
                continue;
            }

            let mut best_idx: Option<usize> = None;
            let mut best_completion: Option<u64> = None;
            let mut any_capacity_match = false;

            for (idx, worker) in workers.iter().enumerate() {
                if !worker.available || unavailable_nodes.contains(&worker.node_id) {
                    continue;
                }
                if task.prior_node_id.as_deref() == Some(worker.node_id.as_str()) {
                    continue;
                }
                if !worker.health_score.is_finite()
                    || !worker.bandwidth_mbps.is_finite()
                    || !worker.estimated_latency_ms.is_finite()
                    || worker.estimated_latency_ms < 0.0
                {
                    continue;
                }
                if worker.health_score < policy.min_health_score
                    || worker.bandwidth_mbps < policy.min_bandwidth_mbps
                    || worker.estimated_latency_ms > policy.max_latency_ms
                {
                    continue;
                }
                if worker.available_compute_mb < task.required_compute_mb {
                    continue;
                }

                any_capacity_match = true;
                let latency_ms = worker.estimated_latency_ms.ceil() as u64;
                let projected = now_ms
                    .saturating_add(policy.migration_overhead_ms)
                    .saturating_add(worker.queued_exec_ms)
                    .saturating_add(task.estimated_exec_ms)
                    .saturating_add(latency_ms);

                let better = match (best_completion, best_idx) {
                    (None, _) => true,
                    (Some(cur), Some(prev_idx)) => {
                        projected < cur
                            || (projected == cur && worker.node_id < workers[prev_idx].node_id)
                    }
                    (Some(cur), None) => projected < cur,
                };
                if better {
                    best_completion = Some(projected);
                    best_idx = Some(idx);
                }
            }

            if !any_capacity_match {
                report.rejected.push(ReassignmentRejection {
                    task_id: task.task_id.clone(),
                    reason: ReassignmentRejectionReason::NoEligibleWorkerWithCapacity {
                        required_compute_mb: task.required_compute_mb,
                    },
                });
                continue;
            }

            let projected = best_completion.expect("capacity match implies projected time");
            if projected > task.deadline_ms {
                report.rejected.push(ReassignmentRejection {
                    task_id: task.task_id.clone(),
                    reason: ReassignmentRejectionReason::DeadlineInfeasible {
                        min_projected_completion_ms: projected,
                        deadline_ms: task.deadline_ms,
                        schedulability_class: task.schedulability_class,
                    },
                });
                continue;
            }

            let idx = best_idx.expect("best_idx set");
            let chosen = &mut workers[idx];
            chosen.available_compute_mb = chosen
                .available_compute_mb
                .saturating_sub(task.required_compute_mb);
            chosen.queued_exec_ms = chosen
                .queued_exec_ms
                .saturating_add(policy.migration_overhead_ms)
                .saturating_add(task.estimated_exec_ms);

            let basis = match task.schedulability_class {
                WorkloadSchedulabilityClass::UnitCapacityPreemptive => {
                    "unit_capacity_edf_premise_satisfied".to_string()
                }
                WorkloadSchedulabilityClass::HeterogeneousIndivisibleNonPreemptive => {
                    "heterogeneous_non_preemptive_capacity_and_deadline_verified_without_unit_edf_extrapolation".to_string()
                }
            };

            report.assigned.push(ReassignmentDecision {
                task_id: task.task_id.clone(),
                target_node_id: chosen.node_id.clone(),
                projected_completion_ms: projected,
                slack_ms: task.deadline_ms.saturating_sub(projected),
                schedulability_class: task.schedulability_class,
                schedulability_basis: basis,
            });
        }

        report
    }
}
