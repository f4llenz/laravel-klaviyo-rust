//! A real database queue and worker on SQLite: stored payloads, releases for `Retry-After`, the
//! endpoint holds, the error cap and the window, the import order, list members, a push that
//! fails, a payload the decoder refuses, and delivery listeners.
mod common;

use std::sync::Mutex;

use common::{Capture, assert_no_sentinel, configure};
use laravel::db;
use laravel::event::Event as Listened;
use laravel::foundation::ApplicationBuilder;
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel_klaviyo::{
    Delivered, DeliveryFailed, Error, Event, Klaviyo, ListMembers, Member, OperationKind, Profile, Queued,
};
use serde_json::Value;

const SUPERSEDED: &str = "a newer change for the same profile was already sent";

laravel::db::migrations!(fn migrations = "tests/migrations");

fn on_sqlite() -> ApplicationBuilder {
    // Under `target/tmp`, which `cargo clean` removes.
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("klaviyo-worker-{}.sqlite", laravel::str::uuid()));
    configure()
        .with_envs([
            ("QUEUE_CONNECTION", "database".to_owned()),
            ("DB_CONNECTION", "sqlite".to_owned()),
            ("DATABASE_URL", format!("sqlite://{}?mode=rwc", path.display())),
        ])
        .with_migrations(migrations())
        .refresh_database()
}

fn create() -> Application {
    on_sqlite().create()
}

/// The rows of `jobs` and of `failed_jobs`.
async fn rows() -> (i64, i64) {
    let jobs = db::query!("SELECT COUNT(*) FROM jobs").scalar::<i64>().await;
    let failed = db::query!("SELECT COUNT(*) FROM failed_jobs").scalar::<i64>().await;
    (jobs.unwrap().unwrap_or(0), failed.unwrap().unwrap_or(0))
}

async fn work(app: &Application) {
    app.command("queue:work --stop-when-empty").await.assert_exit_code(0);
}

async fn failed_error() -> String {
    let errors = db::query!("SELECT error FROM failed_jobs")
        .select_as::<String>()
        .await
        .unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    errors[0].clone()
}

fn event() -> Event {
    Event::new(
        "Placed Order",
        Profile::new()
            .email("Sentinel@Example.com")
            .phone_number("+16505550100"),
    )
    .reference("order-17")
}

fn imported() -> client::FakeResponse {
    client::response().json(json!({ "data": { "type": "profile", "id": "01ID" } }))
}

fn step(request: &client::Request) -> Value {
    request.json::<Value>().unwrap()["data"]["attributes"]["properties"]["step"].clone()
}

fn steps(http: &client::HttpFake) -> Vec<Value> {
    http.sent().iter().map(step).collect()
}

#[laravel::test(app = create)]
async fn send_stores_the_operation_and_makes_no_request(app: Application) {
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake().prevent_stray_requests();
    klaviyo.send(event()).await.unwrap();
    klaviyo
        .send(
            Profile::new()
                .email("Sentinel@Example.com")
                .phone_number("+16505550100"),
        )
        .await
        .unwrap();
    http.assert_nothing_sent();
    assert_eq!(rows().await, (2, 0));
    let payloads = db::query!("SELECT payload FROM jobs ORDER BY id")
        .select_as::<String>()
        .await
        .unwrap();
    // What the queue keeps: the operation as given, personal data included. Never the key.
    for payload in &payloads {
        assert!(payload.contains("Sentinel@Example.com") && payload.contains("+16505550100"));
        assert!(!payload.contains("sentinel-key"));
    }
}

#[laravel::test(app = create)]
async fn a_429_releases_for_retry_after_and_is_not_an_error(app: Application) {
    app.freeze_time();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let limited = || client::response().status(429).header("retry-after", "30");
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/events",
            client::sequence()
                .push(limited())
                .push(limited())
                .push(limited())
                .push(limited())
                .push(limited())
                .push(202),
        )
        .prevent_stray_requests();
    klaviyo.send(event()).await.unwrap();
    // Five 429 answers, more than the three errors the job allows: none counts.
    for round in 1..=5 {
        work(&app).await;
        http.assert_sent_count(round);
        assert_eq!(rows().await, (1, 0), "round {round}");
        // Nothing is sent before `Retry-After` has passed.
        work(&app).await;
        app.travel(29.seconds());
        work(&app).await;
        http.assert_sent_count(round);
        // 30 seconds and up to four of jitter.
        app.travel(6.seconds());
    }
    work(&app).await;
    http.assert_sent_count(6);
    assert_eq!(rows().await, (0, 0));
}

