#!/usr/bin/env bash
# Signs in to the Zapp server at $API, creates a 30-day token with the `capture` scope, and saves the token and
# your default workspace id to $OUT (readable only by you). The password is only sent to the server.
set -euo pipefail

API=${API:-http://127.0.0.1:8080}
OUT=${1:-$HOME/.zapp-capture.env}

read -rp "Zapp email: " EMAIL
read -rsp "Zapp password: " PASSWORD; echo
LOGIN=$(EMAIL="$EMAIL" PASSWORD="$PASSWORD" bun -e 'console.log(JSON.stringify({email:process.env.EMAIL,password:process.env.PASSWORD}))' \
  | curl -s -X POST "$API/api/v1/auth/login" -H 'content-type: application/json' --data-binary @-)
SESSION=$(echo "$LOGIN" | bun -e 'process.stdout.write(JSON.parse(await Bun.stdin.text()).token ?? "")')
WORKSPACE=$(echo "$LOGIN" | bun -e 'process.stdout.write(JSON.parse(await Bun.stdin.text()).workspaceId ?? "")')
[ -n "$SESSION" ] || { echo "Sign-in failed: $(echo "$LOGIN" | bun -e 'process.stdout.write(JSON.parse(await Bun.stdin.text()).message ?? "")')"; exit 1; }
[ -n "$WORKSPACE" ] || { echo "Your account has no default workspace."; exit 1; }

TOKEN=$(curl -s -X POST "$API/api/v1/tokens" -H "authorization: Bearer $SESSION" -H 'content-type: application/json' \
  -d '{"name":"zapp-playwright","scopes":["capture"],"expiresInDays":30}' \
  | bun -e 'process.stdout.write(JSON.parse(await Bun.stdin.text()).token ?? "")')
[ -n "$TOKEN" ] || { echo "Could not create a capture token."; exit 1; }

umask 077
printf 'ZAPP_URL=%s\nZAPP_TOKEN=%s\nZAPP_WORKSPACE=%s\n' "$API" "$TOKEN" "$WORKSPACE" > "$OUT"
echo "Saved to $OUT (workspace $WORKSPACE)."
