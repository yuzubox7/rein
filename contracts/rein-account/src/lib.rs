#![no_std]

//! # ReinAccount — a Stellar account whose spending is capped by policy
//!
//! A `ReinAccount` is a custom Soroban account contract (it implements
//! `__check_auth`). It holds the funds and has exactly two kinds of signers:
//!
//! - the **owner**, an Ed25519 key that can change rules, pause an agent and
//!   move funds;
//! - any number of **agents**, Ed25519 keys that may only spend, and only in
//!   the way the `GuardPolicy` contract allows.
//!
//! The account itself is thin: it verifies the Ed25519 signature over the
//! authorization payload, and when the signer is an agent it hands the
//! authorization contexts to `GuardPolicy::enforce` **before** the payment is
//! allowed. Because this happens inside `__check_auth`, a policy rejection
//! makes the transaction fail — there is no server that could be bypassed.
//!
//! ## Signature format
//!
//! `signature` is an `ScVal` vector of three values:
//!
//! ```text
//! [ Symbol("owner" | "agent"), Address(signer), Bytes(64-byte Ed25519 signature) ]
//! ```
//!
//! The signature is over the `signature_payload` the host hands to
//! `__check_auth` (sha256 of the network id and the authorization preimage).
//! `rein` (the CLI) builds exactly this structure.

use soroban_sdk::{
    auth::Context, contract, contractclient, contracterror, contractimpl, contracttype,
    crypto::Hash, panic_with_error, Address, Bytes, BytesN, Env, Symbol, TryFromVal, Val, Vec,
};

