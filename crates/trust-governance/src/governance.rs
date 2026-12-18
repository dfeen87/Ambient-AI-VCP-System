// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

//! Structural trust governance:
//! - Explicit authority roles and scoped permissions.
//! - Transitive dependency graph and shared trust-root detection (`cl(R_A) ∩ cl(R_B)`).
//! - Separation of policy distribution from trust-root admission.
//! - Governed credential enrollment, selective replacement, and epoch advancement.
//! - Byzantine honest-intersection quorum governance (`3c + 2f < n`, `q* = n - c - f`).

use crate::hybrid_auth::{
    verify_protected_signature, CanonicalEncoder, CryptoAlgorithmId, HybridAuthError,
    HybridPublicKey, HybridSignatureBundle, ReplayGuard, SecurityProfile,
    DOMAIN_GOVERNANCE_ACTION_V1,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityRole {
    /// Can admit/replace/revoke trust roots and advance authorization epochs.
    TrustRootAuthority,
    /// Can distribute and version operational policies, but CANNOT admit verification keys or trust roots.
    PolicyAdministrator,
    /// Can sign session leases within its authorized scope and epoch.
    SessionAuthority,
    /// Can authorize computational tasks and verify execution proofs/results.
    TaskCoordinator,
    /// Can execute tasks and submit results/proofs. Cannot modify policies or keys.
    ExecutionWorker,
    /// Can relay already-authorized policy bundles. Cannot introduce keys or alter policies.
    PeerSyncNode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    AdmitTrustRoot,
    ReplaceCredential,
    RevokeCredential,
    AdvanceEpoch,
    DistributePolicy,
    ModifyPolicy,
    AuthorizeSession,
    AuthorizeTask,
    VerifyProof,
    SubmitTaskResult,
    RelayPeerSync,
}

/// Canonical least-privilege permissions permitted for each [`AuthorityRole`].
pub fn max_permissions_for_role(role: AuthorityRole) -> BTreeSet<Permission> {
    use AuthorityRole::*;
    use Permission::*;
    match role {
        TrustRootAuthority => [
            AdmitTrustRoot,
            ReplaceCredential,
            RevokeCredential,
            AdvanceEpoch,
            DistributePolicy,
            ModifyPolicy,
        ]
        .into_iter()
        .collect(),
        PolicyAdministrator => [DistributePolicy, ModifyPolicy].into_iter().collect(),
        SessionAuthority => [AuthorizeSession].into_iter().collect(),
        TaskCoordinator => [AuthorizeTask, VerifyProof].into_iter().collect(),
        ExecutionWorker => [SubmitTaskResult].into_iter().collect(),
        PeerSyncNode => [RelayPeerSync].into_iter().collect(),
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum GovernanceError {
    #[error("unknown credential '{0}'")]
    UnknownCredential(String),

    #[error("credential '{0}' is revoked")]
    CredentialRevoked(String),

    #[error("credential '{key_id}' is not valid at epoch {epoch} (valid [{valid_from}, {valid_until:?}])")]
    CredentialNotValidInEpoch {
        key_id: String,
        epoch: u64,
        valid_from: u64,
        valid_until: Option<u64>,
    },

    #[error(
        "unauthorized action: key '{key_id}' with role {role:?} lacks permission {required:?}"
    )]
    MissingPermission {
        key_id: String,
        role: AuthorityRole,
        required: Permission,
    },

    #[error(
        "authority expansion rejected: role {role:?} cannot be granted permission {permission:?}"
    )]
    AuthorityExpansionRejected {
        role: AuthorityRole,
        permission: Permission,
    },

    #[error("self-authorized credential admission or replacement rejected for key '{0}'")]
    SelfAuthorizationRejected(String),

    #[error("credential '{0}' already exists")]
    DuplicateCredential(String),

    #[error("non-monotonic epoch transition rejected: current={current}, requested={requested}")]
    NonMonotonicEpoch { current: u64, requested: u64 },

    #[error(
        "policy version conflict for '{policy_id}' at version {version}: content hash mismatch"
    )]
    ConflictingPolicyVersion { policy_id: String, version: u64 },

    #[error("stale policy rejected for '{policy_id}': incoming version {incoming} < local version {local}")]
    StalePolicyVersion {
        policy_id: String,
        incoming: u64,
        local: u64,
    },

    #[error("infeasible Byzantine quorum: 3c + 2f >= n (n={n}, c={c}, f={f}, lhs={lhs})")]
    InfeasibleByzantineQuorum {
        n: usize,
        c: usize,
        f: usize,
        lhs: usize,
    },

    #[error("shared trust-root dependency collapses Byzantine quorum: effective compromised members {effective_c} violates 3c_eff + 2f < n (n={n}, f={f})")]
    SharedRootQuorumCollapse {
        n: usize,
        effective_c: usize,
        f: usize,
    },

    #[error("invalid governance configuration: {0}")]
    InvalidConfiguration(String),

    #[error("cryptographic verification error: {0}")]
    Crypto(#[from] HybridAuthError),
}

