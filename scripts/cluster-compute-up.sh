#!/usr/bin/env bash
# A local Calimero cluster that can run compute: three `merod run --dev` nodes started with an
# operator key, and one job node registered with it (`meroctl local up` cannot take a job node:
# its cluster has no operator key). Then the git-repo app with its compute component as a
# .mpk instance, and a `meroctl proxy` for the owner. Prints the mero:// URL last.
#
#   scripts/cluster-compute-up.sh [STATE_DIR] [BASE_PORT]
#
#   STATE_DIR  default ~/.git-on-calimero-compute      BASE_PORT  default 2700
#   nodes on BASE_PORT+1..3, the job node on BASE_PORT+28, the proxy on BASE_PORT+81 (7981 style)
#
# Needs merod and meroctl on PATH (core: cargo build -p merod -p meroctl). Development only:
# mock attestation, unsigned bundles, a well-known operator key.
set -euo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
S="${1:-$HOME/.git-on-calimero-compute}"; B="${2:-2700}"
mkdir -p "$S"
say() { echo "== $*" >&2; }
json() { python3 -c 'import json,sys; d=json.load(sys.stdin); print(eval(sys.argv[1], {}, {"d": d}))' "$1"; }
command -v merod >/dev/null && command -v meroctl >/dev/null || { echo "merod and meroctl must be on PATH" >&2; exit 1; }

# The node tests' operator key pair (dev only): seed 09*32 and its Ed25519 public half.
printf 0909090909090909090909090909090909090909090909090909090909090909 > "$S/operator.key"
OPUB=fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618
P="1=http://127.0.0.1:$((B+1))/,2=http://127.0.0.1:$((B+2))/,3=http://127.0.0.1:$((B+3))/"
up() { curl -sf -m 2 "http://127.0.0.1:$1/health" >/dev/null 2>&1; }
if ! up $((B+1)); then
  say "three nodes on $((B+1))-$((B+3))"
  for i in 1 2 3; do
    BOOT=; [ $i = 1 ] && BOOT=--bootstrap
    nohup merod run --node-id $i --listen 127.0.0.1:$((B+i)) --public-url http://127.0.0.1:$((B+i))/ --data-dir "$S/n$i" \
      --peers "$P" --cluster dev --dev --ops-token devtoken --operator-key $OPUB --allow-unsigned-bundles $BOOT > "$S/n$i.log" 2>&1 &
  done
  for _ in $(seq 1 120); do up $((B+1)) && up $((B+2)) && up $((B+3)) && break; sleep 1; done
fi
M="meroctl --home $S/home --api http://127.0.0.1:$((B+1)) --allow-mock --ops-token devtoken --operator-key-file $S/operator.key"
for _ in $(seq 1 60); do $M ops cluster >/dev/null 2>&1 && break; sleep 1; done
ID=$($M ops cluster | json 'd["identity"]')
if ! up $((B+28)); then
  say "job node on $((B+28))"
  nohup merod run --job-node --dev --node-id 21 --listen 127.0.0.1:$((B+28)) --data-dir "$S/job21" --cluster dev \
    --cluster-identity "$ID" > "$S/job21.log" 2>&1 &
  for _ in $(seq 1 60); do up $((B+28)) && break; sleep 1; done
fi
# Right after start the cluster may not yet know every node's release (409 CLUSTER_NOT_UPGRADED):
# registering is retried until it does.
for _ in $(seq 1 60); do
  $M ops status 2>/dev/null | grep -q '"role": *"job"' && break
  $M ops add-node 21 "http://127.0.0.1:$((B+28))/" --role job >/dev/null 2>&1 && break
  sleep 2
done
$M ops status | grep -q '"role": *"job"' || { echo "the job node could not be registered" >&2; exit 1; }

say "owner account"
$M whoami >/dev/null 2>&1 || $M login --dev-passkey "$S/home/dev-passkey.json" --name owner >/dev/null
ORG=$($M org list | json 'next((o["orgId"] for o in d["namespaces"] if o["name"] == "Git"), "")')
[ -n "$ORG" ] || ORG=$($M org create Git | json 'd["orgId"]')

say "the git-repo package (app + compute component)"
meroctl app build "$HERE/app" --out "$S/app.wasm" --compute-out "$S/compute.wasm" >&2
V="0.$(date +%s)"
meroctl app pack --wasm "$S/app.wasm" --compute "$S/compute.wasm" --package network.example.git-repo \
  --app-version "0.1.${V#0.}" --out "$S/git-repo.mpk" >/dev/null 2>&1
APP=$($M instance create --name "git-$(date +%s)" --path "$S/git-repo.mpk" --org "$ORG" | json 'd["appId"]')

PORT=$((B+81))
if ! curl -sf -m 2 "http://127.0.0.1:$PORT/auth/me" >/dev/null 2>&1; then
  say "proxy on $PORT"
  nohup meroctl --home "$S/home" --api "http://127.0.0.1:$((B+1))" --allow-mock proxy --listen "127.0.0.1:$PORT" > "$S/proxy.log" 2>&1 &
  for _ in $(seq 1 30); do curl -sf -m 2 "http://127.0.0.1:$PORT/auth/me" >/dev/null 2>&1 && break; sleep 1; done
fi
say "stop: pkill -f 'merod run .*--data-dir $S'; pkill -f 'proxy --listen 127.0.0.1:$PORT'"
echo "mero://127.0.0.1:$PORT/$APP"
