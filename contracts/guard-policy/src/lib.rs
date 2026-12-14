#![no_std]

//! # GuardPolicy — on-chain spending rules for agent accounts
//!
//! `GuardPolicy` stores one rule per `(smart_account, agent)` pair and is the
//! contract that decides whether a payment an agent tried to authorize is
//! allowed. It is called from `ReinAccount::__check_auth`, i.e. while the
//! network is checking the account's signature, so a rejection means the
//! transaction never executes. There is no backend in the path: if this
//! contract says no, the money does not move.
//!
//! ## What a rule can express
//!
//! - `asset` — the only SEP-41 token the agent may move, and the only contract
//!   it may call.
//! - `per_tx_max` — ceiling for a single transfer.
//! - `period_max` / `period_ledgers` — ceiling for a fixed window (a "daily
//!   budget" is `period_ledgers = 17_280`, about one day at 5s per ledger).
//! - `expires_at_ledger` — the rule stops working on its own; `0` means never.
//! - a recipient allowlist — empty allowlist means the agent can pay nobody.
//! - `paused` — the owner's one-transaction kill switch.
//!
//! Every allowed payment publishes a `PaymentGuarded` receipt event carrying
//! the amount, the recipient, how much of the window is used and how much is
//! left, so an indexer can rebuild a receipt feed from the chain alone.
//!
//! ## Payment shape
//!
//! Exactly one authorization context is accepted: a call to `transfer` on
//! `asset` with `(from = smart_account, to, amount)`. Anything else — another
//! contract, another function, `from` pointing somewhere else, a bundle of
//! several contexts — is rejected with `UnsupportedPayment`. The policy never
//! forwards generic authorizations.

use soroban_sdk::{
    auth::{Context, ContractContext},
    contract, contracterror, contractevent, contractimpl, contracttype, panic_with_error,
    symbol_short, Address, Env, TryFromVal, Vec,
};

/// Ledgers per day at the current 5s close time.
pub const DAY_IN_LEDGERS: u32 = 17_280;

const TTL_THRESHOLD: u32 = 30 * DAY_IN_LEDGERS;
const TTL_EXTEND: u32 = 120 * DAY_IN_LEDGERS;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum GuardError {
    /// No rule is installed for this (account, agent) pair.
    NotInitialized = 1,
    /// A rule already exists for this (account, agent) pair.
    AlreadyInstalled = 2,
    /// The owner paused the rule.
    Paused = 3,
    /// `expires_at_ledger` has passed.
    Expired = 4,
    /// The authorized call is not a transfer of `asset` out of the account.
    UnsupportedPayment = 5,
    /// `amount > per_tx_max`.
    TxCapExceeded = 6,
    /// The recipient is not on the allowlist.
    RecipientNotAllowed = 7,
    /// The payment would exceed `period_max` for the current window.
    PeriodCapExceeded = 8,
    /// Parameters are inconsistent (zero/negative caps, zero-length period).
    BadParams = 9,
    /// The caller is not the smart account that owns the rule.
    Unauthorized = 10,
    /// Amount must be strictly positive.
    ZeroAmount = 11,
    /// No rule installed for this agent.
    UnknownAgent = 12,
}

/// Rule parameters. Also the payload used to install or change a rule.
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardParams {
    /// SEP-41 token contract the agent may spend.
    pub asset: Address,
    /// Maximum amount for a single payment, in token base units.
    pub per_tx_max: i128,
    /// Maximum amount for one window, in token base units.
    pub period_max: i128,
    /// Window length in ledgers.
    pub period_ledgers: u32,
    /// Ledger after which the rule stops working. `0` = never expires.
    pub expires_at_ledger: u32,
}

/// Rolling counters for one rule.
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowState {
    pub start_ledger: u32,
    pub spent: i128,
}

/// Lifetime counters for one rule.
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardStats {
    pub total_spent: i128,
    pub tx_count: u32,
    pub last_receipt_ledger: u32,
}

