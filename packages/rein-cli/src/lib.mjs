// Shared helpers for talking to Rein's contracts on Stellar testnet.
import {
  Address,
  Contract,
  Keypair,
  Networks,
  Operation,
  Account,
  TransactionBuilder,
  authorizeEntry,
  contract,
  nativeToScVal,
  rpc,
  scValToNative,
  xdr,
} from "@stellar/stellar-sdk";

export const LEDGERS_PER_DAY = 17_280;
export const LEDGERS_PER_HOUR = 720;

export function config(overrides = {}) {
  return {
    rpcUrl: process.env.RPC_URL ?? "https://soroban-testnet.stellar.org",
    networkPassphrase: process.env.NETWORK_PASSPHRASE ?? Networks.TESTNET,
    guardId: process.env.GUARD_ID,
    accountId: process.env.ACCOUNT_ID,
    tokenId: process.env.TOKEN_ID,
    ...overrides,
  };
}

export function server(cfg = config()) {
  return new rpc.Server(cfg.rpcUrl, { allowHttp: false });
}

export const addr = (v) => Address.fromString(v);

/** Build an ScVal map (struct) from already-encoded field values. */
export const scMap = (obj) =>
  xdr.ScVal.scvMap(
    Object.entries(obj)
      // Soroban structs are XDR maps, which must be sorted by field name.
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
      .map(([key, val]) => new xdr.ScMapEntry({ key: xdr.ScVal.scvSymbol(key), val })),
  );

/** `GuardParams` in the layout both contracts use. */
export const guardParamsScVal = ({
  asset,
  perTxMax,
  periodMax,
  periodLedgers,
  expiresAtLedger = 0,
}) =>
  scMap({
    asset: addr(asset).toScVal(),
    per_tx_max: nativeToScVal(BigInt(perTxMax), { type: "i128" }),
    period_max: nativeToScVal(BigInt(periodMax), { type: "i128" }),
    period_ledgers: nativeToScVal(Number(periodLedgers), { type: "u32" }),
    expires_at_ledger: nativeToScVal(Number(expiresAtLedger), { type: "u32" }),
  });

/** Signature ScVal understood by ReinAccount: [kind, signer, bytes64]. */
export function signatureScVal(kind, signer, signature) {
  return xdr.ScVal.scvVec([
    xdr.ScVal.scvSymbol(kind),
    addr(signer).toScVal(),
    xdr.ScVal.scvBytes(Buffer.from(signature)),
  ]);
}

/**
 * Sign one authorization entry with a Rein signer.
 *
 * `kind` is "owner" or "agent"; the account verifies the Ed25519 signature
 * against the key it stores for that role and then consults the policy.
 */
export async function signEntry(entry, { kind, keypair, address }, cfg, validUntilLedger) {
  // The SDK hands back `sorobanCredentialsAddressV2` entries for accounts; it
  // knows how to apply the signature to the right node, so we only supply the
  // signature value.
  return authorizeEntry(
    entry,
    async (_preimage, payload) => ({
      signatureScVal: signatureScVal(kind, address, keypair.sign(Buffer.from(payload))),
    }),
    validUntilLedger,
    cfg.networkPassphrase,
  );
}

/** Read a contract getter through simulation (no signature, no fee). */
export async function readContract(contractId, method, args = [], cfg = config()) {
  const srv = server(cfg);
  const dummy = Keypair.random();
  const source = new Account(dummy.publicKey(), "0");
  const tx = new TransactionBuilder(source, {
    fee: "100",
    networkPassphrase: cfg.networkPassphrase,
  })
    .addOperation(new Contract(contractId).call(method, ...args))
    .setTimeout(30)
    .build();
  const sim = await srv.simulateTransaction(tx);
  if (rpc.Api.isSimulationError(sim)) {
    throw new Error(`${method} simulation failed: ${sim.error}`);
  }
  return sim.result?.retval ? scValToNative(sim.result.retval) : undefined;
}

export async function guardState(account, agent, cfg = config()) {
  return readContract(
    cfg.guardId,
    "get_state",
    [addr(account).toScVal(), addr(agent).toScVal()],
    cfg,
  );
}

export async function guardParams(account, agent, cfg = config()) {
  return readContract(
    cfg.guardId,
    "get_params",
    [addr(account).toScVal(), addr(agent).toScVal()],
    cfg,
  );
}

export async function accountInfo(account = config().accountId, cfg = config()) {
  const [owner, guard, agents] = await Promise.all([
    readContract(account, "owner", [], cfg),
    readContract(account, "guard", [], cfg),
    readContract(account, "agents", [], cfg),
  ]);
  return { owner, guard, agents: agents ?? [] };
}

