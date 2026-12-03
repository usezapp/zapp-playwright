#!/usr/bin/env bash
# Runs the example spec and uploads its video to your Zapp (Atlas + R2 from zapp/.env).
# Starts the server build that knows `capture` tokens, signs you in, makes a capture token, runs the test.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SERVER="$ROOT/zapp/apps/server"
API=http://127.0.0.1:8080

set -a; source "$ROOT/zapp/.env"; set +a
(cd "$SERVER" && cargo build --locked -q)
"$SERVER/target/debug/zapp-backend" > /tmp/zapp-server.log 2>&1 &
SERVER_PID=$!
"$SERVER/target/debug/zapp-backend" worker > /tmp/zapp-worker.log 2>&1 &
WORKER_PID=$!
trap 'kill $SERVER_PID $WORKER_PID 2>/dev/null' EXIT
curl -s --retry 30 --retry-connrefused --retry-delay 1 -o /dev/null "$API/readyz"

read -rp "Zapp email: " EMAIL
read -rsp "Zapp password: " PASSWORD; echo
LOGIN=$(curl -s -X POST "$API/api/v1/auth/login" -H 'content-type: application/json' \
  -d "$(EMAIL="$EMAIL" PASSWORD="$PASSWORD" bun -e 'console.log(JSON.stringify({email:process.env.EMAIL,password:process.env.PASSWORD}))')")
SESSION=$(echo "$LOGIN" | bun -e 'process.stdout.write(JSON.parse(await Bun.stdin.text()).token ?? "")')
WORKSPACE=$(echo "$LOGIN" | bun -e 'process.stdout.write(JSON.parse(await Bun.stdin.text()).workspaceId ?? "")')
[ -n "$SESSION" ] || { echo "Sign-in failed: $LOGIN"; exit 1; }
[ -n "$WORKSPACE" ] || { echo "Your account has no default workspace."; exit 1; }

TOKEN=$(curl -s -X POST "$API/api/v1/tokens" -H "authorization: Bearer $SESSION" -H 'content-type: application/json' \
  -d '{"name":"zapp-playwright","scopes":["capture"],"expiresInDays":30}' \
  | bun -e 'process.stdout.write(JSON.parse(await Bun.stdin.text()).token ?? "")')
[ -n "$TOKEN" ] || { echo "Could not create a capture token."; exit 1; }

cd "$ROOT/zapp-playwright"
ZAPP_URL=$API ZAPP_TOKEN=$TOKEN ZAPP_WORKSPACE=$WORKSPACE bun run example
sleep 5 # let the worker process the diagnostics before the server stops
