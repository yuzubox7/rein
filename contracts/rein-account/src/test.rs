#![cfg(test)]

extern crate std;

use std::panic::{catch_unwind, AssertUnwindSafe};

use super::*;
use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use soroban_sdk::{
    auth::ContractContext, testutils::Address as _, vec, Address, Env, IntoVal, Symbol,
};

use guard_policy::{GuardPolicy, GuardPolicyClient};

/// Deploy the real guard policy next to the account, so the tests exercise the
/// actual cross-contract call used on-chain.
struct T {
    env: Env,
    account: Address,
    owner: Address,
    owner_key: SigningKey,
    agent: Address,
    agent_key: SigningKey,
    token: Address,
    merchant: Address,
    guard: Address,
}

impl T {
    fn account_client(&self) -> ReinAccountClient<'_> {
        ReinAccountClient::new(&self.env, &self.account)
    }
    fn guard_client(&self) -> GuardPolicyClient<'_> {
        GuardPolicyClient::new(&self.env, &self.guard)
    }
}

fn keypair(env: &Env) -> (Address, SigningKey) {
    let sk = SigningKey::generate(&mut OsRng);
    // A G-address is derived from the same 32-byte key by the client; here the
    // tests only need a distinct address value, so generate one and keep the
    // key beside it.
    (Address::generate(env), sk)
}

fn setup() -> T {
    let env = Env::default();
    env.mock_all_auths();
    let guard = env.register(GuardPolicy, ());
    let (owner, owner_key) = keypair(&env);
    let (agent, agent_key) = keypair(&env);

    let account = env.register(
        ReinAccount,
        (
            owner.clone(),
            BytesN::<32>::from_array(&env, &owner_key.verifying_key().to_bytes()),
            guard.clone(),
        ),
    );

    T {
        account,
        owner,
        owner_key,
        agent,
        agent_key,
        token: Address::generate(&env),
        merchant: Address::generate(&env),
        guard,
        env,
    }
}

fn params(t: &T) -> GuardParams {
    GuardParams {
        asset: t.token.clone(),
        per_tx_max: 500,
        period_max: 1_000,
        period_ledgers: 100,
        expires_at_ledger: 0,
    }
}

fn signature_scval(env: &Env, kind: &str, signer: &Address, sig: &[u8; 64]) -> Val {
    let parts: Vec<Val> = vec![
        env,
        Symbol::new(env, kind).into_val(env),
        signer.clone().into_val(env),
        Bytes::from_slice(env, sig).into_val(env),
    ];
    parts.into_val(env)
}

fn transfer_context(t: &T, amount: i128) -> Vec<Context> {
    let args = vec![
        &t.env,
        t.account.clone().into_val(&t.env),
        t.merchant.clone().into_val(&t.env),
        amount.into_val(&t.env),
    ];
    vec![
        &t.env,
        Context::Contract(ContractContext {
            contract: t.token.clone(),
            fn_name: soroban_sdk::symbol_short!("transfer"),
            args,
        }),
    ]
}

fn payload(byte: u8) -> [u8; 32] {
    [byte; 32]
}

/// `__check_auth` is called by the host, not by the generated client, so the
/// tests invoke it by name and report whether it panicked.
fn check_ok(t: &T, p: &[u8; 32], signature: &Val, contexts: &Vec<Context>) -> bool {
    let payload = BytesN::<32>::from_array(&t.env, p);
    let c = t.account_client();
    catch_unwind(AssertUnwindSafe(|| {
        c.check_auth(&payload, signature, contexts);
    }))
    .is_ok()
}

fn check_fails(t: &T, p: &[u8; 32], signature: &Val, contexts: &Vec<Context>) -> bool {
    !check_ok(t, p, signature, contexts)
}

#[test]
fn constructor_sets_owner_and_guard() {
    let t = setup();
    let c = t.account_client();
    assert_eq!(c.owner(), t.owner);
    assert_eq!(c.guard(), t.guard);
    assert!(c.agents().is_empty());
    assert!(!c.is_agent(&t.agent));
}

#[test]
fn owner_can_add_and_remove_agents() {
    let t = setup();
    let c = t.account_client();
    let key = BytesN::<32>::from_array(&t.env, &t.agent_key.verifying_key().to_bytes());
    c.add_agent(&t.agent, &key, &params(&t));

    assert!(c.is_agent(&t.agent));
    assert_eq!(c.agents(), vec![&t.env, t.agent.clone()]);
    let state = t.guard_client().get_state(&t.account, &t.agent);
    assert_eq!(state.per_tx_max, 500);
    assert_eq!(state.asset, t.token);

    c.remove_agent(&t.agent);
    assert!(!c.is_agent(&t.agent));
    assert!(!t.guard_client().has_rule(&t.account, &t.agent));
}

