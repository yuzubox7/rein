// Cloudflare Worker: the Rein console.
//
// It is a *reader* of the chain plus a thin transaction sender for the live
// demo. Nothing here enforces a budget: the GuardPolicy contract does, inside
// the account's `__check_auth`. Killing this Worker cannot let an over-budget
// payment through, and that is the whole point of the project.
//
// Secrets (wrangler secret put):
//   OWNER_SECRET, AGENT_SECRET   testnet-only demo keys (see README)
import {
  Account,
  Address,
  Contract,
  Keypair,
  Operation,
  TransactionBuilder,
  authorizeEntry,
  nativeToScVal,
  rpc,
  scValToNative,
  xdr,
} from "@stellar/stellar-sdk";

const LEDGERS_PER_DAY = 17_280;

const GUARD_ERRORS = {
  1: "NotInitialized",
  2: "AlreadyInstalled",
  3: "Paused",
  4: "Expired",
  5: "UnsupportedPayment",
  6: "TxCapExceeded",
  7: "RecipientNotAllowed",
  8: "PeriodCapExceeded",
  9: "BadParams",
  10: "Unauthorized",
  11: "ZeroAmount",
  12: "UnknownAgent",
};

const ACCOUNT_ERRORS = { 1: "MalformedSignature", 2: "UnknownSigner", 4: "NotOwner", 10: "UnknownAgent", 11: "AgentExists" };

function cfg(env) {
  return {
    rpcUrl: env.RPC_URL ?? "https://soroban-testnet.stellar.org",
    networkPassphrase: env.NETWORK_PASSPHRASE ?? "Test SDF Network ; September 2015",
    accountId: env.ACCOUNT_ID,
    guardId: env.GUARD_ID,
    tokenId: env.TOKEN_ID,
    merchant: env.MERCHANT_ADDRESS,
    stranger: env.STRANGER_ADDRESS,
    agentAddress: env.AGENT_ADDRESS,
    writerAddress: env.WRITER_ADDRESS,
  };
}

const server = (c) => new rpc.Server(c.rpcUrl);
const addr = (v) => Address.fromString(v);
const fmtAmount = (v) => Number(v) / 1e7;

async function readContract(c, contractId, method, args = []) {
  const srv = server(c);
  const dummy = Keypair.random();
  const tx = new TransactionBuilder(new Account(dummy.publicKey(), "0"), {
    fee: "100",
    networkPassphrase: c.networkPassphrase,
  })
    .addOperation(new Contract(contractId).call(method, ...args))
    .setTimeout(30)
    .build();
  const sim = await srv.simulateTransaction(tx);
  if (rpc.Api.isSimulationError(sim)) throw new Error(`${method}: ${sim.error}`);
  return sim.result?.retval ? scValToNative(sim.result.retval) : undefined;
}

async function loadState(c) {
  const srv = server(c);
  const [owner, agentsRaw, balance] = await Promise.all([
    readContract(c, c.accountId, "owner"),
    readContract(c, c.accountId, "agents"),
    readContract(c, c.tokenId, "balance", [addr(c.accountId).toScVal()]),
  ]);
  const agents = [];
  for (const agent of agentsRaw ?? []) {
    const s = await readContract(c, c.guardId, "get_state", [
      addr(c.accountId).toScVal(),
      addr(agent).toScVal(),
    ]);
    agents.push({
      address: agent,
      label:
        agent === c.agentAddress
          ? "procurement-agent"
          : agent === c.writerAddress
            ? "writer-agent"
            : agent.slice(0, 8),
      per_tx_max: s.per_tx_max.toString(),
      period_max: s.period_max.toString(),
      period_ledgers: s.period_ledgers,
      spent_in_window: s.spent_in_window.toString(),
      remaining_in_window: s.remaining_in_window.toString(),
      total_spent: s.total_spent.toString(),
      tx_count: s.tx_count,
      paused: s.paused,
      allowlist_len: s.allowlist_len,
      expires_at_ledger: s.expires_at_ledger,
      current_ledger: s.current_ledger,
      window_resets_in:
        s.period_ledgers - ((s.current_ledger - s.window_start_ledger) % s.period_ledgers),
    });
  }
  return {
    network: "testnet",
    contracts: { account: c.accountId, guard: c.guardId, token: c.tokenId },
    owner,
    balance: balance.toString(),
    agents,
    ledger: agents[0]?.current_ledger ?? null,
  };
}