/// Everything a dashboard needs, in one read.
#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuardState {
    pub asset: Address,
    pub per_tx_max: i128,
    pub period_max: i128,
    pub period_ledgers: u32,
    pub expires_at_ledger: u32,
    pub paused: bool,
    pub allowlist_len: u32,
    pub window_start_ledger: u32,
    pub spent_in_window: i128,
    pub remaining_in_window: i128,
    pub total_spent: i128,
    pub tx_count: u32,
    pub last_receipt_ledger: u32,
    pub current_ledger: u32,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataKey {
    Params(Address, Address),
    Paused(Address, Address),
    Allow(Address, Address, Address),
    AllowList(Address, Address),
    Window(Address, Address),
    Stats(Address, Address),
}

/// A payment the policy allowed. This event is the on-chain half of a receipt.
#[contractevent]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaymentGuarded {
    #[topic]
    pub smart_account: Address,
    #[topic]
    pub agent: Address,
    pub to: Address,
    pub asset: Address,
    pub amount: i128,
    pub spent_in_window: i128,
    pub remaining_in_window: i128,
    pub period_max: i128,
    pub ledger: u32,
    pub timestamp: u64,
}

/// A rule was installed or changed.
#[contractevent]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleChanged {
    #[topic]
    pub smart_account: Address,
    #[topic]
    pub agent: Address,
    pub per_tx_max: i128,
    pub period_max: i128,
    pub period_ledgers: u32,
    pub expires_at_ledger: u32,
}

/// The owner's kill switch was flipped.
#[contractevent]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RulePaused {
    #[topic]
    pub smart_account: Address,
    #[topic]
    pub agent: Address,
    pub paused: bool,
}

/// The allowlist for one rule was changed.
#[contractevent]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipientChanged {
    #[topic]
    pub smart_account: Address,
    #[topic]
    pub agent: Address,
    pub recipient: Address,
    pub allowed: bool,
}

/// A rule was removed.
#[contractevent]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleRemoved {
    #[topic]
    pub smart_account: Address,
    #[topic]
    pub agent: Address,
}

#[contract]
pub struct GuardPolicy;

#[contractimpl]
impl GuardPolicy {
    // ----------------------------------------------------------------- admin
    // All admin entry points require the smart account itself to authorize the
    // call. A smart account authorizes them through its owner signature, so
    // only the owner can change or revoke a rule.

    /// Install or update the rule for `(account, agent)`.
    pub fn install(e: Env, account: Address, agent: Address, params: GuardParams) {
        account.require_auth();
        Self::validate_params(&e, &params);
        let key = DataKey::Params(account.clone(), agent.clone());
        e.storage().persistent().set(&key, &params);
        Self::bump(&e, &key);

        if !e
            .storage()
            .persistent()
            .has(&DataKey::AllowList(account.clone(), agent.clone()))
        {
            let empty = Vec::<Address>::new(&e);
            e.storage()
                .persistent()
                .set(&DataKey::AllowList(account.clone(), agent.clone()), &empty);
        }
        if !e
            .storage()
            .persistent()
            .has(&DataKey::Window(account.clone(), agent.clone()))
        {
            let window = WindowState {
                start_ledger: e.ledger().sequence(),
                spent: 0,
            };
            e.storage()
                .persistent()
                .set(&DataKey::Window(account.clone(), agent.clone()), &window);
        }
        if !e
            .storage()
            .persistent()
            .has(&DataKey::Stats(account.clone(), agent.clone()))
        {
            let stats = GuardStats {
                total_spent: 0,
                tx_count: 0,
                last_receipt_ledger: 0,
            };
            e.storage()
                .persistent()
                .set(&DataKey::Stats(account.clone(), agent.clone()), &stats);
        }
        RuleChanged {
            smart_account: account.clone(),
            agent: agent.clone(),
            per_tx_max: params.per_tx_max,
            period_max: params.period_max,
            period_ledgers: params.period_ledgers,
            expires_at_ledger: params.expires_at_ledger,
        }
        .publish(&e);
    }

    /// Owner kill switch. Paused rules reject every payment until unpaused.
    pub fn set_paused(e: Env, account: Address, agent: Address, paused: bool) {
        account.require_auth();
        Self::read_params(&e, &account, &agent);
        let key = DataKey::Paused(account.clone(), agent.clone());
        e.storage().persistent().set(&key, &paused);
        Self::bump(&e, &key);
        RulePaused {
            smart_account: account,
            agent,
            paused,
        }
        .publish(&e);
    }