#[test]
fn adding_the_same_agent_twice_fails() {
    let t = setup();
    let c = t.account_client();
    let key = BytesN::<32>::from_array(&t.env, &t.agent_key.verifying_key().to_bytes());
    c.add_agent(&t.agent, &key, &params(&t));
    let err = c
        .try_add_agent(&t.agent, &key, &params(&t))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, AccountError::AgentExists.into());
}

#[test]
fn owner_signature_is_accepted() {
    let t = setup();
    let p = payload(7);
    use ed25519_dalek::Signer;
    let sig = t.owner_key.sign(&p).to_bytes();
    let signature = signature_scval(&t.env, "owner", &t.owner, &sig);
    assert!(check_ok(&t, &p, &signature, &Vec::new(&t.env)));
}

#[test]
fn agent_signature_is_accepted_when_the_policy_allows_it() {
    let t = setup();
    let c = t.account_client();
    let key = BytesN::<32>::from_array(&t.env, &t.agent_key.verifying_key().to_bytes());
    c.add_agent(&t.agent, &key, &params(&t));
    c.add_recipient(&t.agent, &t.merchant);

    let p = payload(9);
    use ed25519_dalek::Signer;
    let sig = t.agent_key.sign(&p).to_bytes();
    let signature = signature_scval(&t.env, "agent", &t.agent, &sig);
    assert!(check_ok(&t, &p, &signature, &transfer_context(&t, 400)));
    let state = t.guard_client().get_state(&t.account, &t.agent);
    assert_eq!(state.spent_in_window, 400);
}

#[test]
fn agent_signature_is_rejected_over_the_cap() {
    let t = setup();
    let c = t.account_client();
    let key = BytesN::<32>::from_array(&t.env, &t.agent_key.verifying_key().to_bytes());
    c.add_agent(&t.agent, &key, &params(&t));
    c.add_recipient(&t.agent, &t.merchant);

    let p = payload(9);
    use ed25519_dalek::Signer;
    let sig = t.agent_key.sign(&p).to_bytes();
    let signature = signature_scval(&t.env, "agent", &t.agent, &sig);
    assert!(check_fails(&t, &p, &signature, &transfer_context(&t, 501)));
    assert_eq!(
        t.guard_client()
            .get_state(&t.account, &t.agent)
            .spent_in_window,
        0
    );
}

#[test]
fn an_agent_cannot_use_its_signature_for_admin_calls() {
    let t = setup();
    let c = t.account_client();
    let key = BytesN::<32>::from_array(&t.env, &t.agent_key.verifying_key().to_bytes());
    c.add_agent(&t.agent, &key, &params(&t));
    c.add_recipient(&t.agent, &t.merchant);

    // The agent tries to authorize `remove_agent` on itself by handing its own
    // signature to the account: the guard only allows token transfers, so the
    // call is refused.
    let p = payload(3);
    use ed25519_dalek::Signer;
    let sig = t.agent_key.sign(&p).to_bytes();
    let signature = signature_scval(&t.env, "agent", &t.agent, &sig);
    let admin_ctx = vec![
        &t.env,
        Context::Contract(ContractContext {
            contract: t.account.clone(),
            fn_name: soroban_sdk::symbol_short!("remove_a"),
            args: vec![&t.env, t.agent.clone().into_val(&t.env)],
        }),
    ];
    assert!(check_fails(&t, &p, &signature, &admin_ctx));
}

#[test]
fn unknown_signers_are_rejected() {
    let t = setup();
    let p = payload(1);
    use ed25519_dalek::Signer;
    let stranger = SigningKey::generate(&mut OsRng);
    let sig = stranger.sign(&p).to_bytes();
    let signature = signature_scval(&t.env, "agent", &t.agent, &sig);
    assert!(check_fails(&t, &p, &signature, &Vec::new(&t.env)));
}

#[test]
fn malformed_signatures_are_rejected() {
    let t = setup();
    let p = payload(1);
    let sym: Val = Symbol::new(&t.env, "owner").into_val(&t.env);
    let only_one: Val = vec![&t.env, sym].into_val(&t.env);
    assert!(check_fails(&t, &p, &only_one, &Vec::new(&t.env)));
}

#[test]
fn a_wrong_signature_fails_verification() {
    let t = setup();
    let p = payload(5);
    let bogus = [0u8; 64];
    let signature = signature_scval(&t.env, "owner", &t.owner, &bogus);
    assert!(check_fails(&t, &p, &signature, &Vec::new(&t.env)));
}

#[test]
fn paused_agents_cannot_spend() {
    let t = setup();
    let c = t.account_client();
    let key = BytesN::<32>::from_array(&t.env, &t.agent_key.verifying_key().to_bytes());
    c.add_agent(&t.agent, &key, &params(&t));
    c.add_recipient(&t.agent, &t.merchant);
    c.set_paused(&t.agent, &true);

    let p = payload(2);
    use ed25519_dalek::Signer;
    let sig = t.agent_key.sign(&p).to_bytes();
    let signature = signature_scval(&t.env, "agent", &t.agent, &sig);
    assert!(check_fails(&t, &p, &signature, &transfer_context(&t, 10)));
}
