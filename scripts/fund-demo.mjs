#!/usr/bin/env node
// Widen the demo budgets and reset the windows so the live console stays
// useful for visitors (and for the screenshots in the README).
import { Keypair } from "@stellar/stellar-sdk";
import {
  LEDGERS_PER_DAY,
  addr,
  config,
  guardParamsScVal,
  guardState,
  invokeBasic,
  invokeSigned,
  nativeToScVal,
  tokenBalance,
} from "../packages/rein-cli/src/lib.mjs";

const cfg = config();
const USDC = 10_000_000n;
const owner = Keypair.fromSecret(process.env.OWNER_SECRET);
const agents = [
  { address: process.env.AGENT_ADDRESS, perTx: 2n * USDC, period: 50n * USDC },
  { address: process.env.WRITER_ADDRESS, perTx: 1n * USDC, period: 25n * USDC },
];

const balance = await tokenBalance(cfg.accountId, cfg);
if (BigInt(balance ?? 0) < 400n * USDC) {
  const res = await invokeBasic({
    contractId: cfg.tokenId,
    method: "mint",
    args: [addr(cfg.accountId).toScVal(), nativeToScVal(500n * USDC, { type: "i128" })],
    sourceSecret: owner.secret(),
    cfg,
  });
  console.log("minted 500 rUSD ·", res.hash);
}

for (const a of agents) {
  const res = await invokeSigned({
    contractId: cfg.accountId,
    method: "set_rule",
    args: [
      addr(a.address).toScVal(),
      guardParamsScVal({
        asset: cfg.tokenId,
        perTxMax: a.perTx,
        periodMax: a.period,
        periodLedgers: LEDGERS_PER_DAY,
      }),
    ],
    signer: { kind: "owner", secret: owner.secret() },
    cfg,
  });
  console.log(`set_rule ${a.address.slice(0, 6)}… ·`, res.hash);
  const reset = await invokeSigned({
    contractId: cfg.accountId,
    method: "reset_window",
    args: [addr(a.address).toScVal()],
    signer: { kind: "owner", secret: owner.secret() },
    cfg,
  });
  console.log(`reset_window ·`, reset.hash);
  const s = await guardState(cfg.accountId, a.address, cfg);
  console.log(`  per-tx ${Number(s.per_tx_max) / 1e7} · window ${Number(s.spent_in_window) / 1e7}/${Number(s.period_max) / 1e7}`);
}
console.log("balance", Number(await tokenBalance(cfg.accountId, cfg)) / 1e7);