/// Registered credential in the governance trust registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecord {
    pub key_id: String,
    pub role: AuthorityRole,
    pub permissions: BTreeSet<Permission>,
    pub algorithm: CryptoAlgorithmId,
    pub public_key: HybridPublicKey,
    pub trust_root_id: String,
    pub valid_from_epoch: u64,
    pub valid_until_epoch: Option<u64>,
    pub revoked: bool,
    pub replaced_by: Option<String>,
}

/// Directed dependency graph modeling operational, administrative, hardware, and
/// cryptographic trust-root dependencies: `entity -> depends_on -> dependency`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyGraph {
    #[serde(default)]
    edges: HashMap<String, BTreeSet<String>>,
}

impl DependencyGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_dependency(&mut self, entity: impl Into<String>, depends_on: impl Into<String>) {
        self.edges
            .entry(entity.into())
            .or_default()
            .insert(depends_on.into());
    }

    /// Compute the reflexive transitive closure `cl(R)` of `roots`.
    pub fn transitive_closure(&self, roots: &[&str]) -> BTreeSet<String> {
        let mut visited = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();

        for &r in roots {
            if visited.insert(r.to_string()) {
                queue.push_back(r.to_string());
            }
        }

        while let Some(node) = queue.pop_front() {
            if let Some(deps) = self.edges.get(&node) {
                for dep in deps {
                    if visited.insert(dep.clone()) {
                        queue.push_back(dep.clone());
                    }
                }
            }
        }

        visited
    }

    /// Detect nominal and transitive shared trust roots between two authorization strands `R_A` and `R_B`.
    ///
    /// Directly operationalizes CRV's closure-disjointness invariant:
    /// `cl(R_A) ∩ cl(R_B) = ∅`.
    pub fn analyze_shared_roots(&self, strand_a: &[&str], strand_b: &[&str]) -> SharedRootAnalysis {
        let nominal_a: BTreeSet<String> = strand_a.iter().map(|s| (*s).to_string()).collect();
        let nominal_b: BTreeSet<String> = strand_b.iter().map(|s| (*s).to_string()).collect();
        let nominal_intersection: BTreeSet<String> =
            nominal_a.intersection(&nominal_b).cloned().collect();

        let closure_a = self.transitive_closure(strand_a);
        let closure_b = self.transitive_closure(strand_b);
        let transitive_intersection: BTreeSet<String> =
            closure_a.intersection(&closure_b).cloned().collect();

        let hidden_transitive_roots: BTreeSet<String> = transitive_intersection
            .difference(&nominal_intersection)
            .cloned()
            .collect();

        SharedRootAnalysis {
            nominal_disjoint: nominal_intersection.is_empty(),
            closure_disjoint: transitive_intersection.is_empty(),
            nominal_intersection,
            transitive_intersection,
            hidden_transitive_roots,
        }
    }

    /// Exact minimum initiating-root cut `κ_T(F; A)` (CRV-DEF-003) over small finite target
    /// families `targets`, where each target `T ∈ targets` is a slice of components that must
    /// all be compromised (`T ⊆ B(F ∪ X)`) for `T` to succeed.
    ///
    /// Returns `Some((min_cost, witness_roots))` for the smallest additional initiating-root
    /// subset `X ⊆ A \ F`, or `None` if no target in `targets` is reachable (`+∞`).
    /// Caps candidate initiating roots at 20 for exact subset enumeration.
    pub fn minimum_initiating_root_cut(
        &self,
        targets: &[&[&str]],
        prior_failures: &HashSet<&str>,
        admissible_roots: Option<&HashSet<&str>>,
    ) -> Result<Option<(usize, BTreeSet<String>)>, GovernanceError> {
        if targets.is_empty() {
            return Ok(None);
        }

        // Collect all nodes appearing in the graph and targets.
        let mut all_nodes: BTreeSet<String> = BTreeSet::new();
        for (entity, deps) in &self.edges {
            all_nodes.insert(entity.clone());
            for dep in deps {
                all_nodes.insert(dep.clone());
            }
        }
        for &target in targets {
            for &comp in target {
                all_nodes.insert(comp.to_string());
            }
        }
        for &f in prior_failures {
            all_nodes.insert(f.to_string());
        }

        // Candidate additional initiating roots A \ F.
        let candidates: Vec<String> = all_nodes
            .iter()
            .filter(|r| !prior_failures.contains(r.as_str()))
            .filter(|r| admissible_roots.is_none_or(|adm| adm.contains(r.as_str())))
            .cloned()
            .collect();

        // A failed dependency compromises entities that transitively depend on it;
        // the dependencies of a failed entity do not themselves fail by implication.
        let is_compromised_by = |root: &str, comp: &str| -> bool {
            // Component `comp` is compromised by initiating root `root` iff `root ∈ cl(comp)`
            // in the `entity -> depends_on` graph (i.e. `comp` transitively depends on `root`).
            self.transitive_closure(&[comp]).contains(root)
        };

        // Check if any target is already compromised under prior_failures alone (cost = 0).
        for &target in targets {
            if !target.is_empty()
                && target.iter().all(|&comp| {
                    prior_failures
                        .iter()
                        .any(|root| is_compromised_by(root, comp))
                })
            {
                return Ok(Some((0, BTreeSet::new())));
            }
        }

        if candidates.len() > 20 {
            return Err(GovernanceError::InvalidConfiguration(format!(
                "minimum_initiating_root_cut supports at most 20 candidate roots, got {}",
                candidates.len()
            )));
        }

        let n = candidates.len();
        // Precompute bitmask of candidate roots that compromise each component of each target.
        let mut target_hit_masks: Vec<Vec<u32>> = Vec::with_capacity(targets.len());
        for &target in targets {
            if target.is_empty() {
                continue;
            }
            let mut masks = Vec::new();
            let mut reachable = true;
            for &comp in target {
                let comp_already_hit = prior_failures
                    .iter()
                    .any(|root| is_compromised_by(root, comp));
                if comp_already_hit {
                    continue;
                }
                let mut mask = 0u32;
                for (i, cand) in candidates.iter().enumerate() {
                    if is_compromised_by(cand, comp) {
                        mask |= 1u32 << i;
                    }
                }
                if mask == 0 {
                    reachable = false;
                    break;
                }
                masks.push(mask);
            }
            if reachable {
                target_hit_masks.push(masks);
            }
        }

        if target_hit_masks.is_empty() {
            return Ok(None);
        }

        let mut best: Option<(usize, BTreeSet<String>)> = None;
        let total = 1usize << n;
        for subset in 1usize..total {
            let pop = subset.count_ones() as usize;
            if best.as_ref().is_some_and(|(b_cost, _)| pop >= *b_cost) {
                continue;
            }
            let subset_u32 = subset as u32;
            let hits_any_target = target_hit_masks
                .iter()
                .any(|req_masks| req_masks.iter().all(|&m| (subset_u32 & m) != 0));
            if hits_any_target {
                let mut witness = BTreeSet::new();
                for (i, cand) in candidates.iter().enumerate() {
                    if (subset_u32 & (1u32 << i)) != 0 {
                        witness.insert(cand.clone());
                    }
                }
                best = Some((pop, witness));
            }
        }

        Ok(best)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedRootAnalysis {
    pub nominal_disjoint: bool,
    pub closure_disjoint: bool,
    pub nominal_intersection: BTreeSet<String>,
    pub transitive_intersection: BTreeSet<String>,
    pub hidden_transitive_roots: BTreeSet<String>,
}

/// Proposal to enroll or replace a credential in [`TrustRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialEnrollment {
    pub key_id: String,
    pub role: AuthorityRole,
    pub permissions: BTreeSet<Permission>,
    pub public_key: HybridPublicKey,
    pub trust_root_id: String,
    pub valid_from_epoch: u64,
    pub valid_until_epoch: Option<u64>,
}