async function loadReceipts(c, limit = 25) {
  const srv = server(c);
  const latest = await srv.getLatestLedger();
  const start = Math.max(latest.sequence - 8_000, 1);
  const res = await srv.getEvents({
    startLedger: start,
    filters: [{ type: "contract", contractIds: [c.guardId] }],
    limit: 200,
  });
  return res.events
    .map((e) => {
      try {
        const topics = (e.topic ?? []).map((t) => scValToNative(t));
        const value = scValToNative(e.value);
        if (topics[0] !== "payment_guarded") return null;
        return {
          type: "payment",
          tx: e.txHash,
          ledger: e.ledger,
          agent: topics[2],
          label: topics[2] === c.agentAddress ? "procurement-agent" : topics[2] === c.writerAddress ? "writer-agent" : "agent",
          account: topics[1],
          to: value.to,
          toLabel: value.to === c.merchant ? "acme-data.example" : value.to === c.stranger ? "unlisted merchant" : value.to.slice(0, 8),
          amount: value.amount.toString(),
          spent_in_window: value.spent_in_window.toString(),
          remaining_in_window: value.remaining_in_window.toString(),
          period_max: value.period_max.toString(),
          timestamp: Number(value.timestamp),
        };
      } catch {
        return null;
      }
    })
    .filter(Boolean)
    .slice(-limit)
    .reverse();
}

function extractContractError(events = []) {
  let currentFn;
  for (const raw of events) {
    const ev = raw.event ?? raw;
    const body = ev.body?.v0 ?? ev.body ?? {};
    let topics = [];
    try {
      topics = (body.topics ?? []).map((t) => scValToNative(t));
    } catch {
      topics = [];
    }
    if (topics[0] === "fn_call") currentFn = topics[2] ?? currentFn;
    if (topics[0] === "error" && topics[1]?.type === "contract") {
      return { code: topics[1].code, fn: currentFn };
    }
  }
  return null;
}

function describe(sim) {
  const found = extractContractError(sim?.events);
  if (!found) return sim?.error ?? "refused";
  const table = found.fn === "__check_auth" ? ACCOUNT_ERRORS : GUARD_ERRORS;
  return table[found.code] ?? `error ${found.code}`;
}

async function invoke({
  c,
  contractId,
  method,
  args,
  keypair,
  kind,
  allowFailure = false,
}) {
  const srv = server(c);
  const sourceAccount = await srv.getAccount(keypair.publicKey());
  const seq = sourceAccount.sequenceNumber();
  const latest = await srv.getLatestLedger();
  const callOp = new Contract(contractId).call(method, ...args);
  const func = callOp.body.value.hostFunction;

  const tx = new TransactionBuilder(sourceAccount, {
    fee: "1000000",
    networkPassphrase: c.networkPassphrase,
  })
    .addOperation(Operation.invokeHostFunction({ func, auth: [] }))
    .setTimeout(60)
    .build();
  const sim = await srv.simulateTransaction(tx);
  if (rpc.Api.isSimulationError(sim)) throw new Error(describe(sim));

  const signed = [];
  for (const entry of sim.result.auth ?? []) {
    signed.push(
      await authorizeEntry(
        entry,
        async (_preimage, payload) => ({
          signatureScVal: xdr.ScVal.scvVec([
            xdr.ScVal.scvSymbol(kind),
            addr(keypair.publicKey()).toScVal(),
            xdr.ScVal.scvBytes(Buffer.from(keypair.sign(Buffer.from(payload)))),
          ]),
        }),
        latest.sequence + 100,
        c.networkPassphrase,
      ),
    );
  }

  const finalSource = new Account(keypair.publicKey(), seq);
  const withAuth = new TransactionBuilder(finalSource, {
    fee: "1000000",
    networkPassphrase: c.networkPassphrase,
  })
    .addOperation(Operation.invokeHostFunction({ func, auth: signed }))
    .setTimeout(60)
    .build();

  const sim2 = await srv.simulateTransaction(withAuth);
  if (rpc.Api.isSimulationError(sim2)) {
    const reason = describe(sim2);
    if (!allowFailure) return { refused: true, reason };
    const prepared = rpc.assembleTransaction(withAuth, sim).build();
    prepared.sign(keypair);
    const sent = await srv.sendTransaction(prepared);
    const final = await wait(srv, sent.hash);
    return { refused: true, reason, hash: sent.hash ?? null, status: final?.status ?? sent.status };
  }
  const prepared = rpc.assembleTransaction(withAuth, sim2).build();
  prepared.sign(keypair);
  const sent = await srv.sendTransaction(prepared);
  const final = await wait(srv, sent.hash);
  return {
    refused: final?.status === "FAILED",
    reason: final?.status === "FAILED" ? "the policy refused it on chain" : undefined,
    hash: sent.hash ?? null,
    status: final?.status ?? sent.status,
  };
}

