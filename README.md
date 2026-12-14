# Rein

**The spending account your AI agent can't escape.**

Rein gives an agent its own account on Stellar with a hard budget that is enforced by a Soroban
contract, not by a backend. The agent can pay — but only inside the caps, only to the merchants you
allowed, only until you press revoke. Every payment it is allowed to make leaves a receipt event
anyone can audit.

```
owner (Ed25519) ──signs──▶ ReinAccount (C…) ──__check_auth──▶ GuardPolicy (C…)
                                  │                                  │
                                  │                       caps · allowlist · expiry · pause
                                  └──── authorizes ────────────────▶ rUSD transfer ──▶ merchant
agent (Ed25519) ──restricted signer──┘            └── PaymentGuarded event ──▶ console
```

- **Live console:** <https://rein.yuzubox.workers.dev>
- **Demo video (2 min, English narration, captions):** <https://yuzubox7.github.io/rein-demo/>
- **Network:** Stellar testnet (Protocol 30). No real money anywhere in this repository.
- **Contracts:** `ReinAccount` `CB5LIIQ762YSGRSTD2MKRHSJSEYHXZLFNEPH6MCLZHS5G4M5F2QYJ52P` ·
  `GuardPolicy` `CCEFZFCGCDATG7CE6OFDMIVHLVLERJUR2VYBLR6TMX5P22YD2WT33FBQ` ·
  demo asset `rUSD` `CB66E5MAKW6QHU4TJ7JL62BUXKDNNIFTAU7TZAWSHZW243HRV5TE5ICL`

![The console](docs/screenshots/console.png)

---

## The problem

Agents already spend money: pay-per-request APIs, metered inference, usage-based SaaS. Today you get
two bad options — hand the agent a private key and hope, or keep it away from money and watch it do
nothing useful. The missing layer is *spend, but only inside the limits you set, and show me a
receipt afterwards*.

The usual "agent wallet" puts the limits in a backend. A backend is a suggestion: it can be bypassed
by a bug, a leaked key, a compromised server, or simply a different code path.

## What Rein does

A **ReinAccount** is a Stellar account whose authorization logic you can read. It holds the funds
and knows two kinds of signers:

| Role | Holds | Can | Cannot |
|---|---|---|---|
| Owner | Ed25519 key | change rules, allowlist merchants, pause an agent, move funds | — |
| Agent | Ed25519 key | pay inside its rule | pay over a cap, pay an unlisted merchant, change anything |

When an agent asks the network to move money out of the account, the host calls the account's
`__check_auth`. ReinAccount verifies the Ed25519 signature and then calls **`GuardPolicy.enforce`**
with the authorization contexts the network is checking. The policy inspects the call — one
`transfer` of the configured asset, `from` = this account — and checks the amount, the recipient, the
window and the pause switch. If anything is off it panics, the account's authorization fails, and the
transaction **fails on chain**. There is no path around it: the account is the only thing that can
move its funds, and it will not sign for a payment the policy rejects.

### The rule an agent runs under

```rust
GuardParams {
    asset: Address,            // the only token the agent may move
    per_tx_max: i128,          // ceiling for one payment
    period_max: i128,          // ceiling for one fixed window
    period_ledgers: u32,       // window length (17_280 ≈ one day)
    expires_at_ledger: u32,    // the rule stops by itself; 0 = never
}                               // + a recipient allowlist + a pause switch
```

A payment is allowed only when **all** of these hold, and each one is a separate error:

`Paused` · `Expired` · `UnsupportedPayment` · `ZeroAmount` · `TxCapExceeded` ·
`RecipientNotAllowed` · `PeriodCapExceeded`

### Receipts

Every allowed payment publishes a `PaymentGuarded` event:

```text
topics: [payment_guarded, smart_account, agent]
data:   to, asset, amount, spent_in_window, remaining_in_window, period_max, ledger, timestamp
```

The console reads those events and turns them into the receipt table below — amount, merchant, the
budget after the payment, and the transaction hash. The agent cannot edit the on-chain half.

## Who it is for

- **Teams running agents that pay for APIs.** Give the procurement agent $20/day, $2 per call, three
  vendors. It runs unattended; you stop watching.
- **Anyone shipping an agent with a key.** A stolen agent key is capped at what is left in the window,
  and one transaction turns it off. The funds never move.
- **Finance and audit.** Month end: export the receipts; every line has a chain reference.