impl CredentialEnrollment {
    /// Canonical domain-separated payload signed by the authorizing [`AuthorityRole::TrustRootAuthority`].
    pub fn canonical_payload(&self, action: &str, target_old_key_id: Option<&str>) -> Vec<u8> {
        let mut enc = CanonicalEncoder::new(DOMAIN_GOVERNANCE_ACTION_V1);
        enc.push_str(action);
        enc.push_str(&self.key_id);
        enc.push_str(&format!("{:?}", self.role));
        enc.push_u64(self.permissions.len() as u64);
        for perm in &self.permissions {
            enc.push_str(&format!("{perm:?}"));
        }
        enc.push_bytes(&self.public_key.ed25519_public_key);
        enc.push_bytes(&self.public_key.mldsa65_public_key);
        enc.push_str(&self.trust_root_id);
        enc.push_u64(self.valid_from_epoch);
        enc.push_u64(self.valid_until_epoch.unwrap_or(u64::MAX));
        enc.push_str(target_old_key_id.unwrap_or(""));
        enc.finish()
    }
}

/// Canonical payload for epoch advancement signed by a [`AuthorityRole::TrustRootAuthority`].
pub fn canonical_epoch_advance_payload(from_epoch: u64, to_epoch: u64) -> Vec<u8> {
    let mut enc = CanonicalEncoder::new(DOMAIN_GOVERNANCE_ACTION_V1);
    enc.push_str("advance_epoch");
    enc.push_u64(from_epoch);
    enc.push_u64(to_epoch);
    enc.finish()
}

/// Canonical payload for revoking an existing credential signed by a [`AuthorityRole::TrustRootAuthority`].
pub fn canonical_revoke_credential_payload(target_key_id: &str, epoch: u64) -> Vec<u8> {
    let mut enc = CanonicalEncoder::new(DOMAIN_GOVERNANCE_ACTION_V1);
    enc.push_str("revoke_credential");
    enc.push_str(target_key_id);
    enc.push_u64(epoch);
    enc.finish()
}

