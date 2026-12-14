#!/usr/bin/env bash
# Deploys Rein's three contracts to Stellar testnet and writes
# deployments/testnet.json. Idempotent: skips anything already recorded in
# .env (delete the ID there to redeploy that contract).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [ -f .env ]; then set -a; . ./.env; set +a; fi
: "${DEPLOYER_SECRET:?run npm run keys first}"
NETWORK="${NETWORK:-testnet}"

echo "==> building contracts"
stellar contract build >/dev/null

echo "==> uploading wasm"
upload() {
  local wasm="$1"
  stellar contract upload --wasm "$wasm" --source-account "$DEPLOYER_SECRET" --network "$NETWORK"
}
if [ -z "${TOKEN_WASM_HASH:-}" ]; then
  TOKEN_WASM_HASH="$(upload target/wasm32v1-none/release/test_token.wasm)"
fi
if [ -z "${GUARD_WASM_HASH:-}" ]; then
  GUARD_WASM_HASH="$(upload target/wasm32v1-none/release/guard_policy.wasm)"
fi
if [ -z "${ACCOUNT_WASM_HASH:-}" ]; then
  ACCOUNT_WASM_HASH="$(upload target/wasm32v1-none/release/rein_account.wasm)"
fi

deploy() { # deploy <wasm> <salt> [constructor args...]
  local wasm="$1"; shift
  local salt="$1"; shift
  local out
  out="$(stellar contract deploy --wasm-hash "$( [ "$wasm" = token ] && echo "$TOKEN_WASM_HASH" || ([ "$wasm" = guard ] && echo "$GUARD_WASM_HASH" || echo "$ACCOUNT_WASM_HASH") )" \
      --salt "$salt" --source-account "$DEPLOYER_SECRET" --network "$NETWORK" -- "$@" 2>&1)"
  echo "$out" >&2
  echo "$out" | tail -n1
}

salt_of() { # deterministic per contract from the shared SALT
  printf '%s' "$SALT-$1" | sha256sum | cut -c1-64
}

if [ -z "${TOKEN_ID:-}" ]; then
  echo "==> deploying test token"
  TOKEN_ID="$(deploy token "$(salt_of token)" \
    --admin "$OWNER_ADDRESS" --name "Rein Test Dollar" --symbol rUSD --decimals 7)"
  echo "TOKEN_ID=$TOKEN_ID" >> .env
fi
if [ -z "${GUARD_ID:-}" ]; then
  echo "==> deploying guard policy"
  GUARD_ID="$(deploy guard "$(salt_of guard)")"
  echo "GUARD_ID=$GUARD_ID" >> .env
fi
if [ -z "${ACCOUNT_ID:-}" ]; then
  echo "==> deploying rein account"
  ACCOUNT_ID="$(deploy account "$(salt_of account)" \
    --owner "$OWNER_ADDRESS" --owner_key "$OWNER_KEY_HEX" --guard "$GUARD_ID")"
  echo "ACCOUNT_ID=$ACCOUNT_ID" >> .env
fi

echo "==> writing deployments/testnet.json"
node --input-type=module -e '
import { writeFileSync } from "node:fs";
const d = {
  network: "testnet",
  rpcUrl: process.env.RPC_URL,
  networkPassphrase: process.env.NETWORK_PASSPHRASE,
  deployedAt: new Date().toISOString(),
  contracts: {
    reinAccount: process.env.ACCOUNT_ID,
    guardPolicy: process.env.GUARD_ID,
    testToken: process.env.TOKEN_ID,
  },
  wasmHashes: {
    reinAccount: process.env.ACCOUNT_WASM_HASH || undefined,
    guardPolicy: process.env.GUARD_WASM_HASH || undefined,
    testToken: process.env.TOKEN_WASM_HASH || undefined,
  },
  roles: {
    owner: process.env.OWNER_ADDRESS,
    agent: process.env.AGENT_ADDRESS,
    writer: process.env.WRITER_ADDRESS,
    merchant: process.env.MERCHANT_ADDRESS,
    stranger: process.env.STRANGER_ADDRESS,
  },
};
writeFileSync("deployments/testnet.json", JSON.stringify(d, null, 2) + "\n");
console.log(JSON.stringify(d.contracts, null, 2));
'