Honest positioning: Rein is not an x402 paywall and not a general payment gateway. It is the control
plane *above* cheap agent payments — the part that decides how much an autonomous spender may spend
and proves afterwards what it spent.

## Try it (2 minutes, no install)

1. Open <https://rein.yuzubox.workers.dev> — the account, its two agents and their live budgets are
   read from testnet.
2. Press **Agent pays 1.00 rUSD** → a new row appears in the receipts table; the window bar moves.
3. Press **Agent tries 9.00 (over cap)** → the toast says `Refused on chain: TxCapExceeded`; the
   transaction hash it shows is a *failed* transaction on Stellar Expert.
4. Press **Revoke agent**, then **Agent pays 1.00 rUSD** → `Refused on chain: Paused`. **Restore**
   brings the agent back.

The two buttons sign with the **testnet demo keys** described under
[Security model](#security-model). Nothing about the guarantees depends on that server: it can only
do what the contracts allow.

## How to run it yourself

Requirements: Node 22.12+, Rust with the `wasm32v1-none` target, and the
[Stellar CLI](https://developers.stellar.org/docs/tools/software-versions) 25.2+ (built and tested
with 30.0.1).

```bash
git clone https://github.com/yuzubox7/rein && cd rein
npm install

# 1. contracts: unit tests + wasm
cargo test --workspace            # 31 tests: every guard branch, every auth path
stellar contract build            # target/wasm32v1-none/release/*.wasm

# 2. your own testnet identities and three fresh contracts
npm run keys                      # writes .env (gitignored) with new testnet keys
bash scripts/deploy.sh            # deploys GuardPolicy, ReinAccount, rUSD; writes deployments/testnet.json
npm run setup                     # funds the keys, mints the asset, registers two agents

# 3. the agent, from the command line
npm run rein -- status
npm run rein -- pay --to <merchant G…> --amount 1.5 --why "market data API"
npm run rein -- pay --to <merchant G…> --amount 9    # → refused: TxCapExceeded

# 4. the three-act demo with hashes written to deployments/evidence.json
npm run demo

# 5. the console (Cloudflare Workers)
npm run worker:dev                # local, needs the wrangler config below
npm run worker:deploy             # production
```

The console needs two secrets for its demo buttons — a **testnet-only** owner key and agent key:

```bash
npx wrangler secret put OWNER_SECRET --config packages/rein-web/wrangler.toml
npx wrangler secret put AGENT_SECRET --config packages/rein-web/wrangler.toml
```

Everything else is public configuration in `packages/rein-web/wrangler.toml`.

`AGENTS.md` has the same steps written for an AI collaborator, and `.env.example` lists every
variable.

## Architecture

| Piece | Path | What it is |
|---|---|---|
| `ReinAccount` | `contracts/rein-account` | Custom Soroban account: `__check_auth`, owner ops, agent registry |
| `GuardPolicy` | `contracts/guard-policy` | Rules, enforcement, receipts, per-(account, agent) state |
| `rUSD` | `contracts/test-token` | A mintable 7-decimal test asset so the demo is self-contained |
| `rein` CLI | `packages/rein-cli` | Agent payments, owner ops, receipts, the demo script |
| Console | `packages/rein-web` | Cloudflare Worker: reads the chain, runs the live demo buttons |

### How a payment is authorized

```mermaid
sequenceDiagram
  participant A as Agent (Ed25519)
  participant RPC as Soroban RPC
  participant T as rUSD token
  participant SA as ReinAccount
  participant GP as GuardPolicy
  A->>RPC: transfer(from = SA, to = merchant, amount) + auth entry for SA
  RPC->>T: transfer(...)
  T->>SA: require_auth(from)
  SA->>SA: __check_auth(payload, signature = [kind, signer, sig])
  SA->>GP: enforce(account, agent, contexts)
  GP->>GP: paused? expired? one transfer of asset? amount ≤ cap? recipient listed? window left?
  alt allowed
    GP-->>SA: ok (+ PaymentGuarded event)
    SA-->>T: authorized
  else refused
    GP-->>SA: panic (TxCapExceeded / RecipientNotAllowed / Paused / …)
    SA-->>T: auth failure → transaction fails
  end
```

Three details that matter:

1. **The account inspects the call.** `__check_auth` receives the authorization *contexts*, so the
   policy sees the exact contract, function and arguments being authorized — not a claimed amount.
2. **Exactly one context is accepted.** A single signature cannot bundle several transfers.
3. **Ledger time, not wall time.** Windows and expiry use `env.ledger().sequence()`, so nothing
   depends on a server clock.

### Owner operations are chain operations too

`add_agent`, `set_rule`, `add_recipient`, `remove_recipient`, `set_paused`, `reset_window` and
`remove_agent` all require the owner signature; the account forwards them to the policy using its own
authorization. An agent that tries one of them with its own key gets the policy's
`UnsupportedPayment` straight back — the tests prove it.

## On-chain evidence

All of it is testnet, all of it is clickable. `deployments/testnet.json` holds the same IDs, and
`deployments/evidence.json` is written by `npm run demo`.

| What | Contract | Transaction |
|---|---|---|
| Deploy `GuardPolicy` | `CCEFZFCG…3FBQ` | [`9ebc103a…b229`](https://stellar.expert/explorer/testnet/tx/9ebc103a5753a09fa98510e541192643dc2b19c78544dedd447d1e81fe53b229) |
| Deploy `ReinAccount` | `CB5LIIQ7…J52P` | [`1c499acd…5864`](https://stellar.expert/explorer/testnet/tx/1c499acda2f39c264b8cccbb43c5ed047e5034a200e0790eb9f8029b7b095864) |
| Deploy `rUSD` | `CB66E5MA…5ICL` | [`8c5e754f…a925`](https://stellar.expert/explorer/testnet/tx/8c5e754fc5521e040df2ce25b317948af6b3269eb821f92165bf4937cd92a925) |
| Register an agent (owner signature) | `ReinAccount` | [`81d6d5e1…6011`](https://stellar.expert/explorer/testnet/tx/81d6d5e120f3de54f24992c070d7a5a03c488316c6a921a11594696356406011) |
| Mint 500 rUSD into the account | `rUSD` | [`f63d0187…38ba`](https://stellar.expert/explorer/testnet/tx/f63d01874ca459dc1bf65aa557f441b93777f858b017e62450ddaaac269538ba) |
| Widen a budget (owner `set_rule`) | `ReinAccount` | [`46653cd7…4476`](https://stellar.expert/explorer/testnet/tx/46653cd74a0d888d9361c6f6c25b61b859fffe70894c20f5ccade8fbf8b84476) |
| **Payment allowed** (1.00 rUSD, receipt event) | `GuardPolicy` | [`7ce3981d…9e4b`](https://stellar.expert/explorer/testnet/tx/7ce3981d392f229292f93974df274857b764957a4578d73164bf9b016ba09e4b) |
| **Refused: over the per-tx cap** (9.00 vs 2.00) | `GuardPolicy` | [`d2d9e4ce…11d5`](https://stellar.expert/explorer/testnet/tx/d2d9e4ce7c11ba3b989b85426c93201318752c070f62ed54e2e1777d57f811d5) — `FAILED` |
| **Refused: merchant not on the allowlist** | `GuardPolicy` | [`9cda7a8d…ed3e`](https://stellar.expert/explorer/testnet/tx/9cda7a8dcfdb1adb6001e03b023a331aad63fb298f9ea9f405e11c221459ed3e) — `FAILED` |
| **Owner revokes the agent** | `ReinAccount` | [`7f3f273d…26e1`](https://stellar.expert/explorer/testnet/tx/7f3f273d686a3a1f0f1a1e39e512b4dedb6221993062d1b2f16e4b021f3926e1) |
| **Refused: agent paused** | `GuardPolicy` | [`75bb62ca…9496`](https://stellar.expert/explorer/testnet/tx/75bb62cac063f3fb1eb2ac5de90298b5a0fa998967c0685be56b1c4928249496) — `FAILED` |
| Owner restores the agent | `ReinAccount` | [`da3683d4…c6fc`](https://stellar.expert/explorer/testnet/tx/da3683d435e70ede63a494c7125b8bb6e6ab0a6d8e919ce84bc28f978853c6fc) |

The three `FAILED` transactions are the point of the project: the network itself rejected them, and
the failure is recorded next to the policy error (`Error(Contract, #6)` for the cap, `#7` for the
recipient, `#3` for paused). The console shows the decoded reason; the CLI decodes it from the
simulation's diagnostics before the transaction is even sent.

### The CLI, for real

```console
$ npm run rein -- pay --to GBJQ25ICA5E2XE5FNQJLH3TAYSJSFSSH53EJJOSOUXBH5UIYPZJXWMIL --amount 1.5 --why "market data API"
✓ paid 1.5 rUSD to GBJQ25IC… · 5458ms
  tx        3ef6b6b1ef1186a955ef3c82822feaba6eedc0d009e3dd636b17b2a8789ed770
  window    6.00/50.00 rUSD used
  left      44.00 rUSD this window
  why       market data API (agent-declared, not on chain)

$ npm run rein -- pay --to GBJQ25ICA5E2XE5FNQJLH3TAYSJSFSSH53EJJOSOUXBH5UIYPZJXWMIL --amount 3
✗ refused · GuardPolicy refused the payment: TxCapExceeded

$ npm run rein -- pay --to GBCTQROFUPDK4NPCWRKMQXNBQHSJADKIK7YUYTS4FCUD7UN2I3YJ6R3B --amount 0.5
✗ refused · GuardPolicy refused the payment: RecipientNotAllowed

$ npm run rein -- pause --agent writer
paused GDVJ34YU… · tx 7f7060ed1e5e49a01b44ad85719b54d81cabb3754b3152e8b4fa0201cc53e81e
$ npm run rein -- pay --to GBJQ25IC…ZJXWMIL --amount 0.5 --agent writer
✗ refused · GuardPolicy refused the payment: Paused
$ npm run rein -- pause --agent writer --unpause
resumed GDVJ34YU… · tx 52976d6c22b4051976c8c46c48f6e1a7b891699c637a74c2972017652cf64e36
```

![A refused payment in the console](docs/screenshots/console-refused.png)

## Tests

```console
$ cargo test --workspace
test result: ok. 17 passed   # guard-policy: caps, windows, allowlist, pause, expiry, shape, isolation
test result: ok. 11 passed   # rein-account: owner/agent signatures, admin rejection, policy wiring
test result: ok. 3 passed    # test-token: mint, transfer, authorization, overspend
$ npm run test:cli
# 4 passed: signature encoding, params encoding, diagnostics decoding, refusal description
```

The contract tests use the real `GuardPolicy` contract deployed next to the account, with real
Ed25519 signatures — so `ReinAccount` → `GuardPolicy` is exercised as it runs on chain, not mocked.

## Security model

- **What the chain guarantees.** No key, server or bug can move funds out of the account except
  through `__check_auth`, and that path refuses anything the policy rejects. The owner key is the only
  way to change a rule; the agent key is the only way to pay.
- **What the demo server holds.** The live console needs to sign the demo agent's payments (so you can
  press a button) and the demo owner's revoke. Both are **burner testnet keys with no value**, set as
  Worker secrets and used only against this one demo account. In production the owner key belongs in
  the owner's device (a passkey or hardware key) and the agent key on the agent's machine — the
  architecture does not change, only who holds the key.
- **Fail-closed defaults.** An empty allowlist allows nobody. A missing rule rejects. `amount <= 0`
  rejects. Two contexts in one authorization reject.
- **No upgrade switch.** `GuardPolicy` is not upgradeable: "upgradeable policy" is a backdoor with a
  friendly name. A new policy means a new deployment and a new rule.
- **Known limitations, honestly:**
  - Ed25519 signers only. Passkey (secp256r1/WebAuthn) owners are the natural next step; we chose
    Ed25519 so a judge can clone the repo and run the whole thing headlessly.
  - The window is fixed (`start + period_ledgers`), not rolling as OpenZeppelin's spending limit is.
    It is documented in the contract and tested at the boundary.
  - Receipts are read from RPC events over the last ~8,000 ledgers. A long-lived deployment needs a
    cursor-based indexer (a D1/KV table), not a range query.
  - The demo asset `rUSD` is a plain mintable token — it exists so the demo is reproducible, not as a
    token design.
  - No x402/MPP integration yet: the policy is payment-shaped, so an x402 `402 → pay → retry` loop
    plugs in at the CLI level, and that is the next milestone rather than a shipped feature.
  - The console is read-only apart from the four demo buttons; creating your own account is a CLI step.

## What this project deliberately did not build

No mainnet deployment, no real money, no general payment gateway, no custom signature verification
(the Ed25519 primitive is the host's), no multi-tenant SaaS backend, and no feature that only looks
convincing in a screenshot.

## Credits and licence

MIT (see `LICENSE`). Built on Soroban and the Stellar SDK; the demo console uses Cloudflare Workers.
The `PaymentGuarded` receipt layout follows the idea of OpenZeppelin's
[spending-limit policy](https://docs.openzeppelin.com/stellar-contracts) events, which we studied
before writing our own policy; no OpenZeppelin code is vendored here.