export async function tokenBalance(id, cfg = config()) {
  return readContract(cfg.tokenId, "balance", [addr(id).toScVal()], cfg);
}

/**
 * Invoke a contract method that needs custom authorization (owner or agent
 * signature for the Rein account), then submit it.
 *
 * The whole point of the flow below: simulate to learn which auth entries the
 * network wants, sign those entries with the Rein signature format, re-simulate
 * so the policy actually runs (and resource limits are honest), then submit.
 */
export async function invokeSigned({
  contractId,
  method,
  args = [],
  signer, // { kind, secret }
  cfg = config(),
  sourceSecret, // who pays the fee; defaults to the signer
  allowFailure = false, // put a refused payment on chain anyway, to get its hash
}) {
  const srv = server(cfg);
  const keypair = Keypair.fromSecret(signer.secret);
  const source = sourceSecret ? Keypair.fromSecret(sourceSecret) : keypair;
  const sourceAccount = await srv.getAccount(source.publicKey());
  const sourceSeq = sourceAccount.sequenceNumber();
  const latest = await srv.getLatestLedger();
  const validUntil = latest.sequence + 100;

  const callOp = new Contract(contractId).call(method, ...args);
  const func = callOp.body.value.hostFunction;
  const base = new TransactionBuilder(sourceAccount, {
    fee: "1000000",
    networkPassphrase: cfg.networkPassphrase,
  })
    .addOperation(Operation.invokeHostFunction({ func, auth: [] }))
    .setTimeout(60)
    .build();

  // 1. Learn which authorization entries the network wants.
  const sim = await srv.simulateTransaction(base);
  if (rpc.Api.isSimulationError(sim)) {
    const err = new Error(describeSimulation(sim, cfg));
    err.simulation = sim;
    throw err;
  }
  const wanted = sim.result?.auth ?? [];
  if (wanted.length === 0) {
    throw new Error("the network did not ask for authorization; nothing to sign");
  }

  // 2. Sign them with the Rein signature format.
  const signed = [];
  for (const entry of wanted) {
    signed.push(
      await signEntry(
        entry,
        { kind: signer.kind, keypair, address: keypair.publicKey() },
        cfg,
        validUntil,
      ),
    );
  }

  // 3. Re-simulate *with* the signatures: this is where the policy runs.
  //    `sourceAccount` was already bumped by the first simulation tx, so use a
  //    fresh snapshot to keep the sequence number at current + 1.
  const finalSource = new Account(source.publicKey(), sourceSeq);
  const withAuth = new TransactionBuilder(finalSource, {
    fee: "1000000",
    networkPassphrase: cfg.networkPassphrase,
  })
    .addOperation(Operation.invokeHostFunction({ func, auth: signed }))
    .setTimeout(60)
    .build();

  const sim2 = await srv.simulateTransaction(withAuth);
  if (rpc.Api.isSimulationError(sim2)) {
    const reason = describeSimulation(sim2, cfg);
    if (!allowFailure) {
      const err = new Error(reason);
      err.refused = true;
      err.simulation = sim2;
      throw err;
    }
    // Submit anyway: the payment fails on chain, which is the evidence we want.
    const prepared = rpc.assembleTransaction(withAuth, sim).build();
    prepared.sign(source);
    const sent = await srv.sendTransaction(prepared);
    // Wait for the network to include it: the failure itself is the evidence.
    let final = null;
    if (sent.hash) {
      try {
        final = await pollTransaction(srv, sent.hash, 30);
      } catch {
        final = null;
      }
    }
    return {
      refused: true,
      reason,
      hash: sent.hash ?? null,
      status: final?.status ?? sent.status,
      ledger: final?.ledger ?? null,
      errorResult: sent.errorResult ?? null,
    };
  }

  const prepared = rpc.assembleTransaction(withAuth, sim2).build();
  prepared.sign(source);
  const result = await submit(srv, prepared);
  if (result.status !== "SUCCESS") {
    const err = new Error(`transaction ${result.hash} failed: ${result.status}`);
    err.hash = result.hash;
    err.result = result.result;
    throw err;
  }
  return result;
}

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

const ACCOUNT_ERRORS = {
  1: "MalformedSignature",
  2: "UnknownSigner",
  4: "NotOwner",
  10: "UnknownAgent",
  11: "AgentExists",
};

