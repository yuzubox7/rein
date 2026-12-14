#![no_std]

//! # TestToken — a mintable SEP-41-shaped token for testnet demos
//!
//! Rein's policy is asset-agnostic: it works with USDC, any SEP-41 token or
//! the native XLM SAC. For the testnet demo we deploy our own 7-decimal token
//! so anyone can mint themselves a starting balance and replay the demo
//! without hunting for a faucet. It is **not** an audited token and must not be
//! used with real value.

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, panic_with_error, Address, Env, String,
};

const DAY_IN_LEDGERS: u32 = 17_280;
const TTL_THRESHOLD: u32 = 30 * DAY_IN_LEDGERS;
const TTL_EXTEND: u32 = 120 * DAY_IN_LEDGERS;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum TokenError {
    NotAdmin = 1,
    InsufficientBalance = 2,
    InvalidAmount = 3,
    NotInitialized = 4,
    Unsupported = 5,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataKey {
    Admin,
    Name,
    Symbol,
    Decimals,
    TotalSupply,
    Balance(Address),
}

#[contract]
pub struct TestToken;

#[contractimpl]
impl TestToken {
    pub fn __constructor(e: Env, admin: Address, name: String, symbol: String, decimals: u32) {
        e.storage().instance().set(&DataKey::Admin, &admin);
        e.storage().instance().set(&DataKey::Name, &name);
        e.storage().instance().set(&DataKey::Symbol, &symbol);
        e.storage().instance().set(&DataKey::Decimals, &decimals);
        e.storage().instance().set(&DataKey::TotalSupply, &0i128);
    }

    /// Mint `amount` to `to`. Admin only.
    pub fn mint(e: Env, to: Address, amount: i128) {
        let admin: Address = e.storage().instance().get(&DataKey::Admin).unwrap();
        admin.require_auth();
        if amount <= 0 {
            panic_with_error!(&e, TokenError::InvalidAmount)
        }
        let key = DataKey::Balance(to.clone());
        let balance: i128 = e.storage().persistent().get(&key).unwrap_or(0);
        e.storage().persistent().set(&key, &(balance + amount));
        e.storage()
            .persistent()
            .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND);
        let supply: i128 = e.storage().instance().get(&DataKey::TotalSupply).unwrap();
        e.storage()
            .instance()
            .set(&DataKey::TotalSupply, &(supply + amount));
    }

    /// SEP-41 `transfer`: moves `amount` from `from` to `to`. `from` must
    /// authorize the call.
    pub fn transfer(e: Env, from: Address, to: Address, amount: i128) {
        from.require_auth();
        if amount <= 0 {
            panic_with_error!(&e, TokenError::InvalidAmount)
        }
        let from_key = DataKey::Balance(from.clone());
        let from_balance: i128 = e.storage().persistent().get(&from_key).unwrap_or(0);
        if from_balance < amount {
            panic_with_error!(&e, TokenError::InsufficientBalance)
        }
        e.storage()
            .persistent()
            .set(&from_key, &(from_balance - amount));
        e.storage()
            .persistent()
            .extend_ttl(&from_key, TTL_THRESHOLD, TTL_EXTEND);

        let to_key = DataKey::Balance(to.clone());
        let to_balance: i128 = e.storage().persistent().get(&to_key).unwrap_or(0);
        e.storage()
            .persistent()
            .set(&to_key, &(to_balance + amount));
        e.storage()
            .persistent()
            .extend_ttl(&to_key, TTL_THRESHOLD, TTL_EXTEND);
    }

    pub fn balance(e: Env, id: Address) -> i128 {
        let key = DataKey::Balance(id);
        e.storage().persistent().get(&key).unwrap_or(0)
    }

    pub fn total_supply(e: Env) -> i128 {
        e.storage()
            .instance()
            .get(&DataKey::TotalSupply)
            .unwrap_or(0)
    }

    pub fn decimals(e: Env) -> u32 {
        e.storage().instance().get(&DataKey::Decimals).unwrap_or(7)
    }

    pub fn name(e: Env) -> String {
        e.storage()
            .instance()
            .get(&DataKey::Name)
            .unwrap_or_else(|| String::from_str(&e, "Rein Test Dollar"))
    }

    pub fn symbol(e: Env) -> String {
        e.storage()
            .instance()
            .get(&DataKey::Symbol)
            .unwrap_or_else(|| String::from_str(&e, "rUSD"))
    }
}

mod test;