/** Wait until a transaction is included (or give up after ~20s). */
async function wait(srv, hash, attempts = 20) {
  if (!hash) return null;
  for (let i = 0; i < attempts; i++) {
    const res = await srv.getTransaction(hash);
    if (res.status === "SUCCESS" || res.status === "FAILED") return res;
    await new Promise((r) => setTimeout(r, 1000));
  }
  return null;
}

const json = (data, status = 200) =>
  new Response(JSON.stringify(data, (k, v) => (typeof v === "bigint" ? v.toString() : v), 2), {
    status,
    headers: { "content-type": "application/json; charset=utf-8", "cache-control": "no-store" },
  });

export default {
  async fetch(request, env) {
    const c = cfg(env);
    const url = new URL(request.url);

    try {
      if (url.pathname === "/api/state") {
        const [state, receipts] = await Promise.all([loadState(c), loadReceipts(c)]);
        return json({ ...state, receipts, merchant: c.merchant });
      }

      if (url.pathname === "/api/demo/pay" && request.method === "POST") {
        const body = await request.json().catch(() => ({}));
        const amount = BigInt(Math.round(Number(body.amount ?? 1) * 1e7));
        const agent = Keypair.fromSecret(env.AGENT_SECRET);
        const res = await invoke({
          c,
          contractId: c.tokenId,
          method: "transfer",
          args: [
            addr(c.accountId).toScVal(),
            addr(c.merchant).toScVal(),
            nativeToScVal(amount, { type: "i128" }),
          ],
          keypair: agent,
          kind: "agent",
          allowFailure: true,
        });
        return json(res);
      }

      if (url.pathname === "/api/demo/unlisted" && request.method === "POST") {
        const agent = Keypair.fromSecret(env.AGENT_SECRET);
        const res = await invoke({
          c,
          contractId: c.tokenId,
          method: "transfer",
          args: [
            addr(c.accountId).toScVal(),
            addr(c.stranger).toScVal(),
            nativeToScVal(10000000n, { type: "i128" }),
          ],
          keypair: agent,
          kind: "agent",
          allowFailure: true,
        });
        return json(res);
      }

      if (url.pathname === "/api/demo/pause" && request.method === "POST") {
        const body = await request.json().catch(() => ({}));
        const owner = Keypair.fromSecret(env.OWNER_SECRET);
        const res = await invoke({
          c,
          contractId: c.accountId,
          method: "set_paused",
          args: [addr(c.agentAddress).toScVal(), nativeToScVal(Boolean(body.paused))],
          keypair: owner,
          kind: "owner",
        });
        return json(res);
      }

      if (url.pathname === "/api/deployments") {
        return json({
          network: "testnet",
          contracts: { account: c.accountId, guard: c.guardId, token: c.tokenId },
          explorer: {
            account: `https://stellar.expert/explorer/testnet/contract/${c.accountId}`,
            guard: `https://stellar.expert/explorer/testnet/contract/${c.guardId}`,
            token: `https://stellar.expert/explorer/testnet/contract/${c.tokenId}`,
          },
          merchant: c.merchant,
        });
      }

      return new Response(PAGE, {
        headers: { "content-type": "text/html; charset=utf-8" },
      });
    } catch (err) {
      return json({ error: err.message }, 500);
    }
  },
};

