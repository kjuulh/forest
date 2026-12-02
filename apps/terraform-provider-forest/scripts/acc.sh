#!/usr/bin/env bash
# Runs the acceptance tests against a throwaway forest-server built from this
# checkout. Needs the local test stack (Postgres, NATS, MinIO) and their
# DATABASE_URL, NATS_URL and S3_* variables, as forest-server's own tests do.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
forest="$here/../forest"
: "${DATABASE_URL:?set DATABASE_URL (see apps/forest/CLAUDE.md)}"

port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
grpc_port=$(port); http_port=$(port); tf_port=$(port)

(cd "$forest" && cargo build -q -p forest-server)
bin="${CARGO_TARGET_DIR:-$forest/target}/debug/forest-server"

log="$(mktemp)"
on_exit() {
  status=$?
  kill "${server_pid:-0}" 2>/dev/null || true
  if [ "$status" -ne 0 ]; then
    keep="${FOREST_ACC_LOG:-$here/acc-server.log}"
    cp "$log" "$keep"
    echo "forest-server log kept at $keep" >&2
  fi
  rm -f "$log"
}
trap on_exit EXIT

FOREST_HOST="127.0.0.1:$grpc_port" \
FOREST_HTTP_HOST="127.0.0.1:$http_port" \
FOREST_TERRAFORM_V1_HOST="127.0.0.1:$tf_port" \
EXTERNAL_HOST="http://127.0.0.1:$grpc_port" \
FOREST_TERRAFORM_V1_EXTERNAL_HOST="http://127.0.0.1:$tf_port" \
PASSWORD_SECRET_KEY="$(openssl rand -hex 16)" \
ACCESS_TOKEN_SECRET_KEY="$(openssl rand -base64 32)" \
REFRESH_TOKEN_SECRET_KEY="$(openssl rand -base64 32)" \
FOREST_SECRETS_MASTER_KEY="$(openssl rand -base64 32)" \
RUST_LOG="${RUST_LOG:-forest_server=info,warn}" \
  "$bin" serve >"$log" 2>&1 &
server_pid=$!

for _ in $(seq 1 60); do
  if curl -sf "http://127.0.0.1:$http_port/health/ready" >/dev/null 2>&1; then break; fi
  if ! kill -0 "$server_pid" 2>/dev/null; then cat "$log"; exit 1; fi
  sleep 1
done

cd "$here"
FOREST_SERVER="http://127.0.0.1:$grpc_port" TF_ACC=1 go test ./internal/provider/ -run '^TestAcc' -count=1 -v "$@"