/// Byzantine honest-intersection quorum parameters (`3c + 2f < n`, `q* = n - c - f`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByzantineQuorumParams {
    /// Total independent authority nodes in the committee.
    pub n: usize,
    /// Maximum tolerated Byzantine (compromised/equivocating) nodes.
    pub c: usize,
    /// Maximum tolerated benign unavailable (crash/offline) nodes.
    pub f: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuorumGovernanceResult {
    pub n: usize,
    pub c: usize,
    pub f: usize,
    /// Constructive quorum threshold `q* = n - c - f`.
    pub q_star: usize,
    /// Guaranteed minimum honest overlap between any two quorums (`2q* - n - c = n - 3c - 2f > 0`).
    pub guaranteed_honest_intersection_margin: usize,
    /// Explicit mathematical assumptions under which this quorum eligibility applies.
    pub assumptions: QuorumAssumptions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuorumAssumptions {
    pub static_committee_within_epoch: bool,
    pub requires_closure_disjoint_member_roots: bool,
    pub is_byzantine_consensus_protocol: bool,
    pub summary: String,
}

/// Evaluate Byzantine honest-intersection quorum eligibility:
///
/// Requires strictly **`3c + 2f < n`** and returns constructive threshold **`q* = n - c - f`**.
///
/// # Mathematical Basis & Explicit Scope Limitation
/// From `3c + 2f < n`, any two quorums of size `q* = n - c - f` intersect in at least
/// `2q* - n = n - 2c - 2f > c` nodes, leaving strictly more than `0` honest nodes in their
/// intersection (`2q* - n - c = n - 3c - 2f >= 1`), while remaining reachable when `f` benign
/// and `c` adversarial nodes withhold signatures (`q* = n - c - f`).
///
/// **Explicit Non-Claim:** This arithmetic qualification does NOT by itself implement a full
/// distributed Byzantine consensus protocol (e.g., BFT view change, network ordering, or liveness).
pub fn evaluate_byzantine_quorum(
    params: ByzantineQuorumParams,
) -> Result<QuorumGovernanceResult, GovernanceError> {
    let lhs = params
        .c
        .saturating_mul(3)
        .saturating_add(params.f.saturating_mul(2));

    if params.n == 0 || lhs >= params.n {
        return Err(GovernanceError::InfeasibleByzantineQuorum {
            n: params.n,
            c: params.c,
            f: params.f,
            lhs,
        });
    }

    let q_star = params.n - params.c - params.f;
    let margin = params.n - lhs;

    Ok(QuorumGovernanceResult {
        n: params.n,
        c: params.c,
        f: params.f,
        q_star,
        guaranteed_honest_intersection_margin: margin,
        assumptions: QuorumAssumptions {
            static_committee_within_epoch: true,
            requires_closure_disjoint_member_roots: true,
            is_byzantine_consensus_protocol: false,
            summary: "Applies to single-epoch static committees with closure-disjoint trust roots under <=c Byzantine and <=f crash faults; quorum arithmetic alone is not a consensus protocol.".to_string(),
        },
    })
}

/// Evaluate quorum feasibility while accounting for transitive shared trust roots.
///
/// If `c` compromised initiating roots in `DependencyGraph` transitively reach `effective_c > c`
/// committee members, the effective Byzantine count `effective_c` is checked against `3*effective_c + 2f < n`.
pub fn evaluate_quorum_with_dependencies(
    params: ByzantineQuorumParams,
    member_roots: &[(&str, &str)],
    compromised_roots: &[&str],
    graph: &DependencyGraph,
) -> Result<QuorumGovernanceResult, GovernanceError> {
    if member_roots.len() != params.n {
        return Err(GovernanceError::InvalidConfiguration(format!(
            "member_roots length ({}) must equal committee size n ({})",
            member_roots.len(),
            params.n
        )));
    }
    let mut seen_members = HashSet::with_capacity(member_roots.len());
    for &(member_id, _) in member_roots {
        if member_id.is_empty() || !seen_members.insert(member_id) {
            return Err(GovernanceError::InvalidConfiguration(format!(
                "duplicate or empty committee member_id '{member_id}'"
            )));
        }
    }

    let _base = evaluate_byzantine_quorum(params)?;
    let compromised_set: HashSet<&str> = compromised_roots.iter().copied().collect();

    let mut effective_c = 0usize;
    for &(_member_id, root_id) in member_roots {
        let closure = graph.transitive_closure(&[root_id]);
        if closure.iter().any(|r| compromised_set.contains(r.as_str())) {
            effective_c += 1;
        }
    }

    let effective_c_bound = effective_c.max(params.c);
    let eff_lhs = effective_c_bound
        .saturating_mul(3)
        .saturating_add(params.f.saturating_mul(2));
    if eff_lhs >= params.n {
        return Err(GovernanceError::SharedRootQuorumCollapse {
            n: params.n,
            effective_c: effective_c_bound,
            f: params.f,
        });
    }

    let q_star = params.n - effective_c_bound - params.f;
    let margin = params.n - eff_lhs;

    Ok(QuorumGovernanceResult {
        n: params.n,
        c: effective_c_bound,
        f: params.f,
        q_star,
        guaranteed_honest_intersection_margin: margin,
        assumptions: QuorumAssumptions {
            static_committee_within_epoch: true,
            requires_closure_disjoint_member_roots: true,
            is_byzantine_consensus_protocol: false,
            summary: "Applies to single-epoch static committees with closure-disjoint trust roots under <=c_eff Byzantine and <=f crash faults; quorum arithmetic alone is not a consensus protocol.".to_string(),
        },
    })
}

/// Policy version record used to detect stale or conflicting policy synchronizations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyVersionState {
    pub policy_id: String,
    pub version: u64,
    pub content_hash: String,
    pub epoch: u64,
}

