//! A plaintext loopback base URL does not go through the environment's proxy. This file holds one
//! test, because it sets process-wide proxy variables.
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel_klaviyo::{Klaviyo, KlaviyoServiceProvider, Profile};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn a_plaintext_loopback_origin_keeps_the_key_and_the_profile_off_the_proxy() {
    let target = MockServer::start().await;
    let proxy = MockServer::start().await;
    for server in [&target, &proxy] {
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": { "id": "01ID" } })))
            .mount(server)
            .await;
    }
    // SAFETY: this is the only test of this binary, and the HTTP transport, the one reader of these
    // variables, is built below.
    unsafe {
        for name in ["NO_PROXY", "no_proxy", "ALL_PROXY", "all_proxy", "REQUEST_METHOD"] {
            std::env::remove_var(name);
        }
        std::env::set_var("HTTP_PROXY", proxy.uri());
        std::env::set_var("http_proxy", proxy.uri());
    }
    let base = target.uri();
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(KlaviyoServiceProvider);
        })
        .with_envs([
            ("KLAVIYO_PRIVATE_API_KEY", "pk_sentinel-key"),
            ("KLAVIYO_BASE_URL", base.as_str()),
        ])
        .create();
    app.scope(async || {
        let _http = client::fake()
            .prevent_stray_requests()
            .allow_stray_requests([format!("{base}/*")]);
        let klaviyo = laravel::resolve::<Klaviyo>().await.unwrap();
        let receipt = klaviyo
            .send_now(Profile::new().email("Sentinel@Example.com"))
            .await
            .unwrap();
        assert_eq!(receipt.profile_id.as_deref(), Some("01ID"));
    })
    .await;
    // The proxy received nothing, and the target the one request with the key.
    assert!(proxy.received_requests().await.unwrap().is_empty());
    let received = target.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(
        received[0].headers.get("authorization").unwrap(),
        "Klaviyo-API-Key pk_sentinel-key"
    );
}