    /// Add `recipient` to the allowlist of the rule.
    pub fn add_recipient(e: Env, account: Address, agent: Address, recipient: Address) {
        account.require_auth();
        Self::read_params(&e, &account, &agent);
        e.storage().persistent().set(
            &DataKey::Allow(account.clone(), agent.clone(), recipient.clone()),
            &true,
        );
        let key = DataKey::Allow(account.clone(), agent.clone(), recipient.clone());
        Self::bump(&e, &key);

        let list_key = DataKey::AllowList(account.clone(), agent.clone());
        let mut list: Vec<Address> = e
            .storage()
            .persistent()
            .get(&list_key)
            .unwrap_or_else(|| Vec::new(&e));
        if !list.contains(recipient.clone()) {
            list.push_back(recipient.clone());
            e.storage().persistent().set(&list_key, &list);
            Self::bump(&e, &list_key);
        }
        RecipientChanged {
            smart_account: account,
            agent,
            recipient,
            allowed: true,
        }
        .publish(&e);
    }

    /// Remove `recipient` from the allowlist of the rule.
    pub fn remove_recipient(e: Env, account: Address, agent: Address, recipient: Address) {
        account.require_auth();
        Self::read_params(&e, &account, &agent);
        e.storage().persistent().remove(&DataKey::Allow(
            account.clone(),
            agent.clone(),
            recipient.clone(),
        ));

        let list_key = DataKey::AllowList(account.clone(), agent.clone());
        let list: Vec<Address> = e
            .storage()
            .persistent()
            .get(&list_key)
            .unwrap_or_else(|| Vec::new(&e));
        let mut next = Vec::<Address>::new(&e);
        for item in list.iter() {
            if item != recipient {
                next.push_back(item);
            }
        }
        e.storage().persistent().set(&list_key, &next);
        Self::bump(&e, &list_key);
        RecipientChanged {
            smart_account: account,
            agent,
            recipient,
            allowed: false,
        }
        .publish(&e);
    }

    /// Start a fresh budget window now.
    pub fn reset_window(e: Env, account: Address, agent: Address) {
        account.require_auth();
        Self::read_params(&e, &account, &agent);
        let window = WindowState {
            start_ledger: e.ledger().sequence(),
            spent: 0,
        };
        let key = DataKey::Window(account, agent);
        e.storage().persistent().set(&key, &window);
        Self::bump(&e, &key);
    }

    /// Delete a rule and everything stored for it.
    pub fn remove_rule(e: Env, account: Address, agent: Address) {
        account.require_auth();
        let list_key = DataKey::AllowList(account.clone(), agent.clone());
        let list: Vec<Address> = e
            .storage()
            .persistent()
            .get(&list_key)
            .unwrap_or_else(|| Vec::new(&e));
        for item in list.iter() {
            e.storage()
                .persistent()
                .remove(&DataKey::Allow(account.clone(), agent.clone(), item));
        }
        e.storage().persistent().remove(&list_key);
        e.storage()
            .persistent()
            .remove(&DataKey::Params(account.clone(), agent.clone()));
        e.storage()
            .persistent()
            .remove(&DataKey::Paused(account.clone(), agent.clone()));
        e.storage()
            .persistent()
            .remove(&DataKey::Window(account.clone(), agent.clone()));
        e.storage()
            .persistent()
            .remove(&DataKey::Stats(account.clone(), agent.clone()));
        RuleRemoved {
            smart_account: account,
            agent,
        }
        .publish(&e);
    }

    // ----------------------------------------------------------------- views

    pub fn get_params(e: Env, account: Address, agent: Address) -> GuardParams {
        Self::read_params(&e, &account, &agent)
    }

    pub fn has_rule(e: Env, account: Address, agent: Address) -> bool {
        e.storage()
            .persistent()
            .has(&DataKey::Params(account, agent))
    }

    pub fn is_paused(e: Env, account: Address, agent: Address) -> bool {
        e.storage()
            .persistent()
            .get(&DataKey::Paused(account, agent))
            .unwrap_or(false)
    }