/// Serializable, restart-safe snapshot of [`TrustRegistry`] state (public keys only;
/// private keys are never stored in governance snapshots).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustRegistrySnapshot {
    pub current_epoch: u64,
    pub checkpoint_seq: u64,
    pub credentials: Vec<CredentialRecord>,
    pub dependency_graph: DependencyGraph,
    pub replay_entries: Vec<(u64, String, String)>,
    pub policy_versions: Vec<PolicyVersionState>,
}

/// Stateful, epoch-aware structural trust registry.
#[derive(Debug, Clone)]
pub struct TrustRegistry {
    current_epoch: u64,
    checkpoint_seq: u64,
    credentials: HashMap<String, CredentialRecord>,
    dependency_graph: DependencyGraph,
    replay_guard: ReplayGuard,
    policy_versions: HashMap<String, PolicyVersionState>,
}

impl TrustRegistry {
    /// Bootstrap a new `TrustRegistry` with an explicitly trusted genesis root credential
    /// at `initial_epoch`.
    pub fn new(
        initial_epoch: u64,
        genesis_key_id: impl Into<String>,
        genesis_public_key: HybridPublicKey,
        genesis_trust_root_id: impl Into<String>,
    ) -> Result<Self, GovernanceError> {
        if initial_epoch == 0 {
            return Err(GovernanceError::InvalidConfiguration(
                "initial_epoch must be >= 1".into(),
            ));
        }
        genesis_public_key.validate()?;
        let key_id = genesis_key_id.into();
        let trust_root_id = genesis_trust_root_id.into();
        if key_id.is_empty() || trust_root_id.is_empty() {
            return Err(GovernanceError::InvalidConfiguration(
                "genesis_key_id and genesis_trust_root_id must be non-empty".into(),
            ));
        }
        let role = AuthorityRole::TrustRootAuthority;
        let permissions = max_permissions_for_role(role);

        let mut credentials = HashMap::new();
        credentials.insert(
            key_id.clone(),
            CredentialRecord {
                key_id,
                role,
                permissions,
                algorithm: CryptoAlgorithmId::HybridEd25519MlDsa65,
                public_key: genesis_public_key,
                trust_root_id,
                valid_from_epoch: initial_epoch,
                valid_until_epoch: None,
                revoked: false,
                replaced_by: None,
            },
        );

        Ok(Self {
            current_epoch: initial_epoch,
            checkpoint_seq: 0,
            credentials,
            dependency_graph: DependencyGraph::new(),
            replay_guard: ReplayGuard::new(),
            policy_versions: HashMap::new(),
        })
    }

    pub fn current_epoch(&self) -> u64 {
        self.current_epoch
    }

    pub fn checkpoint_seq(&self) -> u64 {
        self.checkpoint_seq
    }

    pub fn credentials(&self) -> &HashMap<String, CredentialRecord> {
        &self.credentials
    }

    pub fn policy_versions(&self) -> &HashMap<String, PolicyVersionState> {
        &self.policy_versions
    }

    pub fn is_credential_active_in_epoch(&self, key_id: &str, epoch: u64) -> bool {
        if epoch != self.current_epoch {
            return false;
        }
        let Some(cred) = self.credentials.get(key_id) else {
            return false;
        };
        !cred.revoked
            && epoch >= cred.valid_from_epoch
            && cred.valid_until_epoch.is_none_or(|until| epoch <= until)
    }

    pub fn to_snapshot(&self) -> TrustRegistrySnapshot {
        let mut credentials: Vec<_> = self.credentials.values().cloned().collect();
        credentials.sort_by(|a, b| a.key_id.cmp(&b.key_id));
        let mut policy_versions: Vec<_> = self.policy_versions.values().cloned().collect();
        policy_versions.sort_by(|a, b| a.policy_id.cmp(&b.policy_id));
        TrustRegistrySnapshot {
            current_epoch: self.current_epoch,
            checkpoint_seq: self.checkpoint_seq,
            credentials,
            dependency_graph: self.dependency_graph.clone(),
            replay_entries: self.replay_guard.entries(),
            policy_versions,
        }
    }

    pub fn from_snapshot(snapshot: TrustRegistrySnapshot) -> Result<Self, GovernanceError> {
        let mut credentials = HashMap::new();
        for cred in snapshot.credentials {
            cred.public_key.validate()?;
            credentials.insert(cred.key_id.clone(), cred);
        }
        let mut policy_versions = HashMap::new();
        for pv in snapshot.policy_versions {
            policy_versions.insert(pv.policy_id.clone(), pv);
        }
        Ok(Self {
            current_epoch: snapshot.current_epoch,
            checkpoint_seq: snapshot.checkpoint_seq,
            credentials,
            dependency_graph: snapshot.dependency_graph,
            replay_guard: ReplayGuard::from_entries(snapshot.replay_entries),
            policy_versions,
        })
    }

    pub fn dependency_graph(&self) -> &DependencyGraph {
        &self.dependency_graph
    }

    pub fn dependency_graph_mut(&mut self) -> &mut DependencyGraph {
        &mut self.dependency_graph
    }

    pub fn get_credential(&self, key_id: &str) -> Option<&CredentialRecord> {
        self.credentials.get(key_id)
    }

