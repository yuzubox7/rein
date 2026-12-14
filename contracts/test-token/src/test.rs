#![cfg(test)]

use super::*;
use soroban_sdk::{
    testutils::{Address as _, MockAuth, MockAuthInvoke},
    Address, Env, IntoVal, String,
};

fn deploy(env: &Env, admin: &Address) -> TestTokenClient<'static> {
    let id = env.register(
        TestToken,
        (
            admin.clone(),
            String::from_str(env, "Rein Test Dollar"),
            String::from_str(env, "rUSD"),
            7u32,
        ),
    );
    TestTokenClient::new(env, &id)
}

fn setup() -> (Env, Address, TestTokenClient<'static>) {
    let env = Env::default();
    let admin = Address::generate(&env);
    let client = deploy(&env, &admin);
    (env, admin, client)
}

#[test]
fn mint_and_transfer() {
    let (env, admin, client) = setup();
    env.mock_all_auths();
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    client.mint(&alice, &1_000);
    assert_eq!(client.balance(&alice), 1_000);
    assert_eq!(client.total_supply(), 1_000);

    client.transfer(&alice, &bob, &400);
    assert_eq!(client.balance(&alice), 600);
    assert_eq!(client.balance(&bob), 400);

    let _ = admin;
}

#[test]
fn transfer_needs_the_senders_authorization() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let client = deploy(&env, &admin);
    let id = client.address.clone();
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    let attacker = Address::generate(&env);
    env.mock_all_auths();
    client.mint(&alice, &1_000);

    // Only `alice` signed; the call claims to move alice's funds to bob but
    // was authorized by the attacker.
    env.mock_auths(&[MockAuth {
        address: &attacker,
        invoke: &MockAuthInvoke {
            contract: &id,
            fn_name: "transfer",
            args: (alice.clone(), bob.clone(), 100i128).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    let res = client.try_transfer(&alice, &bob, &100);
    assert!(res.is_err());
    assert_eq!(client.balance(&alice), 1_000);
}

#[test]
fn cannot_overspend() {
    let (env, _admin, client) = setup();
    env.mock_all_auths();
    let alice = Address::generate(&env);
    let bob = Address::generate(&env);
    client.mint(&alice, &50);
    assert!(client.try_transfer(&alice, &bob, &51).is_err());
    assert_eq!(client.balance(&alice), 50);
}