#[laravel::test(app = create)]
async fn the_hold_keeps_the_endpoints_other_jobs_from_making_requests(app: Application) {
    app.freeze_time();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/events",
            client::sequence()
                .push(client::response().status(429).header("retry-after", "30"))
                .when_empty(202),
        )
        .prevent_stray_requests();
    for _ in 0..20 {
        klaviyo.send(event()).await.unwrap();
    }
    work(&app).await;
    // One request met the limit; the other nineteen jobs waited without one.
    http.assert_sent_count(1);
    assert_eq!(rows().await, (20, 0));
    app.travel(36.seconds());
    work(&app).await;
    http.assert_sent_count(21);
    assert_eq!(rows().await, (0, 0));
}

#[laravel::test(app = create)]
async fn three_errors_fail_the_job_and_delivery_failed_fires_once(app: Application) {
    app.freeze_time();
    let capture = Capture::install();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let failure = json!({ "errors": [{
        "code": "error",
        "title": "sentinel-klaviyo-text",
        "detail": "sentinel-klaviyo-text Sentinel@Example.com +16505550100",
    }] });
    let http = client::fake()
        .with("a.klaviyo.com/api/events", client::response().status(503).json(failure))
        .prevent_stray_requests();
    klaviyo.send(event()).await.unwrap();
    work(&app).await;
    http.assert_sent_count(1);
    work(&app).await;
    http.assert_sent_count(1); // the 10-second backoff
    app.travel(11.seconds());
    work(&app).await;
    http.assert_sent_count(2);
    assert_eq!(rows().await, (1, 0));
    events.assert_not_dispatched::<DeliveryFailed>();
    app.travel(61.seconds());
    work(&app).await;
    http.assert_sent_count(3);
    assert_eq!(rows().await, (0, 1));
    events.assert_dispatched_times::<DeliveryFailed>(1);
    events.assert_dispatched_where::<DeliveryFailed>(|event| {
        event.operation == OperationKind::Event
            && event.reference.as_deref() == Some("order-17")
            && event.error == "Klaviyo rejected the request: HTTP 503 [error]"
    });
    app.travel(1.hours());
    work(&app).await;
    http.assert_sent_count(3);

    assert_no_sentinel(&failed_error().await);
    let logged = capture.text();
    assert!(logged.contains("klaviyo: an operation failed for good"), "{logged}");
    assert!(logged.contains("will be retried"), "{logged}");
    assert_no_sentinel(&logged);
}

#[laravel::test(app = create)]
async fn a_permanent_error_fails_after_one_request(app: Application) {
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let rejected = json!({ "errors": [{
        "code": "invalid",
        "detail": "sentinel-klaviyo-text",
        "source": { "pointer": "/data/attributes/metric" },
    }] });
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/events",
            client::response().status(400).json(rejected),
        )
        .prevent_stray_requests();
    klaviyo.send(event()).await.unwrap();
    work(&app).await;
    http.assert_sent_count(1);
    assert_eq!(rows().await, (0, 1));
    events.assert_dispatched_times::<DeliveryFailed>(1);
    events.assert_dispatched_where::<DeliveryFailed>(|event| {
        event.error == "Klaviyo rejected the request: HTTP 400 [invalid at /data/attributes/metric]"
    });
    assert_no_sentinel(&failed_error().await);
}

#[laravel::test(app = create)]
async fn a_job_that_waits_past_its_window_fails_and_says_so(app: Application) {
    app.freeze_time();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/events",
            client::response().status(429).header("retry-after", "60"),
        )
        .prevent_stray_requests();
    klaviyo.send(event()).await.unwrap();
    work(&app).await;
    app.travel(25.hours());
    work(&app).await;
    http.assert_sent_count(1);
    assert_eq!(rows().await, (0, 1));
    events.assert_dispatched_times::<DeliveryFailed>(1);
    events.assert_dispatched_where::<DeliveryFailed>(|event| {
        event.error == "the retry window ended before Klaviyo accepted the operation"
    });
}

