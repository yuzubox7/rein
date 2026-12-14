#![cfg(test)]

use super::*;
use soroban_sdk::{
    auth::ContractContext,
    testutils::{Address as _, Ledger},
    vec, Address, Env, IntoVal,
};

/// Test fixture: a guard contract plus one account, agent, token and merchant.
struct T {
    env: Env,
    account: Address,
    agent: Address,
    merchant: Address,
    token: Address,
    guard: Address,
}

impl T {
    fn c(&self) -> GuardPolicyClient<'_> {
        GuardPolicyClient::new(&self.env, &self.guard)
    }
}

fn setup() -> T {
    let env = Env::default();
    env.mock_all_auths();
    let guard = env.register(GuardPolicy, ());
    T {
        account: Address::generate(&env),
        agent: Address::generate(&env),
        merchant: Address::generate(&env),
        token: Address::generate(&env),
        env,
        guard,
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

fn transfer_context(
    env: &Env,
    asset: &Address,
    from: &Address,
    to: &Address,
    amount: i128,
) -> Vec<Context> {
    let args = vec![env, from.to_val(), to.to_val(), amount.into_val(env)];
    let ctx = Context::Contract(ContractContext {
        contract: asset.clone(),
        fn_name: symbol_short!("transfer"),
        args,
    });
    vec![env, ctx]
}

fn pay(t: &T, amount: i128) -> Vec<Context> {
    transfer_context(&t.env, &t.token, &t.account, &t.merchant, amount)
}

#[test]
fn install_and_read_state() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));

    let state = c.get_state(&t.account, &t.agent);
    assert_eq!(state.asset, t.token);
    assert_eq!(state.per_tx_max, 500);
    assert_eq!(state.period_max, 1_000);
    assert_eq!(state.period_ledgers, 100);
    assert!(!state.paused);
    assert_eq!(state.allowlist_len, 0);
    assert_eq!(state.spent_in_window, 0);
    assert_eq!(state.remaining_in_window, 1_000);
    assert_eq!(state.total_spent, 0);
    assert_eq!(state.tx_count, 0);
    assert!(c.has_rule(&t.account, &t.agent));
}

#[test]
fn allowed_payment_moves_the_window() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    c.enforce(&t.account, &t.agent, &pay(&t, 400));

    let state = c.get_state(&t.account, &t.agent);
    assert_eq!(state.spent_in_window, 400);
    assert_eq!(state.remaining_in_window, 600);
    assert_eq!(state.total_spent, 400);
    assert_eq!(state.tx_count, 1);
    assert_eq!(state.last_receipt_ledger, t.env.ledger().sequence());
}

#[test]
fn per_transaction_cap_is_enforced() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    let err = c
        .try_enforce(&t.account, &t.agent, &pay(&t, 501))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::TxCapExceeded.into());
    assert_eq!(
        c.get_state(&t.account, &t.agent).spent_in_window,
        0,
        "a rejected payment must not spend"
    );
}

#[test]
fn period_cap_is_enforced() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    c.enforce(&t.account, &t.agent, &pay(&t, 500));
    c.enforce(&t.account, &t.agent, &pay(&t, 500));
    let err = c
        .try_enforce(&t.account, &t.agent, &pay(&t, 1))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::PeriodCapExceeded.into());
    let state = c.get_state(&t.account, &t.agent);
    assert_eq!(state.spent_in_window, 1_000);
    assert_eq!(state.remaining_in_window, 0);
}

#[test]
fn window_rolls_over_after_the_period() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    c.enforce(&t.account, &t.agent, &pay(&t, 500));
    c.enforce(&t.account, &t.agent, &pay(&t, 500));
    t.env
        .ledger()
        .set_sequence_number(t.env.ledger().sequence() + 100);

    // A new window: the budget is available again.
    c.enforce(&t.account, &t.agent, &pay(&t, 500));
    let state = c.get_state(&t.account, &t.agent);
    assert_eq!(state.spent_in_window, 500);
    assert_eq!(state.total_spent, 1_500);
    assert_eq!(state.tx_count, 3);
}

#[test]
fn recipient_must_be_allowlisted() {
    let t = setup();
    let c = t.c();
    let stranger = Address::generate(&t.env);
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    let err = c
        .try_enforce(
            &t.account,
            &t.agent,
            &transfer_context(&t.env, &t.token, &t.account, &stranger, 10),
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::RecipientNotAllowed.into());

    // An empty allowlist allows nobody.
    let agent2 = Address::generate(&t.env);
    c.install(&t.account, &agent2, &params(&t));
    let err = c
        .try_enforce(&t.account, &agent2, &pay(&t, 10))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::RecipientNotAllowed.into());
}

