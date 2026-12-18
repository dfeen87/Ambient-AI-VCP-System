#!/usr/bin/env bash
# End-to-end Protected Deployment & CLI Qualification Script (Phase 4C.1)
# Exercises actual compiled binaries (or container via RUNNER_MODE=docker) with
# AMBIENT_PROTECTED_MODE=true against live PostgreSQL and CLI gateway/proxy paths.
set -euo pipefail

RUNNER_MODE="${RUNNER_MODE:-local}"
PORT="${PORT:-10000}"
PG_URL="${DATABASE_URL:?DATABASE_URL must be set}"
FIXTURE_ENV=(
  "PORT=${PORT}"
  "DATABASE_URL=${PG_URL}"
  "JWT_SECRET=ci-smoke-jwt-secret-0123456789abcdef0123456789"
  "REFRESH_TOKEN_PEPPER=ci-smoke-refresh-pepper-0123456789abcdef"
  "API_KEY_PEPPER=ci-smoke-api-key-pepper-0123456789abcdef"
  "CONNECT_SESSION_TOKEN_PEPPER=ci-smoke-connect-pepper-0123456789abcdef"
  "CORS_ALLOWED_ORIGINS=https://qual.ambient.local"
)

if [ -n "${DOCKER_IMAGE:-}" ] && [ "${RUNNER_MODE}" = "docker" ]; then
  docker_env_args() {
    DOCKER_ARGS=()
    for kv in "$@"; do
      DOCKER_ARGS+=("-e" "${kv}")
    done
  }
  start_api_oneshot() {
    docker_env_args "$@"
    docker run --rm --network host "${DOCKER_ARGS[@]}" "${DOCKER_IMAGE}"
  }
  start_api_bg() {
    docker rm -f ambient-vcp-smoke >/dev/null 2>&1 || true
    docker_env_args "$@"
    docker run -d --name ambient-vcp-smoke --network host "${DOCKER_ARGS[@]}" "${DOCKER_IMAGE}" >/dev/null
  }
  stop_api_bg() {
    docker rm -f ambient-vcp-smoke >/dev/null 2>&1 || true
  }
  restart_api_bg() {
    docker restart ambient-vcp-smoke >/dev/null
  }
  dump_api_logs() {
    docker logs ambient-vcp-smoke || true
  }
else
  API_BIN="${API_BIN:-./target/debug/api-server}"
  API_PID_FILE="$(mktemp /tmp/api_qual_pid.XXXXXX)"
  API_LOG_FILE="$(mktemp /tmp/api_qual_log.XXXXXX)"
  start_api_oneshot() {
    env "$@" "${API_BIN}"
  }
  start_api_bg() {
    env "$@" "${API_BIN}" >"${API_LOG_FILE}" 2>&1 &
    echo $! >"${API_PID_FILE}"
  }
  stop_api_bg() {
    if [ -s "${API_PID_FILE}" ]; then
      kill "$(cat "${API_PID_FILE}")" >/dev/null 2>&1 || true
      wait "$(cat "${API_PID_FILE}")" >/dev/null 2>&1 || true
      : >"${API_PID_FILE}"
    fi
  }
  restart_api_bg() {
    stop_api_bg
    env "$@" "${API_BIN}" >>"${API_LOG_FILE}" 2>&1 &
    echo $! >"${API_PID_FILE}"
  }
  dump_api_logs() {
    cat "${API_LOG_FILE}" 2>/dev/null || true
  }
fi

CLI_PID=""
cleanup() {
  stop_api_bg || true
  if [ -n "${CLI_PID}" ]; then
    kill "${CLI_PID}" >/dev/null 2>&1 || true
    wait "${CLI_PID}" >/dev/null 2>&1 || true
  fi
  rm -rf /tmp/cli_qual_gov /tmp/cli_qual_corrupt
  if [ -n "${API_PID_FILE:-}" ]; then
    rm -f "${API_PID_FILE}" "${API_LOG_FILE:-}"
  fi
}
trap cleanup EXIT

run_psql() {
  psql "${PG_URL}" -v ON_ERROR_STOP=1 -c "$1"
}

wait_healthy() {
  for i in $(seq 1 30); do
    if curl -sSf "http://127.0.0.1:${PORT}/api/v1/health" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  echo "API server failed to become healthy within 30s" >&2
  dump_api_logs
  return 1
}