    /// Verify a protected authorization bundle against a registered credential,
    /// enforcing active status, epoch bounds, scoped permission, replay guard,
    /// and conjunctive Ed25519 + ML-DSA-65 verification.
    pub fn verify_authorized_action(
        &mut self,
        bundle: &HybridSignatureBundle,
        canonical_payload: &[u8],
        required_permission: Permission,
        now_epoch_secs: u64,
    ) -> Result<&CredentialRecord, GovernanceError> {
        let key_id = &bundle.signer_key_id;
        let cred = self
            .credentials
            .get(key_id)
            .ok_or_else(|| GovernanceError::UnknownCredential(key_id.clone()))?
            .clone();

        if cred.revoked {
            return Err(GovernanceError::CredentialRevoked(key_id.clone()));
        }

        if self.current_epoch < cred.valid_from_epoch
            || cred
                .valid_until_epoch
                .is_some_and(|until| self.current_epoch > until)
        {
            return Err(GovernanceError::CredentialNotValidInEpoch {
                key_id: key_id.clone(),
                epoch: self.current_epoch,
                valid_from: cred.valid_from_epoch,
                valid_until: cred.valid_until_epoch,
            });
        }

        if !cred.permissions.contains(&required_permission) {
            return Err(GovernanceError::MissingPermission {
                key_id: key_id.clone(),
                role: cred.role,
                required: required_permission,
            });
        }

        verify_protected_signature(
            SecurityProfile::ProtectedHybridPq,
            &cred.public_key,
            bundle,
            canonical_payload,
            self.current_epoch,
            now_epoch_secs,
        )?;

        self.replay_guard
            .check_and_record(bundle.epoch, &bundle.signer_key_id, &bundle.nonce)?;

        Ok(self
            .credentials
            .get(key_id)
            .expect("credential presence verified above"))
    }

    /// Check whether `(epoch, signer_key_id, nonce)` was already recorded in the replay guard.
    pub fn has_seen_replay(&self, epoch: u64, signer_key_id: &str, nonce: &str) -> bool {
        self.replay_guard
            .entries()
            .iter()
            .any(|(e, k, n)| *e == epoch && k == signer_key_id && n == nonce)
    }

    /// Record a previously verified replay-guard tuple into in-memory state (e.g., after DB commit).
    pub fn record_replay_nonce(
        &mut self,
        epoch: u64,
        signer_key_id: &str,
        nonce: &str,
    ) -> Result<(), GovernanceError> {
        self.replay_guard
            .check_and_record(epoch, signer_key_id, nonce)?;
        Ok(())
    }

    /// Verify a protected authorization bundle in read-only mode (without mutating replay state).
    pub fn verify_authorized_action_stateless(
        &self,
        bundle: &HybridSignatureBundle,
        canonical_payload: &[u8],
        required_permission: Permission,
        now_epoch_secs: u64,
    ) -> Result<&CredentialRecord, GovernanceError> {
        let key_id = &bundle.signer_key_id;
        let cred = self
            .credentials
            .get(key_id)
            .ok_or_else(|| GovernanceError::UnknownCredential(key_id.clone()))?;

        if cred.revoked {
            return Err(GovernanceError::CredentialRevoked(key_id.clone()));
        }

        if self.current_epoch < cred.valid_from_epoch
            || cred
                .valid_until_epoch
                .is_some_and(|until| self.current_epoch > until)
        {
            return Err(GovernanceError::CredentialNotValidInEpoch {
                key_id: key_id.clone(),
                epoch: self.current_epoch,
                valid_from: cred.valid_from_epoch,
                valid_until: cred.valid_until_epoch,
            });
        }

        if !cred.permissions.contains(&required_permission) {
            return Err(GovernanceError::MissingPermission {
                key_id: key_id.clone(),
                role: cred.role,
                required: required_permission,
            });
        }

        verify_protected_signature(
            SecurityProfile::ProtectedHybridPq,
            &cred.public_key,
            bundle,
            canonical_payload,
            self.current_epoch,
            now_epoch_secs,
        )?;

        Ok(cred)
    }

