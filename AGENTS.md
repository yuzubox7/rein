# Running Rein (for humans and AI agents)

Everything here is testnet-only. No step needs a browser, a passkey or a funded account: `npm run
keys` creates the identities and `npm run setup` funds them from Friendbot.

## 0. Environment

- Node >= 22.12 (`node -v`)
- Rust with the `wasm32v1-none` target (`rustup target add wasm32v1-none`)
- Stellar CLI >= 25.2 (`stellar --version`; built with 30.0.1)
- Optional, for the console: a Cloudflare account and `wrangler`

```bash
npm install
cp .env.example .env    # `npm run keys` rewrites this file with real testnet keys
```

## 1. Contracts

```bash
cargo test --workspace       # 31 tests, no network
stellar contract build       # -> target/wasm32v1-none/release/{guard_policy,rein_account,test_token}.wasm
```

## 2. Deploy (writes deployments/testnet.json)

```bash
npm run keys         # new testnet keypairs + SALT, written to .env
bash scripts/deploy.sh   # uploads wasms, deploys token + guard + account
npm run setup        # friendbot-funds keys, mints rUSD, registers two agents with rules
```

`scripts/deploy.sh` is idempotent: it skips any contract whose ID is already in `.env`.

## 3. Use it

```bash
npm run rein -- status
npm run rein -- pay --to "$MERCHANT_ADDRESS" --amount 1.5 --why "market data API"
npm run rein -- receipts --limit 10
npm run rein -- pause --agent writer          # owner revokes
npm run rein -- pause --agent writer --unpause
npm run demo                                  # three acts, writes deployments/evidence.json
```

Amounts are in rUSD with 7 decimals (`1.5` = 1.5 rUSD). Roles map to env secrets:

| flag | secret | kind |
|---|---|---|
| `--agent agent` (default) | `AGENT_SECRET` | agent |
| `--agent writer` | `WRITER_SECRET` | agent |
| owner operations | `OWNER_SECRET` | owner |

## 4. Console

```bash
npm run worker:dev        # local http://localhost:8787
npm run worker:deploy     # production
```

Secrets for the demo buttons (testnet burners, never production keys):

```bash
npx wrangler secret put OWNER_SECRET --config packages/rein-web/wrangler.toml
npx wrangler secret put AGENT_SECRET --config packages/rein-web/wrangler.toml
```

Public configuration (contract IDs, RPC URL, demo addresses) lives in
`packages/rein-web/wrangler.toml`.

## 5. Troubleshooting

- `simulation failed: GuardPolicy refused the payment: …` — the policy rejected the payment during
  the pre-flight simulation. That is the product working. `TxCapExceeded`,
  `RecipientNotAllowed`, `Paused`, `Expired`, `PeriodCapExceeded` are the usual ones.
- `Error(Auth, InvalidAction)` with no detail — the authorization check failed inside the account;
  run the call through the CLI to get the decoded reason.
- Friendbot rate-limits: wait a minute, or fund the account from another testnet account.
- `tx_bad_seq` — another transaction from the same source landed first; just retry.
