//! The `klaviyo:check` command: the request it makes, its exit codes and what it prints.
mod common;

use common::{assert_no_sentinel, create};
use laravel::http::client;
use laravel::testing::TestCommandResult;
use laravel::testing::prelude::*;

const ACCOUNTS: &str = "a.klaviyo.com/api/accounts";

fn account() -> serde_json::Value {
    json!({ "data": [{ "type": "account", "id": "AbC123" }] })
}

/// Asserts that neither stream holds the key or any other sentinel.
fn assert_clean(ran: &TestCommandResult) {
    assert_no_sentinel(ran.output());
    assert_no_sentinel(ran.error_output());
}

fn disabled() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(laravel_klaviyo::KlaviyoServiceProvider);
        })
        .create()
}

#[laravel::test(app = create)]
async fn a_200_with_an_account_id_prints_it_and_the_write_scopes(app: Application) {
    let http = client::fake().with(ACCOUNTS, account()).prevent_stray_requests();
    let ran = app.command("klaviyo:check").await;
    ran.assert_exit_code(0)
        .assert_output_contains("Klaviyo accepted the key. Account: AbC123")
        .assert_output_contains(
            "This check reads the account only. To send, the key also needs: profiles:write for profiles; \
             events:write for events; lists:write and profiles:write for list members; lists:write, \
             profiles:write and subscriptions:write for consent changes.",
        );
    assert!(ran.error_output().is_empty(), "{}", ran.error_output());
    assert_clean(&ran);

    http.assert_sent_count(1);
    let request = &http.sent()[0];
    assert_eq!(request.method(), "GET");
    assert_eq!(request.url(), "https://a.klaviyo.com/api/accounts");
    assert!(request.body().is_empty());
    assert_eq!(request.header("authorization"), Some("Klaviyo-API-Key pk_sentinel-key"));
    assert_eq!(request.header("revision"), Some("2026-10-15"));
    assert_eq!(request.header("accept"), Some("application/vnd.api+json"));
    assert_eq!(request.header("content-type"), None);
}

#[laravel::test(app = create)]
async fn a_200_without_an_account_id_exits_1(app: Application) {
    for body in [
        json!({ "data": [] }),
        json!({ "data": [{ "type": "account", "id": " " }] }),
        json!({ "data": [{ "type": "account" }] }),
        json!("AbC123"),
        json!([]),
    ] {
        let _http = client::fake().with(ACCOUNTS, body).prevent_stray_requests();
        let ran = app.command("klaviyo:check").await;
        ran.assert_exit_code(1)
            .assert_error_output_contains("The check failed: Klaviyo answered without an account ID.");
        assert!(ran.output().is_empty(), "{}", ran.output());
    }
}

#[laravel::test(app = create)]
async fn another_2xx_with_an_account_exits_1(app: Application) {
    let _http = client::fake()
        .with(ACCOUNTS, client::response().status(202).json(account()))
        .prevent_stray_requests();
    let ran = app.command("klaviyo:check").await;
    ran.assert_exit_code(1)
        .assert_error_output_contains("The check failed: Klaviyo answered without an account ID.");
    assert!(ran.output().is_empty(), "{}", ran.output());
}

#[laravel::test(app = create)]
async fn a_403_exits_2(app: Application) {
    for answer in [
        client::response().status(403),
        client::response().status(403).json(json!({ "errors": [{
            "code": "permission_denied",
            "title": "sentinel-klaviyo-text",
            "detail": "sentinel-klaviyo-text",
        }] })),
    ] {
        let _http = client::fake().with(ACCOUNTS, answer).prevent_stray_requests();
        let ran = app.command("klaviyo:check").await;
        ran.assert_exit_code(2).assert_error_output_contains(
            "Klaviyo authenticated the key, but the key cannot read the account (scope accounts:read). \
             The account and the write scopes are not confirmed.",
        );
        assert!(ran.output().is_empty(), "{}", ran.output());
        assert_clean(&ran);
    }
}

#[laravel::test(app = create)]
async fn other_failures_exit_1_with_the_error_text(app: Application) {
    let errors = json!({ "errors": [{
        "code": "not_authenticated",
        "title": "sentinel-klaviyo-text",
        "detail": "sentinel-klaviyo-text pk_sentinel-key",
    }] });
    let answers: [(client::FakeHandler, &str); 3] = [
        (
            client::response().status(401).json(errors).into(),
            "The check failed: Klaviyo rejected the request: HTTP 401 [not_authenticated]",
        ),
        (
            client::failed_connection(),
            "The check failed: the request to Klaviyo failed: could not connect",
        ),
        (
            client::response().status(429).header("retry-after", "30").into(),
            "The check failed: Klaviyo's rate limit was reached (retry after 30 seconds)",
        ),
    ];
    for (answer, text) in answers {
        let _http = client::fake().with(ACCOUNTS, answer).prevent_stray_requests();
        let ran = app.command("klaviyo:check").await;
        ran.assert_exit_code(1).assert_error_output_contains(text);
        assert!(ran.output().is_empty(), "{}", ran.output());
        assert_clean(&ran);
    }
}

#[laravel::test(app = disabled)]
async fn disabled_exits_1_without_a_request(app: Application) {
    let http = client::fake().prevent_stray_requests();
    let ran = app.command("klaviyo:check").await;
    ran.assert_exit_code(1)
        .assert_error_output_contains("The check failed: Klaviyo is disabled or has no private API key");
    http.assert_nothing_sent();
}