    /// Admit a new credential under independent `TrustRootAuthority` authorization.
    ///
    /// Rejects:
    /// - Self-signed admission (`governance_auth.signer_key_id == proposal.key_id`)
    /// - Missing `AdmitTrustRoot` permission (e.g., `PeerSyncNode` or `PolicyAdministrator`)
    /// - Authority expansion beyond `max_permissions_for_role(proposal.role)`
    /// - Invalid or classical-only key material
    pub fn admit_credential(
        &mut self,
        proposal: CredentialEnrollment,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<(), GovernanceError> {
        if proposal.key_id.is_empty() || proposal.trust_root_id.is_empty() {
            return Err(GovernanceError::InvalidConfiguration(
                "credential key_id and trust_root_id must be non-empty".into(),
            ));
        }
        if proposal
            .valid_until_epoch
            .is_some_and(|until| until < proposal.valid_from_epoch)
        {
            return Err(GovernanceError::InvalidConfiguration(
                "valid_until_epoch must be >= valid_from_epoch".into(),
            ));
        }
        if governance_auth.signer_key_id == proposal.key_id {
            return Err(GovernanceError::SelfAuthorizationRejected(proposal.key_id));
        }
        if self.credentials.contains_key(&proposal.key_id) {
            return Err(GovernanceError::DuplicateCredential(proposal.key_id));
        }

        validate_role_permissions(proposal.role, &proposal.permissions)?;
        proposal.public_key.validate()?;

        let payload = proposal.canonical_payload("admit_credential", None);
        self.verify_authorized_action(
            governance_auth,
            &payload,
            Permission::AdmitTrustRoot,
            now_epoch_secs,
        )?;

        self.credentials.insert(
            proposal.key_id.clone(),
            CredentialRecord {
                key_id: proposal.key_id,
                role: proposal.role,
                permissions: proposal.permissions,
                algorithm: CryptoAlgorithmId::HybridEd25519MlDsa65,
                public_key: proposal.public_key,
                trust_root_id: proposal.trust_root_id,
                valid_from_epoch: proposal.valid_from_epoch,
                valid_until_epoch: proposal.valid_until_epoch,
                revoked: false,
                replaced_by: None,
            },
        );
        self.checkpoint_seq += 1;

        Ok(())
    }

    /// Revoke an existing credential under `TrustRootAuthority` (`RevokeCredential`) governance.
    pub fn revoke_credential(
        &mut self,
        target_key_id: &str,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<(), GovernanceError> {
        let Some(existing) = self.credentials.get(target_key_id) else {
            return Err(GovernanceError::UnknownCredential(
                target_key_id.to_string(),
            ));
        };
        if existing.revoked {
            return Err(GovernanceError::CredentialRevoked(
                target_key_id.to_string(),
            ));
        }
        let payload = canonical_revoke_credential_payload(target_key_id, self.current_epoch);
        self.verify_authorized_action(
            governance_auth,
            &payload,
            Permission::RevokeCredential,
            now_epoch_secs,
        )?;
        if let Some(cred) = self.credentials.get_mut(target_key_id) {
            cred.revoked = true;
        }
        self.checkpoint_seq += 1;
        Ok(())
    }

    /// Selective credential replacement preserving non-replaced roots and credentials.
    ///
    /// Must be authorized by an already-trusted `TrustRootAuthority` with `ReplaceCredential`,
    /// never by the newly introduced credential itself.
    pub fn replace_credential(
        &mut self,
        old_key_id: &str,
        new_proposal: CredentialEnrollment,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<(), GovernanceError> {
        if new_proposal.key_id.is_empty() || new_proposal.trust_root_id.is_empty() {
            return Err(GovernanceError::InvalidConfiguration(
                "replacement credential key_id and trust_root_id must be non-empty".into(),
            ));
        }
        if new_proposal
            .valid_until_epoch
            .is_some_and(|until| until < new_proposal.valid_from_epoch)
        {
            return Err(GovernanceError::InvalidConfiguration(
                "valid_until_epoch must be >= valid_from_epoch".into(),
            ));
        }
        if governance_auth.signer_key_id == new_proposal.key_id {
            return Err(GovernanceError::SelfAuthorizationRejected(
                new_proposal.key_id,
            ));
        }
        let Some(old_cred) = self.credentials.get(old_key_id) else {
            return Err(GovernanceError::UnknownCredential(old_key_id.to_string()));
        };
        if old_cred.replaced_by.is_some() {
            return Err(GovernanceError::InvalidConfiguration(format!(
                "credential '{old_key_id}' has already been replaced"
            )));
        }
        if self.credentials.contains_key(&new_proposal.key_id) {
            return Err(GovernanceError::DuplicateCredential(new_proposal.key_id));
        }

        validate_role_permissions(new_proposal.role, &new_proposal.permissions)?;
        new_proposal.public_key.validate()?;

        let payload = new_proposal.canonical_payload("replace_credential", Some(old_key_id));
        self.verify_authorized_action(
            governance_auth,
            &payload,
            Permission::ReplaceCredential,
            now_epoch_secs,
        )?;

        if let Some(old) = self.credentials.get_mut(old_key_id) {
            old.revoked = true;
            old.replaced_by = Some(new_proposal.key_id.clone());
        }

        self.credentials.insert(
            new_proposal.key_id.clone(),
            CredentialRecord {
                key_id: new_proposal.key_id,
                role: new_proposal.role,
                permissions: new_proposal.permissions,
                algorithm: CryptoAlgorithmId::HybridEd25519MlDsa65,
                public_key: new_proposal.public_key,
                trust_root_id: new_proposal.trust_root_id,
                valid_from_epoch: new_proposal.valid_from_epoch,
                valid_until_epoch: new_proposal.valid_until_epoch,
                revoked: false,
                replaced_by: None,
            },
        );
        self.checkpoint_seq += 1;

        Ok(())
    }

    /// Advance the authorization epoch strictly monotonically under `AdvanceEpoch` governance.
    pub fn advance_epoch(
        &mut self,
        new_epoch: u64,
        governance_auth: &HybridSignatureBundle,
        now_epoch_secs: u64,
    ) -> Result<(), GovernanceError> {
        if new_epoch <= self.current_epoch {
            return Err(GovernanceError::NonMonotonicEpoch {
                current: self.current_epoch,
                requested: new_epoch,
            });
        }

        let payload = canonical_epoch_advance_payload(self.current_epoch, new_epoch);
        self.verify_authorized_action(
            governance_auth,
            &payload,
            Permission::AdvanceEpoch,
            now_epoch_secs,
        )?;

        self.current_epoch = new_epoch;
        self.checkpoint_seq += 1;
        Ok(())
    }

    /// Reconcile a policy version update against explicit monotonic/conflict rules:
    /// - Same version + same content hash -> idempotent no-op (`Ok(false)`).
    /// - Same version + different content hash -> `ConflictingPolicyVersion` error.
    /// - Lower version -> `StalePolicyVersion` error.
    /// - Higher version -> accepted and recorded (`Ok(true)`).
    pub fn reconcile_policy_version(
        &mut self,
        policy_id: &str,
        version: u64,
        content_hash: &str,
        epoch: u64,
    ) -> Result<bool, GovernanceError> {
        if let Some(existing) = self.policy_versions.get(policy_id) {
            if version < existing.version {
                return Err(GovernanceError::StalePolicyVersion {
                    policy_id: policy_id.to_string(),
                    incoming: version,
                    local: existing.version,
                });
            }
            if version == existing.version {
                if existing.content_hash != content_hash {
                    return Err(GovernanceError::ConflictingPolicyVersion {
                        policy_id: policy_id.to_string(),
                        version,
                    });
                }
                return Ok(false);
            }
        }

        self.policy_versions.insert(
            policy_id.to_string(),
            PolicyVersionState {
                policy_id: policy_id.to_string(),
                version,
                content_hash: content_hash.to_string(),
                epoch,
            },
        );
        self.checkpoint_seq += 1;
        Ok(true)
    }
}

/// Authenticated local persistence envelope for [`TrustRegistrySnapshot`] (Phase 4B Gate F7).
///
/// Signed by a `TrustRootAuthority` key so corrupted or forged local state files are
/// rejected, and checked against a monotonic `(current_epoch, checkpoint_seq)` high-water
/// mark on load to prevent rollback to older snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticatedGovernanceSnapshot {
    pub snapshot: TrustRegistrySnapshot,
    pub snapshot_sha3_256: [u8; 32],
    pub authority_signature: HybridSignatureBundle,
}

impl AuthenticatedGovernanceSnapshot {
    pub fn canonical_payload(snapshot: &TrustRegistrySnapshot) -> [u8; 32] {
        let bytes = serde_json::to_vec(snapshot).expect("snapshot serialization must succeed");
        crate::task_commitment::sha3_256_bytes(&bytes)
    }

    pub fn seal(
        registry: &TrustRegistry,
        authority_key_id: impl Into<String>,
        nonce: impl Into<String>,
        expires_at: u64,
        authority_kp: &crate::hybrid_auth::HybridKeyPair,
    ) -> Result<Self, GovernanceError> {
        let snapshot = registry.to_snapshot();
        let snapshot_sha3_256 = Self::canonical_payload(&snapshot);
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-GOV-SNAPSHOT-V1");
        enc.push_u64(snapshot.current_epoch);
        enc.push_u64(snapshot.checkpoint_seq);
        enc.push_bytes(&snapshot_sha3_256);
        let payload = enc.finish();
        let authority_signature = authority_kp.sign_protected(
            authority_key_id,
            snapshot.current_epoch,
            nonce,
            expires_at,
            &payload,
        )?;
        Ok(Self {
            snapshot,
            snapshot_sha3_256,
            authority_signature,
        })
    }

    /// Verify integrity, hybrid PQ authority signature, and monotonic `(epoch, checkpoint_seq)`
    /// against `min_epoch` and `min_checkpoint_seq` before restoring [`TrustRegistry`].
    pub fn verify_and_restore(
        &self,
        min_epoch: u64,
        min_checkpoint_seq: u64,
        now_epoch_secs: u64,
    ) -> Result<TrustRegistry, GovernanceError> {
        if self.snapshot.current_epoch < min_epoch
            || (self.snapshot.current_epoch == min_epoch
                && self.snapshot.checkpoint_seq < min_checkpoint_seq)
        {
            return Err(GovernanceError::NonMonotonicEpoch {
                current: min_epoch,
                requested: self.snapshot.current_epoch,
            });
        }

        let computed = Self::canonical_payload(&self.snapshot);
        if computed != self.snapshot_sha3_256 {
            return Err(GovernanceError::Crypto(
                HybridAuthError::InvalidClassicalSignature,
            ));
        }

        let registry = TrustRegistry::from_snapshot(self.snapshot.clone())?;
        let mut enc = CanonicalEncoder::new(b"AMBIENT-VCP-V4-GOV-SNAPSHOT-V1");
        enc.push_u64(self.snapshot.current_epoch);
        enc.push_u64(self.snapshot.checkpoint_seq);
        enc.push_bytes(&self.snapshot_sha3_256);
        let payload = enc.finish();

        registry.verify_authorized_action_stateless(
            &self.authority_signature,
            &payload,
            Permission::AdmitTrustRoot,
            now_epoch_secs,
        )?;

        Ok(registry)
    }
}

fn validate_role_permissions(
    role: AuthorityRole,
    permissions: &BTreeSet<Permission>,
) -> Result<(), GovernanceError> {
    let allowed = max_permissions_for_role(role);
    for &perm in permissions {
        if !allowed.contains(&perm) {
            return Err(GovernanceError::AuthorityExpansionRejected {
                role,
                permission: perm,
            });
        }
    }
    Ok(())
}