/** Pull the innermost contract error out of a simulation's diagnostics. */
export function extractContractError(events = []) {
  let currentFn;
  for (const raw of events) {
    const ev = raw.event ?? raw;
    const body = ev.body?.v0 ?? ev.body ?? {};
    const topics = (body.topics ?? []).map((t) => {
      try {
        return scValToNative(t);
      } catch {
        return null;
      }
    });
    const head = topics[0];
    if (head === "fn_call") currentFn = topics[2] ?? currentFn;
    if (head === "error" && topics[1]?.type === "contract") {
      return { code: topics[1].code, fn: currentFn };
    }
  }
  return null;
}

/** Human-readable reason for a failed simulation. */
export function describeSimulation(sim, cfg = config()) {
  const raw = sim?.error ?? "simulation failed";
  const direct = /Error\(Contract, #(\d+)\)/.exec(raw)?.[1];
  const found = direct ? { code: Number(direct), fn: undefined } : extractContractError(sim?.events);
  if (!found) return raw;
  const { code, fn } = found;
  const table = fn === "__check_auth" || fn === "check_auth" ? ACCOUNT_ERRORS : GUARD_ERRORS;
  const name = table[code] ?? GUARD_ERRORS[code] ?? ACCOUNT_ERRORS[code] ?? `error ${code}`;
  if (fn === "enforce") return `GuardPolicy refused the payment: ${name}`;
  if (fn === "__check_auth") return `ReinAccount refused the authorization: ${name}`;
  return `refused on chain: ${name}`;
}

/**
 * Invoke a contract method authorized by the paying account itself (the
 * classic path: the envelope signature covers the source account's auth
 * entry). Used for the demo token's `mint`.
 */
export async function invokeBasic({ contractId, method, args = [], sourceSecret, cfg = config() }) {
  const srv = server(cfg);
  const source = Keypair.fromSecret(sourceSecret);
  const sourceAccount = await srv.getAccount(source.publicKey());
  const tx = new TransactionBuilder(sourceAccount, {
    fee: "1000000",
    networkPassphrase: cfg.networkPassphrase,
  })
    .addOperation(new Contract(contractId).call(method, ...args))
    .setTimeout(60)
    .build();
  const prepared = await srv.prepareTransaction(tx);
  prepared.sign(source);
  return submit(srv, prepared);
}

/** Submit a signed transaction and wait for its result. */
export async function submit(srv, tx) {
  const sent = await srv.sendTransaction(tx);
  if (sent.status === "ERROR") {
    const err = new Error(`submit failed: ${JSON.stringify(sent.errorResult?.result?.() ?? sent)}`);
    err.status = sent.status;
    throw err;
  }
  const hash = sent.hash;
  const final = await pollTransaction(srv, hash);
  return { hash, status: final.status, result: final };
}

async function pollTransaction(srv, hash, attempts = 30) {
  for (let i = 0; i < attempts; i++) {
    const res = await srv.getTransaction(hash);
    if (res.status !== "NOT_FOUND") return res;
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new Error(`transaction ${hash} was not found after ${attempts}s`);
}

/** Pull the guard's receipt events (the on-chain half of a receipt). */
export async function receipts({ fromLedger, cfg = config(), limit = 200 } = {}) {
  const srv = server(cfg);
  let start = fromLedger;
  if (!start) {
    const latest = await srv.getLatestLedger();
    start = Math.max(latest.sequence - 9_000, 1);
  }
  const events = [];
  let cursor;
  for (;;) {
    const res = await srv.getEvents({
      startLedger: cursor ? undefined : start,
      cursor,
      filters: [{ type: "contract", contractIds: [cfg.guardId] }],
      limit,
    });
    events.push(...res.events);
    if (!res.cursor || res.events.length === 0) break;
    cursor = res.cursor;
    if (events.length >= limit) break;
  }
  return events
    .map((e) => {
      try {
        const topics = (e.topic ?? []).map((t) => scValToNative(t));
        const value = scValToNative(e.value);
        const kind = topics[0];
        const out = {
          txHash: e.txHash,
          ledger: e.ledger,
          contractId: e.contractId,
          type: kind,
          topics,
          ...(typeof value === "object" && value !== null ? value : { value }),
        };
        // `smart_account` and `agent` are topics of PaymentGuarded, so fill
        // them from the topic list when they are not in the body.
        if (kind === "payment_guarded") {
          out.smart_account = topics[1];
          out.agent = topics[2];
        }
        return out;
      } catch {
        return null;
      }
    })
    .filter(Boolean);
}

export { scValToNative, nativeToScVal, xdr, contract, Address, Keypair };