#[laravel::test(app = create)]
async fn a_wait_past_the_window_holds_the_endpoint_for_the_next_job(app: Application) {
    app.freeze_time();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/events",
            client::response().status(429).header("retry-after", "86400"),
        )
        .prevent_stray_requests();
    klaviyo.send(event()).await.unwrap();
    work(&app).await;
    // No retry can come inside the job's 24 hours: it fails now.
    http.assert_sent_count(1);
    assert_eq!(rows().await, (0, 1));
    events.assert_dispatched_times::<DeliveryFailed>(1);
    events.assert_dispatched_where::<DeliveryFailed>(|event| {
        event.error == "Klaviyo's rate limit was reached (retry after 86400 seconds)"
    });
    // The hold was published before the job failed: a job queued a second later makes no request.
    app.travel(1.seconds());
    klaviyo.send(event()).await.unwrap();
    work(&app).await;
    http.assert_sent_count(1);
    assert_eq!(rows().await, (1, 1));
    app.travel(1.hours());
    work(&app).await;
    http.assert_sent_count(1);
}

#[laravel::test(app = create)]
async fn a_retry_sends_the_same_unique_id_and_time(app: Application) {
    app.freeze_time();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/events", client::sequence().push(503).when_empty(202))
        .prevent_stray_requests();
    let sent_at = laravel::now().timestamp().as_second();
    klaviyo.send(event()).await.unwrap();
    app.travel(3.seconds());
    work(&app).await;
    app.travel(11.seconds());
    work(&app).await;
    let bodies: Vec<Value> = http
        .sent()
        .iter()
        .map(|request| request.json::<Value>().unwrap())
        .collect();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0], bodies[1]);
    let attributes = &bodies[0]["data"]["attributes"];
    assert!(attributes["unique_id"].as_str().is_some_and(|id| !id.is_empty()));
    // The time of the `send` call, three seconds before the first attempt.
    let time = laravel::time::Timestamp::from_second(sent_at).unwrap().to_string();
    assert_eq!(attributes["time"], json!(time));
}

#[laravel::test(app = create)]
async fn an_import_that_is_retried_is_not_sent_after_a_newer_one(app: Application) {
    app.freeze_time();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/profile-import",
            client::sequence().push(503).push(503).when_empty(imported()),
        )
        .prevent_stray_requests();
    let profile = |step: i64, reference: &str| {
        Profile::new()
            .email("a@example.test")
            .property("step", step)
            .reference(reference)
    };
    klaviyo.send(profile(1, "first")).await.unwrap();
    app.travel(6.seconds());
    work(&app).await; // 503
    app.travel(11.seconds());
    work(&app).await; // 503 again: the third attempt is due a minute later
    klaviyo.send(profile(2, "second")).await.unwrap();
    app.travel(6.seconds());
    work(&app).await; // the newer import is accepted
    assert_eq!(steps(&http), [1, 1, 2]);
    // The older import's third attempt comes after the newer one was accepted.
    app.travel(6.minutes());
    work(&app).await;
    assert_eq!(steps(&http), [1, 1, 2]);
    assert_eq!(rows().await, (0, 0));
    events.assert_dispatched_times::<DeliveryFailed>(1);
    events.assert_dispatched_where::<DeliveryFailed>(|event| {
        event.operation == OperationKind::Profile
            && event.reference.as_deref() == Some("first")
            && event.error == SUPERSEDED
    });
    events.assert_dispatched_where::<Delivered>(|event| event.reference.as_deref() == Some("second"));
}