#[test]
fn allowlist_can_be_read_and_pruned() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);
    assert_eq!(
        c.allowlist(&t.account, &t.agent),
        vec![&t.env, t.merchant.clone()]
    );
    assert!(c.is_recipient_allowed(&t.account, &t.agent, &t.merchant));

    c.remove_recipient(&t.account, &t.agent, &t.merchant);
    assert!(!c.is_recipient_allowed(&t.account, &t.agent, &t.merchant));
    assert_eq!(c.allowlist(&t.account, &t.agent).len(), 0);
    let err = c
        .try_enforce(&t.account, &t.agent, &pay(&t, 10))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::RecipientNotAllowed.into());
}

#[test]
fn pause_blocks_everything_until_unpaused() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    c.set_paused(&t.account, &t.agent, &true);
    let err = c
        .try_enforce(&t.account, &t.agent, &pay(&t, 10))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::Paused.into());

    c.set_paused(&t.account, &t.agent, &false);
    c.enforce(&t.account, &t.agent, &pay(&t, 10));
}

#[test]
fn expired_rules_stop_working() {
    let t = setup();
    let c = t.c();
    let mut p = params(&t);
    p.expires_at_ledger = t.env.ledger().sequence() + 10;
    c.install(&t.account, &t.agent, &p);
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    c.enforce(&t.account, &t.agent, &pay(&t, 10));
    t.env.ledger().set_sequence_number(p.expires_at_ledger + 1);
    let err = c
        .try_enforce(&t.account, &t.agent, &pay(&t, 10))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::Expired.into());
}

#[test]
fn only_transfers_of_the_configured_asset_are_allowed() {
    let t = setup();
    let c = t.c();
    let other_asset = Address::generate(&t.env);
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    let err = c
        .try_enforce(
            &t.account,
            &t.agent,
            &transfer_context(&t.env, &other_asset, &t.account, &t.merchant, 10),
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::UnsupportedPayment.into());

    // Not a `transfer` call.
    let args = vec![
        &t.env,
        t.account.to_val(),
        t.merchant.to_val(),
        10i128.into_val(&t.env),
    ];
    let other_fn = vec![
        &t.env,
        Context::Contract(ContractContext {
            contract: t.token.clone(),
            fn_name: symbol_short!("approve"),
            args,
        }),
    ];
    let err = c
        .try_enforce(&t.account, &t.agent, &other_fn)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::UnsupportedPayment.into());
}

#[test]
fn payments_from_another_account_are_rejected() {
    let t = setup();
    let c = t.c();
    let somebody_else = Address::generate(&t.env);
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    let err = c
        .try_enforce(
            &t.account,
            &t.agent,
            &transfer_context(&t.env, &t.token, &somebody_else, &t.merchant, 10),
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::UnsupportedPayment.into());
}

#[test]
fn contexts_cannot_be_bundled() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    let mut bundled = pay(&t, 10);
    bundled.push_back(bundled.get(0).unwrap());
    let err = c
        .try_enforce(&t.account, &t.agent, &bundled)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::UnsupportedPayment.into());
}

#[test]
fn zero_amount_is_rejected() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    let err = c
        .try_enforce(&t.account, &t.agent, &pay(&t, 0))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::ZeroAmount.into());
}

#[test]
fn bad_parameters_are_rejected() {
    let t = setup();
    let c = t.c();

    let mut p = params(&t);
    p.period_ledgers = 0;
    assert_eq!(
        c.try_install(&t.account, &t.agent, &p)
            .unwrap_err()
            .unwrap(),
        GuardError::BadParams.into()
    );

    let mut p = params(&t);
    p.per_tx_max = 0;
    assert_eq!(
        c.try_install(&t.account, &t.agent, &p)
            .unwrap_err()
            .unwrap(),
        GuardError::BadParams.into()
    );

    let mut p = params(&t);
    p.per_tx_max = p.period_max + 1;
    assert_eq!(
        c.try_install(&t.account, &t.agent, &p)
            .unwrap_err()
            .unwrap(),
        GuardError::BadParams.into()
    );
}

#[test]
fn unknown_rules_are_not_initialized() {
    let t = setup();
    let c = t.c();
    let err = c
        .try_enforce(&t.account, &t.agent, &pay(&t, 10))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::NotInitialized.into());
}

#[test]
fn removing_a_rule_clears_it() {
    let t = setup();
    let c = t.c();
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);
    c.reset_window(&t.account, &t.agent);
    c.remove_rule(&t.account, &t.agent);

    assert!(!c.has_rule(&t.account, &t.agent));
    assert_eq!(c.allowlist(&t.account, &t.agent).len(), 0);
    let err = c
        .try_enforce(&t.account, &t.agent, &pay(&t, 10))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::NotInitialized.into());
}

#[test]
fn rules_are_isolated_per_account_and_agent() {
    let t = setup();
    let c = t.c();
    let other_account = Address::generate(&t.env);
    c.install(&t.account, &t.agent, &params(&t));
    c.add_recipient(&t.account, &t.agent, &t.merchant);

    let err = c
        .try_enforce(
            &other_account,
            &t.agent,
            &transfer_context(&t.env, &t.token, &other_account, &t.merchant, 10),
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, GuardError::NotInitialized.into());
}