const DAY_IN_LEDGERS: u32 = 17_280;
const TTL_THRESHOLD: u32 = 30 * DAY_IN_LEDGERS;
const TTL_EXTEND: u32 = 120 * DAY_IN_LEDGERS;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum AuthError {
    /// The signature value is not `[kind, signer, bytes64]`.
    MalformedSignature = 1,
    /// The signer is not an owner or registered agent of this account.
    UnknownSigner = 2,
    /// A non-owner tried to change the account or its rules.
    NotOwner = 4,
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum AccountError {
    UnknownAgent = 10,
    AgentExists = 11,
}

/// Mirror of `guard_policy::GuardParams` (same XDR layout).
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardParams {
    pub asset: Address,
    pub per_tx_max: i128,
    pub period_max: i128,
    pub period_ledgers: u32,
    pub expires_at_ledger: u32,
}

#[contractclient(name = "GuardClient")]
pub trait GuardInterface {
    fn enforce(env: Env, account: Address, agent: Address, contexts: Vec<Context>);
    fn install(env: Env, account: Address, agent: Address, params: GuardParams);
    fn remove_rule(env: Env, account: Address, agent: Address);
    fn set_paused(env: Env, account: Address, agent: Address, paused: bool);
    fn add_recipient(env: Env, account: Address, agent: Address, recipient: Address);
    fn remove_recipient(env: Env, account: Address, agent: Address, recipient: Address);
    fn reset_window(env: Env, account: Address, agent: Address);
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataKey {
    Owner,
    OwnerKey,
    Guard,
    Agents,
    AgentKey(Address),
}

#[contract]
pub struct ReinAccount;

#[contractimpl]
impl ReinAccount {
    pub fn __constructor(e: Env, owner: Address, owner_key: BytesN<32>, guard: Address) {
        e.storage().instance().set(&DataKey::Owner, &owner);
        e.storage().instance().set(&DataKey::OwnerKey, &owner_key);
        e.storage().instance().set(&DataKey::Guard, &guard);
        e.storage()
            .instance()
            .set(&DataKey::Agents, &Vec::<Address>::new(&e));
    }

    // ----------------------------------------------------------------- views

    pub fn owner(e: Env) -> Address {
        e.storage().instance().get(&DataKey::Owner).unwrap()
    }

    pub fn owner_key(e: Env) -> BytesN<32> {
        e.storage().instance().get(&DataKey::OwnerKey).unwrap()
    }

    pub fn guard(e: Env) -> Address {
        e.storage().instance().get(&DataKey::Guard).unwrap()
    }

    pub fn agents(e: Env) -> Vec<Address> {
        e.storage()
            .instance()
            .get(&DataKey::Agents)
            .unwrap_or_else(|| Vec::new(&e))
    }

    pub fn is_agent(e: Env, agent: Address) -> bool {
        e.storage().persistent().has(&DataKey::AgentKey(agent))
    }

    pub fn agent_key(e: Env, agent: Address) -> Option<BytesN<32>> {
        e.storage().persistent().get(&DataKey::AgentKey(agent))
    }

    // ------------------------------------------------------------ owner ops

    /// Register an agent key and install its spending rule.
    pub fn add_agent(e: Env, agent: Address, agent_key: BytesN<32>, params: GuardParams) {
        Self::require_owner(&e);
        if e.storage()
            .persistent()
            .has(&DataKey::AgentKey(agent.clone()))
        {
            panic_with_error!(&e, AccountError::AgentExists)
        }
        e.storage()
            .persistent()
            .set(&DataKey::AgentKey(agent.clone()), &agent_key);
        e.storage().persistent().extend_ttl(
            &DataKey::AgentKey(agent.clone()),
            TTL_THRESHOLD,
            TTL_EXTEND,
        );

        let mut list = Self::agents(e.clone());
        if !list.contains(agent.clone()) {
            list.push_back(agent.clone());
        }
        e.storage().instance().set(&DataKey::Agents, &list);

        Self::guard_client(&e).install(&e.current_contract_address(), &agent, &params);
    }

    /// Remove an agent: its key and its rule are deleted, so it can never
    /// spend again.
    pub fn remove_agent(e: Env, agent: Address) {
        Self::require_owner(&e);
        Self::must_be_agent(&e, &agent);
        Self::guard_client(&e).remove_rule(&e.current_contract_address(), &agent);

        e.storage()
            .persistent()
            .remove(&DataKey::AgentKey(agent.clone()));
        let list = Self::agents(e.clone());
        let mut next = Vec::<Address>::new(&e);
        for item in list.iter() {
            if item != agent {
                next.push_back(item);
            }
        }
        e.storage().instance().set(&DataKey::Agents, &next);
    }

    /// Change caps, asset, period or expiry of an agent's rule.
    pub fn set_rule(e: Env, agent: Address, params: GuardParams) {
        Self::require_owner(&e);
        Self::must_be_agent(&e, &agent);
        Self::guard_client(&e).install(&e.current_contract_address(), &agent, &params);
    }

    /// The kill switch: pause (or resume) one agent.
    pub fn set_paused(e: Env, agent: Address, paused: bool) {
        Self::require_owner(&e);
        Self::must_be_agent(&e, &agent);
        Self::guard_client(&e).set_paused(&e.current_contract_address(), &agent, &paused);
    }

    /// Allow `recipient` to receive this agent's payments.
    pub fn add_recipient(e: Env, agent: Address, recipient: Address) {
        Self::require_owner(&e);
        Self::must_be_agent(&e, &agent);
        Self::guard_client(&e).add_recipient(&e.current_contract_address(), &agent, &recipient);
    }

    /// Stop `recipient` from receiving this agent's payments.
    pub fn remove_recipient(e: Env, agent: Address, recipient: Address) {
        Self::require_owner(&e);
        Self::must_be_agent(&e, &agent);
        Self::guard_client(&e).remove_recipient(&e.current_contract_address(), &agent, &recipient);
    }

    /// Start a fresh budget window for one agent.
    pub fn reset_window(e: Env, agent: Address) {
        Self::require_owner(&e);
        Self::must_be_agent(&e, &agent);
        Self::guard_client(&e).reset_window(&e.current_contract_address(), &agent);
    }

    // ----------------------------------------------------------- auth check

    /// Called by the host whenever this account's authorization is required.
    pub fn __check_auth(
        e: Env,
        signature_payload: Hash<32>,
        signature: Val,
        auth_contexts: Vec<Context>,
    ) -> Result<(), AuthError> {
        Self::check_auth(e, signature_payload.to_bytes(), signature, auth_contexts)
    }

    /// The same check `__check_auth` performs, exposed so it can be exercised
    /// directly (unit tests, `rein` dry runs). Calling it changes no state and
    /// grants no authority: it only verifies a signature and, for agent
    /// signatures, asks the policy whether the contexts would be allowed.
    pub fn check_auth(
        e: Env,
        signature_payload: BytesN<32>,
        signature: Val,
        auth_contexts: Vec<Context>,
    ) -> Result<(), AuthError> {
        let (is_owner, signer) = Self::verify(&e, &signature_payload, &signature)?;
        if is_owner {
            return Ok(());
        }
        // An agent signature may only authorize what the policy allows.
        Self::guard_client(&e).enforce(&e.current_contract_address(), &signer, &auth_contexts);
        Ok(())
    }

    // ------------------------------------------------------------ internals

    fn verify(
        e: &Env,
        payload: &BytesN<32>,
        signature: &Val,
    ) -> Result<(bool, Address), AuthError> {
        let parts = match Vec::<Val>::try_from_val(e, signature) {
            Ok(v) => v,
            Err(_) => return Err(AuthError::MalformedSignature),
        };
        if parts.len() != 3 {
            return Err(AuthError::MalformedSignature);
        }
        let kind = match Symbol::try_from_val(e, &parts.get(0).unwrap()) {
            Ok(v) => v,
            Err(_) => return Err(AuthError::MalformedSignature),
        };
        let who = match Address::try_from_val(e, &parts.get(1).unwrap()) {
            Ok(v) => v,
            Err(_) => return Err(AuthError::MalformedSignature),
        };
        let raw = match Bytes::try_from_val(e, &parts.get(2).unwrap()) {
            Ok(v) => v,
            Err(_) => return Err(AuthError::MalformedSignature),
        };
        let sig = match BytesN::<64>::try_from(raw) {
            Ok(v) => v,
            Err(_) => return Err(AuthError::MalformedSignature),
        };
        let message: Bytes = payload.into();

        let owner_kind = Symbol::new(e, "owner");
        let agent_kind = Symbol::new(e, "agent");
        if kind == owner_kind {
            let owner: Address = e.storage().instance().get(&DataKey::Owner).unwrap();
            let owner_key: BytesN<32> = e.storage().instance().get(&DataKey::OwnerKey).unwrap();
            if who != owner {
                return Err(AuthError::UnknownSigner);
            }
            // Panics (and fails the authorization) when the signature is
            // wrong.
            e.crypto().ed25519_verify(&owner_key, &message, &sig);
            Ok((true, owner))
        } else if kind == agent_kind {
            let key: BytesN<32> = match e
                .storage()
                .persistent()
                .get(&DataKey::AgentKey(who.clone()))
            {
                Some(k) => {
                    e.storage().persistent().extend_ttl(
                        &DataKey::AgentKey(who.clone()),
                        TTL_THRESHOLD,
                        TTL_EXTEND,
                    );
                    k
                }
                None => return Err(AuthError::UnknownSigner),
            };
            e.crypto().ed25519_verify(&key, &message, &sig);
            Ok((false, who))
        } else {
            Err(AuthError::MalformedSignature)
        }
    }

    fn require_owner(e: &Env) {
        // The account authorizes through `__check_auth`; admin calls that
        // arrive with an agent signature are rejected there because the guard
        // only allows transfers.
        e.current_contract_address().require_auth();
    }

    fn must_be_agent(e: &Env, agent: &Address) {
        if !e
            .storage()
            .persistent()
            .has(&DataKey::AgentKey(agent.clone()))
        {
            panic_with_error!(e, AccountError::UnknownAgent)
        }
    }

    fn guard_client(e: &Env) -> GuardClient<'_> {
        let guard: Address = e.storage().instance().get(&DataKey::Guard).unwrap();
        GuardClient::new(e, &guard)
    }
}

mod test;