#[laravel::test(app = create)]
async fn an_email_only_import_is_not_sent_after_one_by_the_same_email_and_an_id(app: Application) {
    app.freeze_time();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/profile-import",
            client::sequence().push(503).push(503).when_empty(imported()),
        )
        .prevent_stray_requests();
    klaviyo
        .send(
            Profile::new()
                .email("a@example.test")
                .property("step", 1)
                .reference("email-only"),
        )
        .await
        .unwrap();
    app.travel(6.seconds());
    work(&app).await; // 503
    app.travel(11.seconds());
    work(&app).await; // 503 again
    // A newer import names the person by the profile ID and the email.
    klaviyo
        .send(Profile::new().id("01ID").email("a@example.test").property("step", 2))
        .await
        .unwrap();
    app.travel(6.seconds());
    work(&app).await;
    assert_eq!(steps(&http), [1, 1, 2]);
    app.travel(2.minutes());
    work(&app).await;
    // The older one found the newer stamp under the email.
    assert_eq!(steps(&http), [1, 1, 2]);
    assert_eq!(rows().await, (0, 0));
    events.assert_dispatched_times::<DeliveryFailed>(1);
    events.assert_dispatched_where::<DeliveryFailed>(|event| {
        event.reference.as_deref() == Some("email-only") && event.error == SUPERSEDED
    });
}

#[laravel::test(app = create)]
async fn a_queued_import_is_not_sent_after_a_newer_send_now(app: Application) {
    app.freeze_time();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/profile-import", imported())
        .prevent_stray_requests();
    klaviyo
        .send(Profile::new().email("a@example.test").property("step", 1))
        .await
        .unwrap();
    app.travel(2.seconds());
    let receipt = klaviyo
        .send_now(Profile::new().email("a@example.test").property("step", 2))
        .await
        .unwrap();
    assert_eq!(receipt.profile_id.as_deref(), Some("01ID"));
    app.travel(10.seconds());
    work(&app).await;
    assert_eq!(steps(&http), [2]);
    assert_eq!(rows().await, (0, 0));
    events.assert_dispatched_times::<DeliveryFailed>(1);
    events.assert_dispatched_where::<DeliveryFailed>(|event| event.error == SUPERSEDED);
}

#[laravel::test(app = create)]
async fn ten_sends_of_one_profile_make_ten_requests(app: Application) {
    app.freeze_time();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/profile-import", imported())
        .prevent_stray_requests();
    for number in 1..=10 {
        klaviyo
            .send(Profile::new().email("Sentinel@Example.com").property("step", number))
            .await
            .unwrap();
    }
    klaviyo
        .send(Profile::new().email("other@example.test").property("step", 0))
        .await
        .unwrap();
    assert_eq!(rows().await, (11, 0));
    // No import is dropped or merged: each is sent, in the order of the calls.
    work(&app).await;
    assert_eq!(steps(&http), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0]);
    assert_eq!(rows().await, (0, 0));
    events.assert_dispatched_times::<Delivered>(11);
    events.assert_not_dispatched::<DeliveryFailed>();
}

fn with_a_second_database() -> Application {
    on_sqlite()
        .with_config(|config, _| {
            config.database.add_connection(
                "transaction-only",
                laravel::config::database::ConnectionConfig::new("sqlite::memory:"),
            );
        })
        .create()
}

#[laravel::test(app = with_a_second_database)]
async fn a_push_held_until_a_commit_does_not_replace_a_newer_import(app: Application) {
    // The older `send` runs in a transaction, so its push waits for the commit. The newer `send`
    // pushes first. The newer import is the one sent.
    app.freeze_time();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/profile-import", imported())
        .prevent_stray_requests();
    let (older_sent, older_sent_done) = tokio::sync::oneshot::channel();
    let (newer_pushed, newer_pushed_done) = tokio::sync::oneshot::channel();
    let database = db::connection("transaction-only").unwrap();
    let (older, ()) = tokio::join!(
        database.transaction(async |_| {
            klaviyo
                .send(Profile::new().email("person@example.test").property("step", 1))
                .await
                .unwrap();
            older_sent.send(()).unwrap();
            newer_pushed_done.await.unwrap();
            Ok(())
        }),
        async {
            older_sent_done.await.unwrap();
            app.travel(1.seconds());
            klaviyo
                .send(Profile::new().email("person@example.test").property("step", 2))
                .await
                .unwrap();
            assert_eq!(rows().await, (1, 0));
            newer_pushed.send(()).unwrap();
        },
    );
    older.unwrap();
    assert_eq!(rows().await, (2, 0));
    app.travel(6.seconds());
    work(&app).await;
    assert_eq!(steps(&http), [2]);
    assert_eq!(rows().await, (0, 0));
}

