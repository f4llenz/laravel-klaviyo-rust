//! The bytes on the wire: wiremock and loopback sockets, redirects, real headers, a body that breaks
//! off, and the 10-second deadline.
mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use laravel::http::client;
use laravel::testing::prelude::*;
use laravel_klaviyo::{Error, Event, Klaviyo, ListMembers, Member, Profile, SmsConsent, Subscription, TransportError};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn app_for(base: &str) -> Application {
    common::configure()
        .with_envs([("KLAVIYO_BASE_URL", base.to_owned())])
        .create()
}

fn event() -> Event {
    Event::new("Placed Order", Profile::new().email("ann@example.test"))
}

#[tokio::test]
async fn the_request_on_the_wire() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/profile-import"))
        .and(header("authorization", "Klaviyo-API-Key pk_sentinel-key"))
        .and(header("revision", "2026-10-15"))
        .and(header("accept", "application/vnd.api+json"))
        .and(header("content-type", "application/vnd.api+json"))
        .and(body_json(json!({ "data": { "type": "profile", "attributes": {
            "email": "ann@example.test", "first_name": "Ann", "properties": { "plan": "gold" } } } })))
        .respond_with(
            ResponseTemplate::new(201).set_body_json(json!({ "data": { "type": "profile", "id": "01WIRE" } })),
        )
        .expect(2)
        .mount(&server)
        .await;
    // With and without a trailing slash on the base URL: the same path.
    for base in [server.uri(), format!("{}/", server.uri())] {
        let allowed = format!("{}/*", server.uri());
        app_for(&base)
            .scope(async || {
                let _http = client::fake().prevent_stray_requests().allow_stray_requests([allowed]);
                let klaviyo = laravel::resolve::<Klaviyo>().await.unwrap();
                let profile = Profile::new()
                    .email("ann@example.test")
                    .first_name("Ann")
                    .property("plan", "gold")
                    .reference("user-42");
                let receipt = klaviyo.send_now(profile).await.unwrap();
                assert_eq!(receipt.profile_id.as_deref(), Some("01WIRE"));
            })
            .await;
    }
    for received in server.received_requests().await.unwrap() {
        assert_eq!(received.url.path(), "/api/profile-import");
        assert_eq!(received.url.query(), None);
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let target = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(202))
        .expect(0)
        .mount(&target)
        .await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", format!("{}/api/events", target.uri())))
        .expect(1)
        .mount(&server)
        .await;
    let allowed = [format!("{}/*", server.uri()), format!("{}/*", target.uri())];
    app_for(&server.uri())
        .scope(async || {
            let _http = client::fake().prevent_stray_requests().allow_stray_requests(allowed);
            let klaviyo = laravel::resolve::<Klaviyo>().await.unwrap();
            let error = klaviyo.send_now(event()).await.unwrap_err();
            assert!(
                matches!(error, Error::Http { status: 302 }) && !error.is_transient(),
                "{error:?}"
            );
        })
        .await;
}

#[tokio::test]
async fn response_headers_are_read_from_a_real_response() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/events"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "17"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/profile-subscription-bulk-create-jobs"))
        .respond_with(ResponseTemplate::new(202).insert_header("X-Klaviyo-Partial-Failure", "phone_number"))
        .mount(&server)
        .await;
    let allowed = format!("{}/*", server.uri());
    app_for(&server.uri())
        .scope(async || {
            let _http = client::fake().prevent_stray_requests().allow_stray_requests([allowed]);
            let klaviyo = laravel::resolve::<Klaviyo>().await.unwrap();
            let error = klaviyo.send_now(event()).await.unwrap_err();
            assert!(
                matches!(error, Error::RateLimited { retry_after: Some(17) }),
                "{error:?}"
            );
            let error = klaviyo
                .send_now(Subscription::new().sms("+15005550006", SmsConsent::Marketing))
                .await
                .unwrap_err();
            assert!(matches!(error, Error::PhoneIgnored), "{error:?}");
        })
        .await;
}

