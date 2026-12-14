#!/usr/bin/env node
// One-time (idempotent) testnet setup: fund the demo accounts, mint the demo
// token into the Rein account, register two agents with their spending rules.
import { Keypair } from "@stellar/stellar-sdk";
import {
  LEDGERS_PER_DAY,
  accountInfo,
  addr,
  config,
  guardParamsScVal,
  guardState,
  invokeBasic,
  invokeSigned,
  nativeToScVal,
  readContract,
  server,
  tokenBalance,
} from "./lib.mjs";

const cfg = config();
const srv = server(cfg);
const USDC = 10_000_000n; // 7 decimals

const owner = Keypair.fromSecret(process.env.OWNER_SECRET);
const agent = Keypair.fromSecret(process.env.AGENT_SECRET);
const writer = Keypair.fromSecret(process.env.WRITER_SECRET);
const merchant = process.env.MERCHANT_ADDRESS;

const agents = [
  {
    name: "procurement-agent",
    keypair: agent,
    params: {
      per_tx: 2n * USDC,
      period: 10n * USDC,
      ledgers: LEDGERS_PER_DAY,
      expires: 0,
    },
  },
  {
    name: "writer-agent",
    keypair: writer,
    params: {
      per_tx: 1n * USDC,
      period: 4n * USDC,
      ledgers: LEDGERS_PER_DAY,
      expires: 0,
    },
  },
];

async function fund(publicKey) {
  try {
    const res = await fetch(`https://friendbot.stellar.org?addr=${publicKey}`);
    const body = await res.json();
    if (body.successful) {
      console.log(`funded  ${publicKey}`);
      return;
    }
    console.log(`already funded ${publicKey} (${JSON.stringify(body).slice(0, 80)})`);
  } catch (err) {
    console.log(`friendbot skipped for ${publicKey}: ${err.message}`);
  }
}

async function main() {
  for (const kp of [owner, agent, writer]) {
    const acc = await srv.getAccount(kp.publicKey()).catch(() => null);
    if (!acc) await fund(kp.publicKey());
  }

  const balance = await tokenBalance(cfg.accountId, cfg);
  if (BigInt(balance ?? 0) < 50n * USDC) {
    console.log("minting 100 rUSD into the Rein account…");
    const res = await invokeBasic({
      contractId: cfg.tokenId,
      method: "mint",
      args: [addr(cfg.accountId).toScVal(), nativeToScVal(100n * USDC, { type: "i128" })],
      sourceSecret: owner.secret(),
      cfg,
    });
    console.log(`  mint tx ${res.hash}`);
  }

  const info = await accountInfo(cfg.accountId, cfg);
  for (const a of agents) {
    const publicKey = a.keypair.publicKey();
    const registered = (info.agents ?? []).includes(publicKey);
    if (!registered) {
      console.log(`registering ${a.name} (${publicKey})…`);
      const res = await invokeSigned({
        contractId: cfg.accountId,
        method: "add_agent",
        args: [
          addr(publicKey).toScVal(),
          nativeToScVal(Buffer.from(a.keypair.rawPublicKey()), { type: "bytes" }),
          guardParamsScVal({
            asset: cfg.tokenId,
            perTxMax: a.params.per_tx,
            periodMax: a.params.period,
            periodLedgers: a.params.ledgers,
            expiresAtLedger: a.params.expires,
          }),
        ],
        signer: { kind: "owner", secret: owner.secret() },
        cfg,
      });
      console.log(`  add_agent tx ${res.hash}`);
    }
    const allowed = await readContract(
      cfg.guardId,
      "is_recipient_allowed",
      [addr(cfg.accountId).toScVal(), addr(publicKey).toScVal(), addr(merchant).toScVal()],
      cfg,
    );
    if (!allowed) {
      console.log(`allowlisting ${merchant} for ${a.name}…`);
      const res = await invokeSigned({
        contractId: cfg.accountId,
        method: "add_recipient",
        args: [addr(publicKey).toScVal(), addr(merchant).toScVal()],
        signer: { kind: "owner", secret: owner.secret() },
        cfg,
      });
      console.log(`  add_recipient tx ${res.hash}`);
    }
    const state = await guardState(cfg.accountId, publicKey, cfg);
    console.log(
      `  ${a.name}: per-tx ${Number(state.per_tx_max) / 1e7} rUSD, window ${Number(
        state.period_max,
      ) / 1e7} rUSD / ${state.period_ledgers} ledgers, spent ${Number(state.spent_in_window) / 1e7}`,
    );
  }

  console.log("\naccount", cfg.accountId);
  console.log("balance", Number(await tokenBalance(cfg.accountId, cfg)) / 1e7, "rUSD");
}

main().catch((err) => {
  console.error("setup failed:", err.message);
  if (err.simulation) console.error(JSON.stringify(err.simulation, null, 2).slice(0, 2000));
  process.exit(1);
});