#[laravel::test(app = create)]
async fn a_list_member_is_one_job_and_its_failure_is_reported_once(app: Application) {
    app.freeze_time();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/profile-import", imported())
        .with(
            "a.klaviyo.com/api/lists/*",
            client::sequence()
                .push(client::response().status(429).header("retry-after", "5"))
                .push(204)
                .when_empty(503),
        )
        .prevent_stray_requests();
    let member = || ListMembers::new("Y6nRLr", Member::Email("a@example.test".into())).reference("user-42");
    klaviyo.send(member()).await.unwrap();
    assert_eq!(rows().await, (1, 0));
    // One job, two requests; the list limit releases it, and no other job is pushed.
    work(&app).await;
    http.assert_sent_count(2);
    assert_eq!(rows().await, (1, 0));
    app.travel(10.seconds());
    work(&app).await;
    http.assert_sent_count(4);
    assert_eq!(rows().await, (0, 0));
    events.assert_dispatched_times::<Delivered>(1);
    events.assert_dispatched_where::<Delivered>(|event| {
        event.operation == OperationKind::AddToList
            && event.profile_id.as_deref() == Some("01ID")
            && event.reference.as_deref() == Some("user-42")
    });

    // The list request fails three times: the job fails for good, once.
    klaviyo.send(member()).await.unwrap();
    work(&app).await;
    app.travel(11.seconds());
    work(&app).await;
    app.travel(61.seconds());
    work(&app).await;
    assert_eq!(rows().await, (0, 1));
    events.assert_dispatched_times::<DeliveryFailed>(1);
    events.assert_dispatched_where::<DeliveryFailed>(|event| {
        event.operation == OperationKind::AddToList && event.error == "Klaviyo answered with HTTP 503"
    });
    // Each attempt repeated the identifier-only import.
    let imports = http
        .sent()
        .iter()
        .filter(|request| request.url().ends_with("/api/profile-import"))
        .count();
    assert_eq!(imports, 5);
}

#[laravel::test(app = create)]
async fn a_push_that_fails_is_reported_without_the_drivers_text(app: Application) {
    let capture = Capture::install();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake().prevent_stray_requests();
    // The marker is this test's own text, not a shared sentinel: the database layer logs the
    // statement, and the capture serves the whole test binary.
    db::query!(
        "CREATE TRIGGER jobs_full BEFORE INSERT ON jobs BEGIN SELECT RAISE(ABORT, 'no room for Triggertext'); END"
    )
    .statement()
    .await
    .unwrap();
    for operation in [Queued::from(event()), Profile::new().email("a@example.test").into()] {
        let error = klaviyo.send(operation).await.unwrap_err();
        let Error::Queue { error: inner } = &error else {
            panic!("{error:?}");
        };
        // The driver's error holds the text: the positive control.
        assert!(format!("{inner:?}").contains("Triggertext"), "{inner:?}");
        assert_eq!(error.to_string(), "the operation could not be queued");
        assert_eq!(format!("{error:?}"), "Error(the operation could not be queued)");
    }
    http.assert_nothing_sent();
    assert_eq!(rows().await, (0, 0));
    // Only the test's own statement is logged with the text.
    let text = capture.text();
    let lines: Vec<&str> = text.lines().filter(|line| line.contains("Triggertext")).collect();
    assert!(lines.iter().all(|line| line.contains("CREATE TRIGGER")), "{lines:?}");
}

#[laravel::test(app = create)]
async fn a_payload_that_does_not_fit_fails_with_a_fixed_message(app: Application) {
    let capture = Capture::install();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake().prevent_stray_requests();
    klaviyo
        .send(Event::new("Placed Order", Profile::new().email("a@example.test")).unique_id("u-1"))
        .await
        .unwrap();
    // As a changed row would hold it: a string where an object belongs.
    let (from, to) = ("\"properties\":{}", "\"properties\":\"Sentinel@Example.com\"");
    let updated = db::query!("UPDATE jobs SET payload = replace(payload, {from}, {to})")
        .update()
        .await
        .unwrap();
    assert_eq!(updated, 1);
    work(&app).await;
    http.assert_nothing_sent();
    assert_eq!(rows().await, (0, 1));
    let error = failed_error().await;
    assert!(
        error.ends_with("the stored operation does not fit this version of the package"),
        "{error}"
    );
    assert_no_sentinel(&error);
    // The worker rebuilds no job from it, so there is no delivery event.
    events.assert_not_dispatched::<DeliveryFailed>();
    let logged = capture.text();
    assert!(logged.contains("klaviyo.deliver"), "{logged}");
    assert_no_sentinel(&logged);
}