echo "=== 1. Deployment profile check: ENVIRONMENT=production without AMBIENT_PROTECTED_MODE=true MUST fail closed ==="
if start_api_oneshot "${FIXTURE_ENV[@]}" "ENVIRONMENT=production" >/tmp/qual_err1.log 2>&1; then
  echo "ERROR: api-server started in production without AMBIENT_PROTECTED_MODE=true!" >&2
  exit 1
fi
echo "OK: production profile without AMBIENT_PROTECTED_MODE=true rejected."

echo "=== 2. Empty DB / absent governance check: AMBIENT_PROTECTED_MODE=true MUST fail closed ==="
if start_api_oneshot "${FIXTURE_ENV[@]}" "ENVIRONMENT=production" "AMBIENT_PROTECTED_MODE=true" >/tmp/qual_err2.log 2>&1; then
  echo "ERROR: api-server started in protected mode with absent governance state!" >&2
  exit 1
fi
echo "OK: absent governance state rejected."

echo "=== 3. Seed deterministic non-production governance & trusted VK ==="
FIXTURE_JSON=$(env "${FIXTURE_ENV[@]}" cargo run --locked -p api-server --example protected_qual_harness -- seed-db)
JWT=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['jwt'])" "${FIXTURE_JSON}")
VK_FP=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['vk_fingerprint'])" "${FIXTURE_JSON}")
CIRCUIT_ID=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['circuit_id'])" "${FIXTURE_JSON}")

echo "=== 4. Missing trusted verification key MUST fail protected startup ==="
run_psql "DELETE FROM trusted_verifier_keys;" >/dev/null
if start_api_oneshot "${FIXTURE_ENV[@]}" "ENVIRONMENT=production" "AMBIENT_PROTECTED_MODE=true" >/tmp/qual_err3.log 2>&1; then
  echo "ERROR: api-server started in protected mode without trusted verification keys!" >&2
  exit 1
fi
echo "OK: missing trusted verification keys rejected."

echo "=== 5. Corrupted persisted governance state MUST fail protected startup ==="
FIXTURE_JSON=$(env "${FIXTURE_ENV[@]}" cargo run --locked -p api-server --example protected_qual_harness -- seed-db)
JWT=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['jwt'])" "${FIXTURE_JSON}")
VK_FP=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['vk_fingerprint'])" "${FIXTURE_JSON}")
CIRCUIT_ID=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['circuit_id'])" "${FIXTURE_JSON}")

run_psql "UPDATE governance_state SET dependency_graph_json = '{\"edges\":\"corrupt\"}'::jsonb WHERE singleton_id = 1;" >/dev/null
if start_api_oneshot "${FIXTURE_ENV[@]}" "ENVIRONMENT=production" "AMBIENT_PROTECTED_MODE=true" >/tmp/qual_err4.log 2>&1; then
  echo "ERROR: api-server started with corrupted governance_state JSON!" >&2
  exit 1
fi
echo "OK: corrupted persisted governance state rejected."

echo "=== 6. Re-seed valid fixtures & boot real protected api-server (AMBIENT_PROTECTED_MODE=true) ==="
FIXTURE_JSON=$(env "${FIXTURE_ENV[@]}" cargo run --locked -p api-server --example protected_qual_harness -- seed-db)
JWT=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['jwt'])" "${FIXTURE_JSON}")
VK_FP=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['vk_fingerprint'])" "${FIXTURE_JSON}")
CIRCUIT_ID=$(python3 -c "import json,sys; d=json.loads(sys.argv[1]); print(d['circuit_id'])" "${FIXTURE_JSON}")

BG_ENV=("${FIXTURE_ENV[@]}" "ENVIRONMENT=production" "AMBIENT_PROTECTED_MODE=true")
start_api_bg "${BG_ENV[@]}"
wait_healthy
echo "OK: protected api-server started cleanly."

BASE_URL="http://127.0.0.1:${PORT}/api/v1"

# 6a. Unauthenticated request rejected (401)
STATUS=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/tasks" -H "Content-Type: application/json" -d '{}')
[ "${STATUS}" = "401" ] || { echo "Expected 401 on unauthenticated POST /tasks, got ${STATUS}" >&2; exit 1; }

