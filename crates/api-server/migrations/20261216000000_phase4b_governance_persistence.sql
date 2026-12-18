-- Phase 4B Gate F3 & F7: Persistent governance state, authorized task contexts,
-- public verification keys, replay guard, and authenticated worker execution receipts.
-- NOTE: Private signing keys MUST NEVER be stored in PostgreSQL tables.

CREATE TABLE IF NOT EXISTS governance_state (
    singleton_id SMALLINT PRIMARY KEY DEFAULT 1 CHECK (singleton_id = 1),
    current_epoch BIGINT NOT NULL CHECK (current_epoch >= 1),
    checkpoint_seq BIGINT NOT NULL DEFAULT 0 CHECK (checkpoint_seq >= 0),
    min_epoch_hwm BIGINT NOT NULL DEFAULT 1 CHECK (min_epoch_hwm >= 1),
    dependency_graph_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

INSERT INTO governance_state (singleton_id, current_epoch, checkpoint_seq, min_epoch_hwm)
VALUES (1, 1, 0, 1)
ON CONFLICT (singleton_id) DO NOTHING;

CREATE TABLE IF NOT EXISTS governance_credentials (
    key_id TEXT PRIMARY KEY,
    role TEXT NOT NULL,
    permissions_json JSONB NOT NULL,
    algorithm TEXT NOT NULL,
    ed25519_public_key BYTEA NOT NULL,
    mldsa65_public_key BYTEA,
    trust_root_id TEXT NOT NULL,
    valid_from_epoch BIGINT NOT NULL CHECK (valid_from_epoch >= 1),
    valid_until_epoch BIGINT,
    revoked BOOLEAN NOT NULL DEFAULT FALSE,
    revoked_in_epoch BIGINT,
    replaced_by_key_id TEXT,
    admitted_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS governance_policy_versions (
    policy_id TEXT PRIMARY KEY,
    policy_version BIGINT NOT NULL CHECK (policy_version >= 1),
    policy_digest TEXT NOT NULL,
    authorization_epoch BIGINT NOT NULL CHECK (authorization_epoch >= 1),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS governance_replay_guard (
    authorization_epoch BIGINT NOT NULL CHECK (authorization_epoch >= 1),
    signer_key_id TEXT NOT NULL,
    nonce TEXT NOT NULL,
    expires_at BIGINT NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (authorization_epoch, signer_key_id, nonce)
);

CREATE TABLE IF NOT EXISTS trusted_verifier_keys (
    circuit_id TEXT NOT NULL,
    vk_fingerprint TEXT NOT NULL,
    proof_system TEXT NOT NULL,
    verification_key_bytes BYTEA NOT NULL,
    active BOOLEAN NOT NULL DEFAULT TRUE,
    registered_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (circuit_id, vk_fingerprint)
);

CREATE TABLE IF NOT EXISTS authorized_task_contexts (
    task_id UUID PRIMARY KEY REFERENCES tasks(task_id) ON DELETE CASCADE,
    security_profile TEXT NOT NULL CHECK (security_profile IN ('legacy_classical', 'protected_hybrid_pq')),
    authorization_epoch BIGINT NOT NULL CHECK (authorization_epoch >= 1),
    circuit_id TEXT NOT NULL,
    proof_system TEXT NOT NULL,
    verification_key_fingerprint TEXT NOT NULL,
    workload_digest BYTEA NOT NULL,
    input_digest BYTEA NOT NULL,
    execution_policy TEXT NOT NULL,
    context_digest BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS worker_execution_receipts (
    receipt_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    task_id UUID NOT NULL REFERENCES tasks(task_id) ON DELETE CASCADE,
    node_id TEXT NOT NULL,
    signer_key_id TEXT NOT NULL,
    authorization_epoch BIGINT NOT NULL CHECK (authorization_epoch >= 1),
    input_digest BYTEA NOT NULL,
    result_digest BYTEA NOT NULL,
    receipt_digest BYTEA NOT NULL,
    receipt_json JSONB NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (task_id, node_id, signer_key_id)
);

CREATE INDEX IF NOT EXISTS idx_authorized_task_contexts_epoch
    ON authorized_task_contexts (authorization_epoch);
CREATE INDEX IF NOT EXISTS idx_worker_execution_receipts_task
    ON worker_execution_receipts (task_id);
