//! `send` end to end on the `sync` queue: the requests, the job's error, the delivery events, and
//! listeners that fail or panic without changing how the job settles.
mod common;

use std::sync::Mutex;

use common::{Capture, assert_no_sentinel, configure};
use laravel::container::Inject;
use laravel::event::Event as Listened;
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel_klaviyo::{
    Delivered, DeliveryFailed, Error, Event, Klaviyo, ListMembers, Member, OperationKind, Profile, Queued,
};
use serde_json::Value;

fn event() -> Event {
    Event::new("Placed Order", Profile::new().email("ann@example.test")).reference("order-17")
}

fn imported() -> client::FakeResponse {
    client::response().json(json!({ "data": { "type": "profile", "id": "01ID" } }))
}

/// A route shaped like the README's: the order is stored, and a sync problem only logs.
fn with_a_route() -> Application {
    configure()
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get(
                    "/orders",
                    async |klaviyo: Inject<Klaviyo>| -> laravel::Result<Redirect> {
                        let profile = Profile::new().email("ann@example.test").first_name("Ann");
                        let event = Event::new("Placed Order", profile.clone())
                            .unique_id("order-17-placed")
                            .value(49.90, "USD")
                            .reference("order-17");
                        for operation in [Queued::from(profile.reference("user-42")), event.into()] {
                            if let Err(error) = klaviyo.send(operation).await {
                                tracing::warn!(%error, "klaviyo: an operation was not queued");
                            }
                        }
                        Ok(Redirect::to("/thanks"))
                    },
                );
            });
        })
        .create()
}

#[laravel::test(app = with_a_route)]
async fn a_route_that_sends_makes_the_requests_in_the_call(app: Application) {
    let http = client::fake()
        .with("a.klaviyo.com/api/profile-import", imported())
        .with("a.klaviyo.com/api/events", 202)
        .prevent_stray_requests();
    app.get("/orders").await.assert_redirect_to("/thanks");
    http.assert_sent_count(2);
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/profile-import", imported())
        .with("a.klaviyo.com/api/lists/*", 204)
        .prevent_stray_requests();
    klaviyo
        .send(ListMembers::new("Y6nRLr", Member::Email("ann@example.test".into())))
        .await
        .unwrap();
    http.assert_sent_count(2);
}

#[laravel::test(app = with_a_route)]
async fn the_route_still_redirects_when_klaviyo_fails(app: Application) {
    let http = client::fake().with("a.klaviyo.com/*", 503).prevent_stray_requests();
    app.get("/orders")
        .await
        .assert_status(302)
        .assert_header("location", "/thanks");
    http.assert_sent_count(2);
}

static FAILED: Mutex<Vec<(OperationKind, Option<String>, String)>> = Mutex::new(Vec::new());

fn with_a_recording_listener() -> Application {
    configure()
        .with_events(|events, _| {
            events.listen(async |event: Listened<DeliveryFailed>| -> laravel::Result<()> {
                FAILED
                    .lock()
                    .unwrap()
                    .push((event.operation, event.reference.clone(), event.error.clone()));
                Ok(())
            });
        })
        .create()
}

#[laravel::test(app = with_a_recording_listener)]
async fn on_sync_the_jobs_error_comes_back_from_send(app: Application) {
    let klaviyo = app.resolve::<Klaviyo>().await;
    for (answer, transient) in [
        (client::response().status(503), true),
        (client::response().status(400), false),
        (client::response().status(429).header("retry-after", "30"), true),
    ] {
        FAILED.lock().unwrap().clear();
        let http = client::fake()
            .with("a.klaviyo.com/api/events", answer)
            .prevent_stray_requests();
        let error = klaviyo.send(event()).await.unwrap_err();
        let Error::Queue { error: inner } = &error else {
            panic!("{error:?}")
        };
        let own = inner.downcast_ref::<Error>().expect("the job's own error");
        assert_eq!(own.is_transient(), transient, "{own:?}");
        assert_eq!(
            error.to_string(),
            format!("the operation failed on the sync connection: {own}")
        );
        http.assert_sent_count(1);
        // `sync` never retries: one final failure, one event.
        assert_eq!(
            *FAILED.lock().unwrap(),
            [(OperationKind::Event, Some("order-17".to_owned()), own.to_string())]
        );
    }
}

fn with_failing_listeners() -> Application {
    configure()
        .with_events(|events, _| {
            events.listen(async |_: Listened<DeliveryFailed>| -> laravel::Result<()> {
                Err(laravel::abort_with(500, "no status row for Sentinel@Example.com"))
            });
            events.listen(async |_: Listened<Delivered>| -> laravel::Result<()> {
                panic!("the status writer panicked for Sentinel@Example.com")
            });
        })
        .create()
}

#[laravel::test(app = with_failing_listeners)]
async fn a_failing_or_panicking_listener_changes_nothing(app: Application) {
    let capture = Capture::install();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/events", client::sequence().push(202).when_empty(400))
        .prevent_stray_requests();
    let event = || Event::new("Listened Order", Profile::new().email("Sentinel@Example.com"));
    // A panic in the `Delivered` listener: the send still succeeds.
    klaviyo.send(event()).await.unwrap();
    // An error in the `DeliveryFailed` listener: the error is the job's, not the listener's.
    let error = klaviyo.send(event()).await.unwrap_err();
    let Error::Queue { error: inner } = &error else {
        panic!("{error:?}")
    };
    assert!(matches!(
        inner.downcast_ref::<Error>(),
        Some(Error::Http { status: 400 })
    ));
    http.assert_sent_count(2);
    let text = capture.text();
    assert!(text.contains("klaviyo: a delivery listener panicked"), "{text}");
    assert!(text.contains("klaviyo: a delivery listener failed"), "{text}");
    assert_no_sentinel(&text);
}

#[laravel::test(app = with_a_recording_listener)]
async fn sends_of_one_profile_are_all_made_in_the_order_of_the_calls(app: Application) {
    // `sync` does not debounce. The clock stands still, so the calls read one millisecond, and
    // each import is still sent, the later call last.
    app.freeze_time();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/profile-import", imported())
        .prevent_stray_requests();
    for step in [1, 2, 3] {
        klaviyo
            .send(Profile::new().email("ann@example.test").property("step", step))
            .await
            .unwrap();
    }
    let steps: Vec<Value> = http
        .sent()
        .iter()
        .map(|request| request.json::<Value>().unwrap()["data"]["attributes"]["properties"]["step"].clone())
        .collect();
    assert_eq!(steps, [1, 2, 3]);
}