    pub fn is_recipient_allowed(
        e: Env,
        account: Address,
        agent: Address,
        recipient: Address,
    ) -> bool {
        e.storage()
            .persistent()
            .get(&DataKey::Allow(account, agent, recipient))
            .unwrap_or(false)
    }

    pub fn allowlist(e: Env, account: Address, agent: Address) -> Vec<Address> {
        e.storage()
            .persistent()
            .get(&DataKey::AllowList(account, agent))
            .unwrap_or_else(|| Vec::new(&e))
    }

    pub fn get_state(e: Env, account: Address, agent: Address) -> GuardState {
        let params = Self::read_params(&e, &account, &agent);
        let paused: bool = e
            .storage()
            .persistent()
            .get(&DataKey::Paused(account.clone(), agent.clone()))
            .unwrap_or(false);
        let list: Vec<Address> = e
            .storage()
            .persistent()
            .get(&DataKey::AllowList(account.clone(), agent.clone()))
            .unwrap_or_else(|| Vec::new(&e));
        let (window_start, spent) = Self::current_window(&e, &account, &agent);
        let stats: GuardStats = e
            .storage()
            .persistent()
            .get(&DataKey::Stats(account.clone(), agent.clone()))
            .unwrap_or(GuardStats {
                total_spent: 0,
                tx_count: 0,
                last_receipt_ledger: 0,
            });
        GuardState {
            asset: params.asset,
            per_tx_max: params.per_tx_max,
            period_max: params.period_max,
            period_ledgers: params.period_ledgers,
            expires_at_ledger: params.expires_at_ledger,
            paused,
            allowlist_len: list.len(),
            window_start_ledger: window_start,
            spent_in_window: spent,
            remaining_in_window: if spent >= params.period_max {
                0
            } else {
                params.period_max - spent
            },
            total_spent: stats.total_spent,
            tx_count: stats.tx_count,
            last_receipt_ledger: stats.last_receipt_ledger,
            current_ledger: e.ledger().sequence(),
        }
    }

    // --------------------------------------------------------------- enforce