# 6b. Reject legacy authorization profile in protected mode
STATUS=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/tasks" \
  -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" \
  -d '{"task_type":"computation","inputs":{"x":1},"requirements":{"min_nodes":1,"max_execution_time_sec":120,"require_gpu":false,"require_proof":false},"security_profile":"legacy_classical"}')
[ "${STATUS}" -ge 400 ] && [ "${STATUS}" -lt 500 ] || { echo "Expected 4xx for legacy_classical in protected mode, got ${STATUS}" >&2; exit 1; }
echo "OK: legacy_classical rejected cleanly (HTTP ${STATUS})."

# 6c. Register node + submit valid protected task 1
NODE_STATUS=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/nodes" \
  -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" \
  -d '{"node_id":"node-qual-1","region":"us-east","node_type":"compute","capabilities":{"bandwidth_mbps":500.0,"cpu_cores":8,"memory_gb":16.0,"gpu_available":false}}')
[ "${NODE_STATUS}" = "200" ] || [ "${NODE_STATUS}" = "201" ] || { echo "Failed registering node: ${NODE_STATUS}" >&2; exit 1; }

T1_RESP=$(curl -sSf -X POST "${BASE_URL}/tasks" \
  -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" \
  -d "{\"task_type\":\"computation\",\"inputs\":{\"x\":7},\"requirements\":{\"min_nodes\":1,\"max_execution_time_sec\":120,\"require_gpu\":false,\"require_proof\":true},\"security_profile\":\"protected_hybrid_pq\",\"circuit_id\":\"${CIRCUIT_ID}\",\"verification_key_fingerprint\":\"${VK_FP}\"}")
T1_ID=$(python3 -c "import json,sys; print(json.loads(sys.argv[1])['task_id'])" "${T1_RESP}")

curl -sSf -X PUT "${BASE_URL}/nodes/node-qual-1/heartbeat" -H "Authorization: Bearer ${JWT}" >/dev/null

# 6d. Expired receipt rejected
EXPIRED_BODY=$(cargo run --locked -p api-server --example protected_qual_harness -- sign-result "${T1_ID}" "node-qual-1" '{"x":7}' '{"ans":49}' "nonce-qual-exp" 1 -60)
EXP_STATUS=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/tasks/${T1_ID}/result" \
  -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" -d "${EXPIRED_BODY}")
[ "${EXP_STATUS}" -ge 400 ] || { echo "Expected failure on expired receipt, got ${EXP_STATUS}" >&2; exit 1; }
echo "OK: expired execution receipt rejected (HTTP ${EXP_STATUS})."

# 6e. Accept valid protected task completion & verify Groth16 proof via /proofs/verify
VALID_BODY=$(cargo run --locked -p api-server --example protected_qual_harness -- sign-result "${T1_ID}" "node-qual-1" '{"x":7}' '{"ans":49}' "nonce-qual-1" 1 3600)
RES1_STATUS=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/tasks/${T1_ID}/result" \
  -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" -d "${VALID_BODY}")
[ "${RES1_STATUS}" = "200" ] || { echo "Expected 200 on valid protected submission, got ${RES1_STATUS}" >&2; exit 1; }
echo "OK: valid protected task accepted (HTTP 200)."