static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The message of the panicking listener. No output of the worker may hold it.
const LISTENER_PANIC: &str = "Listenerpanictext";

fn with_stalling_and_panicking_listeners() -> Application {
    on_sqlite()
        .with_events(|events, _| {
            events.listen(async |_: Listened<Delivered>| -> laravel::Result<()> {
                laravel::task::sleep(60.seconds()).await;
                Ok(())
            });
            events.listen(async |event: Listened<DeliveryFailed>| -> laravel::Result<()> {
                SEEN.lock().unwrap().push(event.error.clone());
                panic!("{LISTENER_PANIC}");
            });
        })
        .create()
}

#[laravel::test(app = with_stalling_and_panicking_listeners)]
async fn a_stalled_or_panicking_listener_changes_nothing(app: Application) {
    app.freeze_time();
    let capture = Capture::install();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/events", client::sequence().push(202).when_empty(400))
        .prevent_stray_requests();
    // A `Delivered` listener that does not finish: the job is still done after five seconds.
    klaviyo.send(event()).await.unwrap();
    work(&app).await;
    http.assert_sent_count(1);
    assert_eq!(rows().await, (0, 0));
    let text = capture.text();
    assert!(
        text.contains("klaviyo: a delivery listener did not finish in five seconds"),
        "{text}"
    );
    app.travel(10.minutes());
    work(&app).await;
    http.assert_sent_count(1);

    // A `DeliveryFailed` listener that panics: the job is failed once and stays failed.
    klaviyo.send(event()).await.unwrap();
    work(&app).await;
    http.assert_sent_count(2);
    assert_eq!(rows().await, (0, 1));
    assert_eq!(SEEN.lock().unwrap().as_slice(), ["Klaviyo answered with HTTP 400"]);
    let text = capture.text();
    assert!(text.contains("klaviyo: a delivery listener panicked"), "{text}");
}

#[test]
fn a_listener_panic_message_is_not_printed() {
    // The test above again, in a process of its own whose output is not captured, as a worker's.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_stalled_or_panicking_listener_changes_nothing",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && text.contains("1 passed"), "{text}");
    assert!(!text.contains(LISTENER_PANIC), "{text}");
}

#[laravel::test(app = create)]
async fn a_busy_producer_does_not_drop_a_newer_import_from_another_process(app: Application) {
    app.freeze_time();
    let events = laravel::event::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let http = client::fake()
        .with("a.klaviyo.com/api/profile-import", imported())
        .prevent_stray_requests();
    let wall = laravel::now().timestamp().as_millisecond();
    let profile = |step| Profile::new().email("busy@example.test").property("step", step);
    // More than a thousand operations in one millisecond, then an import.
    for _ in 0..1_100 {
        klaviyo.send(event()).await.unwrap();
    }
    klaviyo.send(profile(1)).await.unwrap();
    // The import's time is the wall clock's: the operations before it did not move it.
    let at = db::query!("SELECT json_extract(payload, '$.data.stored.stamp.at') FROM jobs ORDER BY id DESC LIMIT 1")
        .scalar::<i64>()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(at, wall);
    db::query!("DELETE FROM jobs WHERE id != (SELECT MAX(id) FROM jobs)")
        .delete()
        .await
        .unwrap();
    work(&app).await;
    assert_eq!(steps(&http), [1]);
    // A second later, another process queues a newer import of the same profile, at its wall clock.
    app.travel(1.seconds());
    klaviyo.send(profile(2)).await.unwrap();
    let later = wall + 1_000;
    db::query!(
        "UPDATE jobs SET payload = json_set(payload, '$.data.stored.stamp.at', {later}, '$.data.stored.stamp.process', 'another process')"
    )
    .update()
    .await
    .unwrap();
    work(&app).await;
    assert_eq!(steps(&http), [1, 2]);
    assert_eq!(rows().await, (0, 0));
    events.assert_not_dispatched::<DeliveryFailed>();
}
