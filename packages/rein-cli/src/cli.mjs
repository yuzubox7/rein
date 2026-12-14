#!/usr/bin/env node
// `rein` — the agent-side CLI. A paying agent is an ordinary Stellar keypair
// with a restricted role on the Rein account; it pays its own fees and its
// payments are checked on chain.
import { Keypair } from "@stellar/stellar-sdk";
import { readFileSync } from "node:fs";
import {
  accountInfo,
  addr,
  config,
  describeSimulation,
  guardState,
  invokeSigned,
  nativeToScVal,
  receipts,
  tokenBalance,
} from "./lib.mjs";

const USDC = 10_000_000n;

function usage() {
  console.log(`rein — spending-capped agent accounts on Stellar

  rein status                     show the account, its agents and their budgets
  rein pay --to G... --amount 1.5 [--agent agent|writer] [--why "text"]
  rein receipts [--limit 20]      on-chain receipts (PaymentGuarded events)
  rein pause --agent agent|writer [--unpause]
  rein allow --recipient G... --agent agent|writer [--remove]

Amounts are in rUSD (7 decimals). Secrets come from .env / the environment
(AGENT_SECRET, WRITER_SECRET, OWNER_SECRET).
`);
}

function parseArgs(argv) {
  const out = { _: [] };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a.startsWith("--")) {
      const key = a.slice(2);
      const next = argv[i + 1];
      if (next === undefined || next.startsWith("--")) out[key] = true;
      else {
        out[key] = next;
        i++;
      }
    } else out._.push(a);
  }
  return out;
}

function agentBy(name, cfg) {
  const who = name ?? "agent";
  if (who === "agent" || who === "procurement") {
    return { kind: "agent", secret: process.env.AGENT_SECRET, address: process.env.AGENT_ADDRESS };
  }
  if (who === "writer") {
    return { kind: "agent", secret: process.env.WRITER_SECRET, address: process.env.WRITER_ADDRESS };
  }
  if (who === "owner") {
    return { kind: "owner", secret: process.env.OWNER_SECRET, address: process.env.OWNER_ADDRESS };
  }
  if (who.startsWith("G")) {
    return { kind: "agent", secret: process.env.AGENT_SECRET, address: who };
  }
  throw new Error(`unknown agent "${who}" (use agent, writer or a G… address)`);
}

const fmt = (v) => (Number(v) / 1e7).toFixed(2);

async function cmdStatus(cfg) {
  const info = await accountInfo(cfg.accountId, cfg);
  const balance = await tokenBalance(cfg.accountId, cfg);
  console.log(`account   ${cfg.accountId}`);
  console.log(`owner     ${info.owner}`);
  console.log(`guard     ${cfg.guardId}`);
  console.log(`token     ${cfg.tokenId}`);
  console.log(`balance   ${fmt(balance)} rUSD`);
  console.log("");
  for (const agent of info.agents ?? []) {
    const s = await guardState(cfg.accountId, agent, cfg);
    const state = s.paused ? "PAUSED" : "active";
    console.log(`agent     ${agent}  ${state}`);
    console.log(
      `          per-tx ≤ ${fmt(s.per_tx_max)} · window ${fmt(s.spent_in_window)}/${fmt(
        s.period_max,
      )} used · ${s.period_ledgers} ledgers · ${s.allowlist_len} recipients · ${s.tx_count} payments`,
    );
  }
}

async function cmdPay(args, cfg) {
  if (!args.to || !args.amount) {
    usage();
    process.exit(1);
  }
  const who = agentBy(args.agent, cfg);
  const amount = BigInt(Math.round(Number(args.amount) * 1e7));
  const started = Date.now();
  try {
    const res = await invokeSigned({
      contractId: cfg.tokenId,
      method: "transfer",
      args: [
        addr(cfg.accountId).toScVal(),
        addr(args.to).toScVal(),
        nativeToScVal(amount, { type: "i128" }),
      ],
      signer: who,
      cfg,
      allowFailure: Boolean(args["on-chain-failure"]),
    });
    if (res.refused) {
      console.log(`✗ refused · ${res.reason}`);
      if (res.hash) console.log(`  tx ${res.hash} (failed on chain)`);
      process.exitCode = 2;
      return;
    }
    const s = await guardState(cfg.accountId, who.address, cfg);
    console.log(
      `✓ paid ${args.amount} rUSD to ${args.to.slice(0, 8)}… · ${Date.now() - started}ms`,
    );
    console.log(`  tx        ${res.hash}`);
    console.log(`  window    ${fmt(s.spent_in_window)}/${fmt(s.period_max)} rUSD used`);
    console.log(`  left      ${fmt(s.remaining_in_window)} rUSD this window`);
    if (args.why) console.log(`  why       ${args.why} (agent-declared, not on chain)`);
  } catch (err) {
    if (err.refused) {
      console.log(`✗ refused · ${err.message}`);
      process.exitCode = 2;
      return;
    }
    console.log(`✗ error · ${err.message}`);
    process.exitCode = 1;
  }
}

async function cmdReceipts(args, cfg) {
  const limit = Number(args.limit ?? 20);
  const events = (await receipts({ cfg }))
    .filter((e) => e.type === "payment_guarded" || e.amount !== undefined)
    .slice(-limit);
  if (events.length === 0) {
    console.log("no receipts in the last ~9,000 ledgers");
    return;
  }
  for (const e of events) {
    console.log(
      `#${e.ledger}  ${e.agent?.slice(0, 8)}… → ${e.to?.slice(0, 8)}…  ${fmt(e.amount)} rUSD  window ${fmt(
        e.spent_in_window,
      )}/${fmt(e.period_max)}  tx ${e.txHash.slice(0, 12)}…`,
    );
  }
}

async function cmdPause(args, cfg) {
  const who = agentBy(args.agent, cfg);
  const paused = !args.unpause;
  const res = await invokeSigned({
    contractId: cfg.accountId,
    method: "set_paused",
    args: [addr(who.address).toScVal(), nativeToScVal(paused)],
    signer: { kind: "owner", secret: process.env.OWNER_SECRET },
    cfg,
  });
  console.log(`${paused ? "paused" : "resumed"} ${who.address} · tx ${res.hash}`);
}

async function cmdAllow(args, cfg) {
  const who = agentBy(args.agent, cfg);
  const remove = Boolean(args.remove);
  const res = await invokeSigned({
    contractId: cfg.accountId,
    method: remove ? "remove_recipient" : "add_recipient",
    args: [addr(who.address).toScVal(), addr(args.recipient).toScVal()],
    signer: { kind: "owner", secret: process.env.OWNER_SECRET },
    cfg,
  });
  console.log(
    `${remove ? "removed" : "allowed"} ${args.recipient} for ${who.address} · tx ${res.hash}`,
  );
}

async function main() {
  const cfg = config();
  const args = parseArgs(process.argv.slice(2));
  const cmd = args._[0];
  switch (cmd) {
    case "status":
      return cmdStatus(cfg);
    case "pay":
      return cmdPay(args, cfg);
    case "receipts":
      return cmdReceipts(args, cfg);
    case "pause":
      return cmdPause(args, cfg);
    case "allow":
      return cmdAllow(args, cfg);
    default:
      usage();
      if (!cmd) process.exitCode = 1;
  }
}

main().catch((err) => {
  console.error(err.message);
  process.exit(1);
});