    /// The gate. Called by the smart account from `__check_auth` with the
    /// authorization contexts being checked. Panics (and therefore fails the
    /// payment) when the rule does not allow it.
    pub fn enforce(e: Env, account: Address, agent: Address, contexts: Vec<Context>) {
        account.require_auth();
        let params = Self::read_params(&e, &account, &agent);

        if e.storage()
            .persistent()
            .get(&DataKey::Paused(account.clone(), agent.clone()))
            .unwrap_or(false)
        {
            panic_with_error!(&e, GuardError::Paused)
        }

        let now = e.ledger().sequence();
        if params.expires_at_ledger != 0 && now > params.expires_at_ledger {
            panic_with_error!(&e, GuardError::Expired)
        }

        // Exactly one context: no bundling of several calls behind one
        // signature.
        if contexts.len() != 1 {
            panic_with_error!(&e, GuardError::UnsupportedPayment)
        }
        let context: Context = contexts.get(0).unwrap();
        let cc: ContractContext = match context {
            Context::Contract(cc) => cc,
            _ => panic_with_error!(&e, GuardError::UnsupportedPayment),
        };

        if cc.contract != params.asset {
            panic_with_error!(&e, GuardError::UnsupportedPayment)
        }
        if cc.fn_name != symbol_short!("transfer") {
            panic_with_error!(&e, GuardError::UnsupportedPayment)
        }
        if cc.args.len() != 3 {
            panic_with_error!(&e, GuardError::UnsupportedPayment)
        }

        let from = match Address::try_from_val(&e, &cc.args.get(0).unwrap()) {
            Ok(a) => a,
            Err(_) => panic_with_error!(&e, GuardError::UnsupportedPayment),
        };
        if from != account {
            panic_with_error!(&e, GuardError::UnsupportedPayment)
        }
        let to = match Address::try_from_val(&e, &cc.args.get(1).unwrap()) {
            Ok(a) => a,
            Err(_) => panic_with_error!(&e, GuardError::RecipientNotAllowed),
        };
        let amount = match i128::try_from_val(&e, &cc.args.get(2).unwrap()) {
            Ok(a) => a,
            Err(_) => panic_with_error!(&e, GuardError::UnsupportedPayment),
        };

        if amount <= 0 {
            panic_with_error!(&e, GuardError::ZeroAmount)
        }
        if amount > params.per_tx_max {
            panic_with_error!(&e, GuardError::TxCapExceeded)
        }
        let allowed: bool = e
            .storage()
            .persistent()
            .get(&DataKey::Allow(account.clone(), agent.clone(), to.clone()))
            .unwrap_or(false);
        if !allowed {
            panic_with_error!(&e, GuardError::RecipientNotAllowed)
        }

        // Fixed window: it rolls over as soon as `period_ledgers` have passed.
        let window_key = DataKey::Window(account.clone(), agent.clone());
        let mut window: WindowState =
            e.storage()
                .persistent()
                .get(&window_key)
                .unwrap_or(WindowState {
                    start_ledger: now,
                    spent: 0,
                });
        if now >= window.start_ledger.saturating_add(params.period_ledgers)
            || now < window.start_ledger
        {
            window.start_ledger = now;
            window.spent = 0;
        }
        let new_spent = match window.spent.checked_add(amount) {
            Some(v) => v,
            None => panic_with_error!(&e, GuardError::PeriodCapExceeded),
        };
        if new_spent > params.period_max {
            panic_with_error!(&e, GuardError::PeriodCapExceeded)
        }

        window.spent = new_spent;
        e.storage().persistent().set(&window_key, &window);
        Self::bump(&e, &window_key);

        let stats_key = DataKey::Stats(account.clone(), agent.clone());
        let mut stats: GuardStats =
            e.storage()
                .persistent()
                .get(&stats_key)
                .unwrap_or(GuardStats {
                    total_spent: 0,
                    tx_count: 0,
                    last_receipt_ledger: 0,
                });
        stats.total_spent = stats
            .total_spent
            .checked_add(amount)
            .unwrap_or(stats.total_spent);
        stats.tx_count = stats.tx_count.saturating_add(1);
        stats.last_receipt_ledger = now;
        e.storage().persistent().set(&stats_key, &stats);
        Self::bump(&e, &stats_key);

        PaymentGuarded {
            smart_account: account,
            agent,
            to,
            asset: params.asset,
            amount,
            spent_in_window: new_spent,
            remaining_in_window: if new_spent >= params.period_max {
                0
            } else {
                params.period_max - new_spent
            },
            period_max: params.period_max,
            ledger: now,
            timestamp: e.ledger().timestamp(),
        }
        .publish(&e);
    }

    // -------------------------------------------------------------- internals

    fn validate_params(e: &Env, params: &GuardParams) {
        if params.per_tx_max <= 0
            || params.period_max <= 0
            || params.period_ledgers == 0
            || params.per_tx_max > params.period_max
        {
            panic_with_error!(e, GuardError::BadParams)
        }
    }

    fn read_params(e: &Env, account: &Address, agent: &Address) -> GuardParams {
        let key = DataKey::Params(account.clone(), agent.clone());
        match e.storage().persistent().get(&key) {
            Some(p) => {
                Self::bump(e, &key);
                p
            }
            None => panic_with_error!(e, GuardError::NotInitialized),
        }
    }

    fn current_window(e: &Env, account: &Address, agent: &Address) -> (u32, i128) {
        let params = Self::read_params(e, account, agent);
        let now = e.ledger().sequence();
        let window: WindowState = e
            .storage()
            .persistent()
            .get(&DataKey::Window(account.clone(), agent.clone()))
            .unwrap_or(WindowState {
                start_ledger: now,
                spent: 0,
            });
        if now >= window.start_ledger.saturating_add(params.period_ledgers)
            || now < window.start_ledger
        {
            (now, 0)
        } else {
            (window.start_ledger, window.spent)
        }
    }

    fn bump(e: &Env, key: &DataKey) {
        e.storage()
            .persistent()
            .extend_ttl(key, TTL_THRESHOLD, TTL_EXTEND);
    }
}

mod test;
