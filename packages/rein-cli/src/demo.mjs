#!/usr/bin/env node
// The three-act demo, run against Stellar testnet. Every step is a real
// transaction; the output is also written to deployments/evidence.json so the
// README can cite exact hashes.
import { writeFileSync } from "node:fs";
import {
  addr,
  config,
  guardState,
  invokeSigned,
  nativeToScVal,
  receipts,
  tokenBalance,
} from "./lib.mjs";

const cfg = config();
const USDC = 10_000_000n;
const merchant = process.env.MERCHANT_ADDRESS;
const stranger = process.env.STRANGER_ADDRESS;
const agent = process.env.AGENT_ADDRESS;
const writer = process.env.WRITER_ADDRESS;

const fmt = (v) => (Number(v) / 1e7).toFixed(2);
const line = (label) => console.log(`\n\x1b[1m${label}\x1b[0m`);
const evidence = { generatedAt: new Date().toISOString(), network: "testnet", contracts: cfg };

async function pay({ to, amount, who, allowFailure, why }) {
  return invokeSigned({
    contractId: cfg.tokenId,
    method: "transfer",
    args: [addr(cfg.accountId).toScVal(), addr(to).toScVal(), nativeToScVal(amount, { type: "i128" })],
    signer: { kind: "agent", secret: who === "writer" ? process.env.WRITER_SECRET : process.env.AGENT_SECRET },
    cfg,
    allowFailure,
  }).catch((err) => {
    if (err.refused) return { refused: true, reason: err.message };
    throw err;
  });
}

async function main() {
  const startBalance = await tokenBalance(cfg.accountId, cfg);
  line("Act 1 — the agent pays a merchant inside its budget");
  const act1 = await pay({ to: merchant, amount: 1n * USDC, who: "agent", why: "market data API" });
  const s1 = await guardState(cfg.accountId, agent, cfg);
  console.log(`  paid 1.00 rUSD → ${merchant}`);
  console.log(`  tx          ${act1.hash}`);
  console.log(`  window      ${fmt(s1.spent_in_window)}/${fmt(s1.period_max)} rUSD used`);
  console.log(`  balance     ${fmt(await tokenBalance(cfg.accountId, cfg))} rUSD in the account`);
  evidence.payment_allowed = { tx: act1.hash, amount: "1.00", to: merchant, spent_in_window: s1.spent_in_window, period_max: s1.period_max };

  line("Act 2 — the same agent tries to spend past its per-transaction cap");
  const act2 = await pay({ to: merchant, amount: 9n * USDC, who: "agent", allowFailure: true });
  console.log(`  tried 9.00 rUSD (cap is 2.00)`);
  console.log(`  result      ${act2.reason ?? act2.status}`);
  if (act2.hash) console.log(`  failed tx   ${act2.hash}`);
  evidence.payment_over_cap = { reason: act2.reason, tx: act2.hash, status: act2.status };

  line("Act 3 — the agent tries an unapproved merchant");
  const act3 = await pay({ to: stranger, amount: 1n * USDC, who: "agent", allowFailure: true });
  console.log(`  result      ${act3.reason ?? act3.status}`);
  if (act3.hash) console.log(`  failed tx   ${act3.hash}`);
  evidence.payment_wrong_recipient = { reason: act3.reason, tx: act3.hash, status: act3.status };

  line("Act 4 — the owner revokes the agent with one transaction");
  const pause = await invokeSigned({
    contractId: cfg.accountId,
    method: "set_paused",
    args: [addr(agent).toScVal(), nativeToScVal(true)],
    signer: { kind: "owner", secret: process.env.OWNER_SECRET },
    cfg,
  });
  console.log(`  pause tx    ${pause.hash}`);
  const after = await pay({ to: merchant, amount: 1n * USDC, who: "agent", allowFailure: true });
  console.log(`  next payment: ${after.reason ?? after.status}`);
  if (after.hash) console.log(`  failed tx   ${after.hash}`);
  const unpause = await invokeSigned({
    contractId: cfg.accountId,
    method: "set_paused",
    args: [addr(agent).toScVal(), nativeToScVal(false)],
    signer: { kind: "owner", secret: process.env.OWNER_SECRET },
    cfg,
  });
  console.log(`  unpause tx  ${unpause.hash}`);
  evidence.pause = { tx: pause.hash };
  evidence.payment_after_pause = { reason: after.reason, tx: after.hash, status: after.status };
  evidence.unpause = { tx: unpause.hash };

  line("Receipts (from GuardPolicy events, rebuilt by the indexer)");
  const all = (await receipts({ cfg })).filter((e) => e.type === "payment_guarded");
  for (const r of all.slice(-5)) {
    console.log(
      `  #${r.ledger}  ${r.agent.slice(0, 6)}… → ${r.to.slice(0, 6)}…  ${fmt(r.amount)} rUSD  window ${fmt(
        r.spent_in_window,
      )}/${fmt(r.period_max)}  tx ${r.txHash.slice(0, 10)}…`,
    );
  }
  evidence.receipts = all.slice(-5).map((r) => ({
    tx: r.txHash,
    ledger: r.ledger,
    agent: r.agent,
    to: r.to,
    amount: r.amount?.toString(),
    spent_in_window: r.spent_in_window?.toString(),
    period_max: r.period_max?.toString(),
  }));

  const writerState = await guardState(cfg.accountId, writer, cfg);
  evidence.agents = [
    { address: agent, per_tx_max: "2.00", period_max: "10.00" },
    { address: writer, per_tx_max: "1.00", period_max: fmt(writerState.period_max) },
  ];
  evidence.balance_before = startBalance?.toString();
  evidence.balance_after = (await tokenBalance(cfg.accountId, cfg))?.toString();

  writeFileSync(
    "deployments/evidence.json",
    JSON.stringify(evidence, (k, v) => (typeof v === "bigint" ? v.toString() : v), 2) + "\n",
  );
  console.log("\nevidence → deployments/evidence.json");
}

main().catch((err) => {
  console.error("demo failed:", err.message);
  process.exit(1);
});