const PAGE = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Rein — agent spending account</title>
<style>
  :root { color-scheme: dark; --bg:#0b0f14; --card:#121821; --line:#1f2a37; --ink:#e6edf3; --dim:#8b98a9; --ok:#3fb950; --bad:#f85149; --accent:#58a6ff; --warn:#d29922; }
  * { box-sizing: border-box; }
  body { margin:0; background:var(--bg); color:var(--ink); font:15px/1.55 ui-sans-serif,-apple-system,"Segoe UI",Roboto,sans-serif; }
  header { padding:28px 24px 12px; max-width:1080px; margin:0 auto; }
  h1 { font-size:22px; margin:0 0 4px; letter-spacing:-.01em; }
  h1 span { color:var(--accent); }
  .sub { color:var(--dim); font-size:13px; }
  main { max-width:1080px; margin:0 auto; padding:12px 24px 64px; display:grid; gap:16px; }
  .row { display:grid; gap:16px; grid-template-columns:repeat(auto-fit,minmax(300px,1fr)); }
  .card { background:var(--card); border:1px solid var(--line); border-radius:12px; padding:16px 18px; }
  .card h2 { font-size:13px; text-transform:uppercase; letter-spacing:.08em; color:var(--dim); margin:0 0 12px; font-weight:600; }
  .kv { display:flex; justify-content:space-between; gap:12px; padding:3px 0; font-size:14px; }
  .kv b { font-weight:600; font-variant-numeric:tabular-nums; }
  code, .mono { font-family:ui-monospace,SFMono-Regular,Menlo,monospace; font-size:12.5px; }
  a { color:var(--accent); text-decoration:none; }
  .bar { height:8px; background:#1b2430; border-radius:99px; overflow:hidden; margin:10px 0 6px; }
  .bar > i { display:block; height:100%; background:linear-gradient(90deg,#1f6feb,#58a6ff); }
  .pill { display:inline-block; padding:2px 8px; border-radius:99px; font-size:11.5px; border:1px solid var(--line); }
  .pill.ok { color:var(--ok); border-color:#1b3b25; background:#0f1d14; }
  .pill.bad { color:var(--bad); border-color:#4a1d1a; background:#1d0f0e; }
  .pill.warn { color:var(--warn); border-color:#3d2f10; background:#1e1708; }
  button { background:#1b2433; color:var(--ink); border:1px solid var(--line); border-radius:8px; padding:8px 12px; font-size:13px; cursor:pointer; }
  button:hover { border-color:#30415a; background:#212c3d; }
  button.primary { background:#1f6feb; border-color:#1f6feb; }
  button.danger { background:#3d1411; border-color:#4a1d1a; color:#ffb4ae; }
  .actions { display:flex; flex-wrap:wrap; gap:8px; margin-top:12px; }
  table { width:100%; border-collapse:collapse; font-size:13.5px; }
  th { text-align:left; color:var(--dim); font-weight:600; font-size:11.5px; text-transform:uppercase; letter-spacing:.06em; padding:6px 8px 8px; border-bottom:1px solid var(--line); }
  td { padding:7px 8px; border-bottom:1px solid #161e28; font-variant-numeric:tabular-nums; }
  .toast { position:fixed; left:50%; transform:translateX(-50%); bottom:24px; background:#0f1d14; border:1px solid #1b3b25; color:#b7f0c2; padding:10px 16px; border-radius:10px; font-size:13.5px; opacity:0; transition:.2s; pointer-events:none; max-width:90vw; }
  .toast.show { opacity:1; }
  .toast.bad { background:#1d0f0e; border-color:#4a1d1a; color:#ffb4ae; }
  .hint { color:var(--dim); font-size:12.5px; margin-top:8px; }
</style>
</head>
<body>
<header>
  <h1><span>Rein</span> — the spending account your agent can't escape</h1>
  <div class="sub">Per-transaction caps, merchant allowlists and a one-transaction revoke, enforced by a Soroban policy contract inside <code>__check_auth</code>. Everything below is read from Stellar testnet.</div>
</header>
<main>
  <div class="row">
    <section class="card" id="account"></section>
    <section class="card" id="controls"></section>
  </div>
  <section class="card" id="agents"></section>
  <section class="card" id="receipts"></section>
</main>
<div class="toast" id="toast"></div>
<script>
const $ = (id) => document.getElementById(id);
const fmt = (v) => (Number(v) / 1e7).toFixed(2);
const short = (a) => a ? a.slice(0, 6) + "…" + a.slice(-4) : "";
const when = (ts) => new Date(Number(ts) * 1000).toLocaleString();

function toast(msg, bad) {
  const el = $("toast");
  el.textContent = msg;
  el.className = "toast show" + (bad ? " bad" : "");
  setTimeout(() => (el.className = "toast" + (bad ? " bad" : "")), 6000);
}

async function api(path) { const r = await fetch(path); return r.json(); }
async function post(path, body) {
  const r = await fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body || {}) });
  return r.json();
}

function renderAccount(s) {
  const expert = (id) => \`https://stellar.expert/explorer/testnet/contract/\${id}\`;
  $("account").innerHTML = \`
    <h2>Account</h2>
    <div class="kv"><span>balance</span><b>\${fmt(s.balance)} rUSD</b></div>
    <div class="kv"><span>account contract</span><a class="mono" href="\${expert(s.contracts.account)}" target="_blank">\${short(s.contracts.account)}</a></div>
    <div class="kv"><span>policy contract</span><a class="mono" href="\${expert(s.contracts.guard)}" target="_blank">\${short(s.contracts.guard)}</a></div>
    <div class="kv"><span>asset</span><a class="mono" href="\${expert(s.contracts.token)}" target="_blank">\${short(s.contracts.token)}</a></div>
    <div class="kv"><span>owner (Ed25519)</span><span class="mono">\${short(s.owner)}</span></div>
    <div class="kv"><span>ledger</span><b>\${s.ledger ?? "—"}</b></div>
    <div class="hint">The agent cannot change any of this. Only the owner key can, and only through the account contract.</div>\`;
}

function renderAgents(s) {
  if (!s.agents.length) { $("agents").innerHTML = "<h2>Agents</h2><div class='hint'>No agents registered.</div>"; return; }
  $("agents").innerHTML = "<h2>Agents</h2>" + s.agents.map((a) => {
    const used = Number(a.spent_in_window) / Number(a.period_max) * 100;
    return \`
      <div style="padding:10px 0;border-top:1px solid #161e28">
        <div style="display:flex;justify-content:space-between;align-items:center">
          <div><b>\${a.label}</b> <span class="mono" style="color:var(--dim)">\${short(a.address)}</span></div>
          <div>\${a.paused ? '<span class="pill bad">PAUSED</span>' : '<span class="pill ok">ACTIVE</span>'}
          <span class="pill">≤ \${fmt(a.per_tx_max)} / tx</span>
          <span class="pill">\${a.allowlist_len} recipient\${a.allowlist_len === 1 ? "" : "s"}</span></div>
        </div>
        <div class="bar"><i style="width:\${Math.min(used, 100)}%"></i></div>
        <div class="kv" style="color:var(--dim);font-size:12.5px">
          <span>window \${fmt(a.spent_in_window)} / \${fmt(a.period_max)} rUSD · resets in \${a.window_resets_in} ledgers</span>
          <span>\${a.tx_count} payments · \${fmt(a.total_spent)} total</span>
        </div>
      </div>\`;
  }).join("");
}

function renderReceipts(s) {
  if (!s.receipts.length) { $("receipts").innerHTML = "<h2>Receipts</h2><div class='hint'>No payments yet in this range.</div>"; return; }
  $("receipts").innerHTML = \`<h2>Receipts — from <code>PaymentGuarded</code> events</h2>
    <table><thead><tr><th>ledger</th><th>agent</th><th>paid</th><th>to</th><th>window after</th><th>tx</th></tr></thead><tbody>
    \${s.receipts.map((r) => \`<tr>
      <td>\${r.ledger}</td>
      <td>\${r.label}</td>
      <td>\${fmt(r.amount)} rUSD</td>
      <td>\${r.toLabel}</td>
      <td>\${fmt(r.spent_in_window)} / \${fmt(r.period_max)}</td>
      <td><a class="mono" target="_blank" href="https://stellar.expert/explorer/testnet/tx/\${r.tx}">\${short(r.tx)}</a></td>
    </tr>\`).join("")}</tbody></table>
    <div class="hint">Each row is an event the policy contract published while allowing a payment. The agent cannot edit them.</div>\`;
}

function renderControls(s) {
  const agent = s.agents[0];
  $("controls").innerHTML = \`
    <h2>Try it</h2>
    <div class="hint">These buttons sign with the <b>testnet demo agent key</b> (budget-restricted) and the <b>demo owner key</b>. Watch the chain, not the server, decide.</div>
    <div class="actions">
      <button class="primary" onclick="pay(1)">Agent pays 1.00 rUSD</button>
      <button onclick="pay(9)">Agent tries 9.00 (over cap)</button>
      <button onclick="unlisted()">Agent tries unlisted merchant</button>
      <button class="danger" onclick="pause(true)">Revoke agent</button>
      <button onclick="pause(false)">Restore</button>
    </div>
    <div class="hint" id="last"></div>\`;
}

async function pay(amount) {
  const r = await post("/api/demo/pay", { amount });
  if (r.refused) toast("Refused on chain: " + r.reason + (r.hash ? " · tx " + short(r.hash) : ""), true);
  else toast("Paid " + amount.toFixed(2) + " rUSD · tx " + short(r.hash));
  setTimeout(refresh, 2500);
}
async function unlisted() {
  const r = await post("/api/demo/unlisted", {});
  toast(r.refused ? "Refused on chain: " + r.reason : "Paid an unlisted merchant (unexpected)", r.refused);
  setTimeout(refresh, 2500);
}
async function pause(paused) {
  const r = await post("/api/demo/pause", { paused });
  if (r.refused) toast("Refused: " + r.reason, true);
  else toast((paused ? "Agent revoked" : "Agent restored") + " · tx " + short(r.hash));
  setTimeout(refresh, 2500);
}

async function refresh() {
  try {
    const s = await api("/api/state");
    renderAccount(s); renderAgents(s); renderReceipts(s); renderControls(s);
  } catch (e) { toast("Could not load state: " + e.message, true); }
}
refresh();
setInterval(refresh, 20000);
</script>
</body>
</html>`;