/// A loopback server that reads each request and then writes `answer` (if any) and keeps the
/// connection open for `hold`.
fn loopback(answer: Option<&'static str>, hold: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut buffer = [0_u8; 8192];
                let _ = stream.read(&mut buffer);
                if let Some(answer) = answer {
                    let _ = stream.write_all(answer.as_bytes());
                }
                std::thread::sleep(hold);
            });
        }
    });
    format!("http://{address}")
}

/// A status line, a `Content-Length` of 100, and one byte of the body.
fn truncated(status: &'static str) -> &'static str {
    match status {
        "202" => "HTTP/1.1 202 Accepted\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{",
        "201" => "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{",
        _ => "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{",
    }
}

#[tokio::test]
async fn a_body_that_breaks_off_keeps_its_status() {
    for status in ["202", "201", "503"] {
        let base = loopback(Some(truncated(status)), Duration::ZERO);
        let allowed = format!("{base}/*");
        app_for(&base)
            .scope(async || {
                let _http = client::fake().prevent_stray_requests().allow_stray_requests([allowed]);
                let klaviyo = laravel::resolve::<Klaviyo>().await.unwrap();
                match status {
                    // An event needs nothing from the body: the 202 stands.
                    "202" => {
                        klaviyo.send_now(event()).await.unwrap();
                    }
                    // A profile import needs no ID; a list member's import does, and is repeated.
                    "201" => {
                        let receipt = klaviyo
                            .send_now(Profile::new().email("ann@example.test"))
                            .await
                            .unwrap();
                        assert_eq!(receipt.profile_id, None);
                        let error = klaviyo
                            .send_now(ListMembers::new("L", Member::Email("ann@example.test".into())))
                            .await
                            .unwrap_err();
                        assert!(
                            matches!(error, Error::Unconfirmed { status: 201 }) && error.is_transient(),
                            "{error:?}"
                        );
                    }
                    _ => {
                        let error = klaviyo.send_now(event()).await.unwrap_err();
                        assert!(
                            matches!(error, Error::Http { status: 503 }) && error.is_transient(),
                            "{error:?}"
                        );
                    }
                }
            })
            .await;
    }
}

/// One deadline of 10 seconds: a socket that never answers is a timeout, and a socket that stays
/// silent after a 201 to a list member's import leaves the import unconfirmed. Both wait together.
#[tokio::test]
async fn the_deadline_ends_a_silent_exchange() {
    let silent = loopback(None, Duration::from_secs(20));
    let stalled = loopback(Some(truncated("201")), Duration::from_secs(20));
    let started = Instant::now();
    let (timed_out, unconfirmed) = tokio::join!(
        async {
            let allowed = format!("{silent}/*");
            app_for(&silent)
                .scope(async || {
                    let _http = client::fake().prevent_stray_requests().allow_stray_requests([allowed]);
                    let klaviyo = laravel::resolve::<Klaviyo>().await.unwrap();
                    klaviyo.send_now(event()).await.unwrap_err()
                })
                .await
        },
        async {
            let allowed = format!("{stalled}/*");
            app_for(&stalled)
                .scope(async || {
                    let _http = client::fake().prevent_stray_requests().allow_stray_requests([allowed]);
                    let klaviyo = laravel::resolve::<Klaviyo>().await.unwrap();
                    klaviyo
                        .send_now(ListMembers::new("L", Member::Email("ann@example.test".into())))
                        .await
                        .unwrap_err()
                })
                .await
        },
    );
    let elapsed = started.elapsed();
    assert!(
        matches!(timed_out, Error::Transport(TransportError::Timeout)) && timed_out.is_transient(),
        "{timed_out:?}"
    );
    assert!(
        matches!(unconfirmed, Error::Unconfirmed { status: 201 }),
        "{unconfirmed:?}"
    );
    assert!(
        elapsed >= Duration::from_secs(9) && elapsed < Duration::from_secs(15),
        "{elapsed:?}"
    );
}