PROOF_REQ=$(python3 - "${T1_ID}" "${VALID_BODY}" <<'PYEOF'
import json, sys
task_id = sys.argv[1]
d = json.loads(sys.argv[2])
print(json.dumps({
    "task_id": task_id,
    "proof_data": d["proof_data"],
    "public_inputs": d["public_inputs"],
    "circuit_id": d["circuit_id"],
}))
PYEOF
)
PROOF_CHECK=$(curl -sSf -X POST "${BASE_URL}/proofs/verify" -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" -d "${PROOF_REQ}")
python3 -c "import json,sys; d=json.loads(sys.argv[1]); assert d['valid'] is True, d" "${PROOF_CHECK}"
echo "OK: /proofs/verify confirmed Groth16 proof valid against persisted context."

echo "=== 7. Restart application with persisted governance & verify cross-restart replay protection ==="
restart_api_bg "${BG_ENV[@]}"
wait_healthy

T2_RESP=$(curl -sSf -X POST "${BASE_URL}/tasks" \
  -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" \
  -d "{\"task_type\":\"computation\",\"inputs\":{\"x\":9},\"requirements\":{\"min_nodes\":1,\"max_execution_time_sec\":120,\"require_gpu\":false,\"require_proof\":true},\"security_profile\":\"protected_hybrid_pq\",\"circuit_id\":\"${CIRCUIT_ID}\",\"verification_key_fingerprint\":\"${VK_FP}\"}")
T2_ID=$(python3 -c "import json,sys; print(json.loads(sys.argv[1])['task_id'])" "${T2_RESP}")
curl -sSf -X PUT "${BASE_URL}/nodes/node-qual-1/heartbeat" -H "Authorization: Bearer ${JWT}" >/dev/null

REPLAY_BODY=$(cargo run --locked -p api-server --example protected_qual_harness -- sign-result "${T2_ID}" "node-qual-1" '{"x":9}' '{"ans":81}' "nonce-qual-1" 1 3600)
REPLAY_STATUS=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/tasks/${T2_ID}/result" \
  -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" -d "${REPLAY_BODY}")
[ "${REPLAY_STATUS}" -ge 400 ] || { echo "Expected replay rejection across restart, got ${REPLAY_STATUS}" >&2; exit 1; }
echo "OK: cross-restart replay nonce rejected (HTTP ${REPLAY_STATUS})."

echo "=== 8. Revoke worker-qual-1 & verify rejection even with fresh nonce ==="
env "${FIXTURE_ENV[@]}" cargo run --locked -p api-server --example protected_qual_harness -- revoke-worker worker-qual-1
REV_BODY=$(cargo run --locked -p api-server --example protected_qual_harness -- sign-result "${T2_ID}" "node-qual-1" '{"x":9}' '{"ans":81}' "nonce-qual-fresh-after-revoke" 1 3600)
REV_STATUS=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${BASE_URL}/tasks/${T2_ID}/result" \
  -H "Authorization: Bearer ${JWT}" -H "Content-Type: application/json" -d "${REV_BODY}")
[ "${REV_STATUS}" -ge 400 ] || { echo "Expected failure for revoked signer credential, got ${REV_STATUS}" >&2; exit 1; }
echo "OK: post-revocation submission rejected (HTTP ${REV_STATUS})."

echo "=== 9. Verify actual CLI protected gateway & proxy startup (ambient-vcp) ==="
CLI_BIN="${CLI_BIN:-./target/debug/ambient-vcp}"
if env ENVIRONMENT=production "${CLI_BIN}" gateway --listen 127.0.0.1:17001 --sessions-file /tmp/none.json >/tmp/cli_err1.log 2>&1; then
  echo "ERROR: ambient-vcp allowed legacy gateway startup under ENVIRONMENT=production!" >&2
  exit 1
fi
if "${CLI_BIN}" gateway --protected --governance-dir /tmp/nonexistent-gov-dir-qual >/tmp/cli_err2.log 2>&1; then
  echo "ERROR: ambient-vcp --protected allowed missing governance-dir!" >&2
  exit 1
fi

rm -rf /tmp/cli_qual_corrupt /tmp/cli_qual_gov
cargo run --locked -p api-server --example protected_qual_harness -- seed-cli-gov /tmp/cli_qual_corrupt
python3 -c "import json; p='/tmp/cli_qual_corrupt/governance_snapshot.json'; d=json.load(open(p)); d['egress_policies'][0]['allowed_destinations'][0]='https://tampered.evil'; json.dump(d, open(p,'w'))"
if "${CLI_BIN}" gateway --protected --governance-dir /tmp/cli_qual_corrupt >/tmp/cli_err3.log 2>&1; then
  echo "ERROR: ambient-vcp --protected allowed corrupted governance_snapshot.json!" >&2
  exit 1
fi

cargo run --locked -p api-server --example protected_qual_harness -- seed-cli-gov /tmp/cli_qual_gov
"${CLI_BIN}" gateway --protected --governance-dir /tmp/cli_qual_gov --gateway-id gw-cli-qual --listen 127.0.0.1:17100 --proxy-listen 127.0.0.1:13129 >/tmp/cli_qual_run.log 2>&1 &
CLI_PID=$!
sleep 1
cargo run --locked -p api-server --example protected_qual_harness -- smoke-gateway 127.0.0.1:17100 127.0.0.1:13129
echo "OK: actual CLI protected gateway + proxy startup verified!"
