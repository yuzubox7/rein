// Unit tests for the pieces of the CLI that do not need the network:
// argument parsing, ScVal encoding of Rein's signature/params, and turning a
// failed simulation into a readable reason.
import assert from "node:assert/strict";
import { test } from "node:test";
import { scValToNative, xdr } from "@stellar/stellar-sdk";
import { describeSimulation, extractContractError, guardParamsScVal, signatureScVal } from "../src/lib.mjs";

const ACCOUNT = "CCCYKBVUIQ72AIJ2SEFI3LJ3GQNMXSTA6JNIQGMGNNVNIQN4TZW74GP2";
const GUARD = "CCTJZACZBPEUQSCSNJJOJE7FAFHJF65PU2BAKHI5D63SZOGTYGCG5ZOB";
const TOKEN = "CDXDPRNA6QVXPCXF46YHYCMHJGOQY4WA7SE7I4SSV3V2UBGA43V4MY5V";

test("signature ScVal carries kind, signer and the 64-byte signature", () => {
  const sig = Buffer.alloc(64, 7);
  const val = signatureScVal("agent", ACCOUNT, sig);
  const native = scValToNative(val);
  assert.equal(native.length, 3);
  assert.equal(native[0], "agent");
  assert.equal(native[1], ACCOUNT);
  assert.equal(Buffer.from(native[2]).length, 64);
});

test("GuardParams encodes as a sorted struct map (Soroban requires sorting)", () => {
  const val = guardParamsScVal({
    asset: TOKEN,
    perTxMax: 20_000_000n,
    periodMax: 500_000_000n,
    periodLedgers: 17_280,
    expiresAtLedger: 0,
  });
  assert.equal(val.type, "scvMap");
  const native = scValToNative(val);
  assert.equal(native.asset, TOKEN);
  assert.equal(native.per_tx_max, 20_000_000n);
  assert.equal(native.period_max, 500_000_000n);
  assert.equal(native.period_ledgers, 17_280);
  assert.equal(native.expires_at_ledger, 0);
});

function diagnostic(topics, data = xdr.ScVal.scvVoid()) {
  return {
    inSuccessfulContractCall: false,
    event: {
      ext: 0,
      contractId: null,
      type: "diagnostic",
      body: {
        v0: {
          topics,
          data,
        },
      },
    },
  };
}

test("the guard's error code is picked out of the diagnostics", () => {
  const events = [
    diagnostic([
      xdr.ScVal.scvSymbol("fn_call"),
      xdr.ScVal.scvBytes(Buffer.alloc(32)),
      xdr.ScVal.scvSymbol("enforce"),
    ]),
    diagnostic([xdr.ScVal.scvSymbol("error"), xdr.ScVal.scvError(xdr.ScError.sceContract(6))]),
  ];
  const found = extractContractError(events);
  assert.equal(found.code, 6);
  assert.equal(found.fn, "enforce");
});

test("a refused payment reads as a policy decision, not a crash", () => {
  const sim = { error: "HostError: Error(Auth, InvalidAction)", events: [] };
  assert.equal(describeSimulation(sim, { guardId: GUARD, accountId: ACCOUNT }), sim.error);
});
