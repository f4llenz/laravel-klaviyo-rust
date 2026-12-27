//! The queued jobs, the waits for Klaviyo's rate limits, and the delivery events.
use std::fmt;

use laravel::config::queue::ConnectionConfig;
use laravel::container::Inject;
use laravel::prelude::*;
use laravel::queue::{Attempt, Job, Queueable, job};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::client::{Failure, Klaviyo, import_guards};
use crate::error::Error;
use crate::guard;
use crate::operation::{Operation, OperationKind, Queued};
use crate::profile::Redacted;

/// The wait, in seconds, after a 429 without a `Retry-After` of whole seconds.
const DEFAULT_WAIT: i64 = 10;

/// The message of a stored payload that does not fit. Serde's own message can repeat the input.
const DOES_NOT_FIT: &str = "the stored operation does not fit this version of the package";

/// Klaviyo accepted an operation. `Debug` does not print `reference`.
#[derive(Clone, laravel::event::Event)]
pub struct Delivered {
    /// Which operation it was.
    pub operation: OperationKind,
    /// The application's reference of the operation.
    pub reference: Option<String>,
    /// The profile ID Klaviyo answered with, after a profile import or a list add.
    pub profile_id: Option<String>,
}

/// An operation will not be sent: the job failed for good, the package was turned off while it
/// waited, or a newer import of the profile was already sent. `Debug` does not print `reference`.
#[derive(Clone, laravel::event::Event)]
pub struct DeliveryFailed {
    /// Which operation it was.
    pub operation: OperationKind,
    /// The application's reference of the operation.
    pub reference: Option<String>,
    /// Why: the package's error text, or a fixed text. It holds no personal data, no key and no
    /// text of Klaviyo's.
    pub error: String,
}

impl fmt::Debug for Delivered {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Delivered")
            .field("operation", &self.operation)
            .field("reference", &Redacted(&self.reference))
            .field("profile_id", &self.profile_id)
            .finish()
    }
}

impl fmt::Debug for DeliveryFailed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DeliveryFailed")
            .field("operation", &self.operation)
            .field("reference", &Redacted(&self.reference))
            .field("error", &self.error)
            .finish()
    }
}

/// What a job stores: the operation and, for a profile import, the stamp `send` gave it. The stored
/// form has no place for a consent change.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Stored {
    pub(crate) operation: Queued,
    /// The order of a profile import; `None` for any other operation.
    pub(crate) stamp: Option<guard::Stamp>,
}

/// A payload that does not fit gives one fixed message, never serde's. A field of another shape,
/// such as an earlier build's, does not fit.
impl<'de> Deserialize<'de> for Stored {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Form {
            operation: Queued,
            stamp: Option<guard::Stamp>,
        }
        let value = serde_json::Value::deserialize(deserializer).map_err(|_| D::Error::custom(DOES_NOT_FIT))?;
        let Form { operation, stamp } = serde_json::from_value(value).map_err(|_| D::Error::custom(DOES_NOT_FIT))?;
        Ok(Self { operation, stamp })
    }
}

/// One operation, queued. Crate-private: applications call `Klaviyo::send`.
#[derive(Debug, Queueable)]
pub(crate) struct Deliver {
    pub(crate) stored: Stored,
}

#[job(name = "klaviyo.deliver", retry_for = 24.hours(), max_errors = 3,
      backoff = [10.seconds(), 1.minutes(), 5.minutes()], timeout = 45.seconds())]
impl Deliver {
    async fn handle(self, klaviyo: Inject<Klaviyo>, attempt: &Attempt) -> laravel::Result<()> {
        run(self.stored, &klaviyo, attempt, window::<Self>()).await
    }

    async fn failed(self, error: &laravel::Error) {
        report_failure(&self.stored.operation.into(), Self::NAME, error).await;
    }
}

/// The job's `retry_for`, in seconds.
fn window<J: Job>() -> i64 {
    J::options()
        .retry_for
        .map(std::time::Duration::from)
        .and_then(|window| i64::try_from(window.as_secs()).ok())
        .unwrap_or(i64::MAX)
}

/// Up to four seconds, so released jobs do not all come back in the same second.
fn jitter() -> i64 {
    i64::try_from(laravel::str::uuid().as_u128() % 5).unwrap_or(0)
}

/// Seconds, rounded up, of a wait in milliseconds.
fn seconds(wait_ms: i64) -> i64 {
    wait_ms.saturating_add(999) / 1000
}

/// One attempt of the job.
async fn run(stored: Stored, klaviyo: &Klaviyo, attempt: &Attempt, window: i64) -> laravel::Result<()> {
    let (operation, stamp) = (Operation::from(stored.operation), stored.stamp);
    let (kind, reference) = (operation.kind(), operation.reference().map(str::to_owned));
    let failed = |error: Error| DeliveryFailed {
        operation: kind,
        reference: reference.clone(),
        error: error.to_string(),
    };
    // The settings changed while the job waited.
    if !klaviyo.is_enabled() {
        notify(failed(Error::Disabled)).await;
        attempt.delete();
        return Ok(());
    }
    if let Err(reason) = operation.validate(laravel::now().timestamp().as_second()) {
        attempt.fail(Error::Invalid(reason));
        return Ok(());
    }
    // Deleted, not failed: a `failed_jobs` row would let `queue:retry` send the old import later.
    if let Some(stamp) = &stamp
        && guard::superseded(&operation.guards(), stamp).await
    {
        notify(failed(Error::Superseded)).await;
        attempt.delete();
        return Ok(());
    }
    let sync = matches!(
        laravel::config().queue.connections.get(attempt.connection()),
        Some(ConnectionConfig::Sync)
    );
    // A wait that no retry inside the job's window can outlast fails the job; any other releases it.
    let wait_out = |wait_ms: i64, retry_after: Option<u64>| {
        let wait = seconds(wait_ms);
        if wait >= window {
            attempt.fail(Error::RateLimited { retry_after });
        } else {
            attempt.release((wait + jitter()).seconds());
        }
    };
    // An endpoint of the operation is held: wait without a request.
    if !sync && let Some(wait_ms) = guard::wait_ms(&operation.endpoints()).await {
        wait_out(wait_ms, u64::try_from(seconds(wait_ms)).ok());
        return Ok(());
    }
    match klaviyo.deliver(&operation, !sync).await {
        Ok(receipt) => {
            if let Some(stamp) = &stamp {
                guard::write_stamp(&import_guards(&operation, &receipt), stamp).await;
            }
            notify(Delivered {
                operation: kind,
                reference,
                profile_id: receipt.profile_id,
            })
            .await;
            Ok(())
        }
        Err(Failure::Held { wait_ms }) => {
            wait_out(wait_ms, u64::try_from(seconds(wait_ms)).ok());
            Ok(())
        }
        Err(Failure::Failed {
            endpoint,
            error: Error::RateLimited { retry_after },
        }) => {
            // `Retry-After` is a floor, counted from now, after the response. Above a year it is
            // taken as a year, so the arithmetic stays in range.
            let wait = retry_after.map_or(DEFAULT_WAIT, |wait| {
                i64::try_from(wait).unwrap_or(i64::MAX).clamp(1, guard::LONGEST_HOLD)
            });
            // First tell the endpoint's other jobs, then decide this one.
            guard::hold(endpoint, wait).await;
            if sync {
                return Err(Error::RateLimited { retry_after }.into());
            }
            wait_out(wait.saturating_mul(1000), retry_after);
            Ok(())
        }
        Err(Failure::Failed { error, .. }) if error.is_transient() => Err(error.into()),
        Err(Failure::Failed { error, .. }) => {
            attempt.fail(error);
            Ok(())
        }
    }
}

/// The text of a final failure: the package's own error, or a fixed text. A framework error's own
/// text is never copied: it can hold a panic message.
fn failure_text(job: &str, error: &laravel::Error) -> String {
    if let Some(own) = error.downcast_ref::<Error>() {
        return own.to_string();
    }
    if error.downcast_ref::<laravel::queue::JobTimedOut>().is_some() {
        return "the job timed out".to_owned();
    }
    // The worker's text for a job that came back after its window. It names the job and no data.
    if error.to_string() == format!("`{job}` has run past its `retry_for`") {
        return "the retry window ended before Klaviyo accepted the operation".to_owned();
    }
    "the job failed with an error that is not the package's own".to_owned()
}

/// The body of the `failed` hook: one log line and one `DeliveryFailed`.
async fn report_failure(operation: &Operation, job: &str, error: &laravel::Error) {
    let text = failure_text(job, error);
    tracing::warn!(operation = ?operation.kind(), error = %text, "klaviyo: an operation failed for good");
    notify(DeliveryFailed {
        operation: operation.kind(),
        reference: operation.reference().map(str::to_owned),
        error: text,
    })
    .await;
}

/// Dispatches a delivery event, best effort: a listener's error, panic or stall is logged with a
/// fixed text and never changes how the job settles. A listener's panic is caught without the
/// panic hook, so its message is not printed.
async fn notify<E: Send + Sync + 'static>(event: E) {
    let mut listeners = laravel::task::spawn(laravel_core::errors::panic::catch_unwind(laravel::event::dispatch(
        event,
    )));
    match laravel::task::timeout(5.seconds(), &mut listeners).await {
        Ok(Ok(Ok(Ok(())))) => {}
        Ok(Ok(Ok(Err(_)))) => tracing::warn!("klaviyo: a delivery listener failed"),
        Ok(Ok(Err(_)) | Err(_)) => tracing::warn!("klaviyo: a delivery listener panicked"),
        Err(_) => {
            listeners.abort();
            tracing::warn!("klaviyo: a delivery listener did not finish in five seconds");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ops::RangeInclusive;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;

    use laravel::http::client;
    use laravel::testing::TestJobResult;
    use laravel::testing::prelude::*;

    use super::*;
    use crate::{Event, ListMembers, Member, Profile};

    fn with(envs: &[(&'static str, &'static str)]) -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(|providers| {
                providers.add(crate::KlaviyoServiceProvider);
            })
            .with_envs([("KLAVIYO_PRIVATE_API_KEY", "pk_sentinel-key")])
            .with_envs(envs.iter().copied())
            .create()
    }

    /// An asynchronous connection, so the job waits out holds. `app.job(..)` touches no database.
    fn on_database() -> Application {
        with(&[("QUEUE_CONNECTION", "database")])
    }

    fn on_sync() -> Application {
        with(&[])
    }

    fn with_queue_settings() -> Application {
        with(&[
            ("QUEUE_CONNECTION", "database"),
            ("KLAVIYO_QUEUE_CONNECTION", "redis"),
            ("KLAVIYO_QUEUE", "klaviyo"),
        ])
    }

    fn turned_off() -> Application {
        with(&[("KLAVIYO_ENABLED", "false")])
    }

    fn stored(operation: impl Into<Queued>) -> Stored {
        let operation = operation.into();
        Stored {
            stamp: matches!(operation, Queued::Profile(_)).then(guard::stamp),
            operation,
        }
    }

    fn deliver(operation: impl Into<Queued>) -> Deliver {
        Deliver {
            stored: stored(operation),
        }
    }

    fn event_job() -> Deliver {
        deliver(Event::new("Placed Order", Profile::new().email("Sentinel@Example.com")).time(1_796_332_326))
    }

    fn imported(id: &str) -> client::FakeResponse {
        client::response().json(json!({ "data": { "type": "profile", "id": id } }))
    }

    /// Whether the job was released for a number of seconds in `seconds`.
    fn released_in(ran: &TestJobResult, seconds: RangeInclusive<i64>) -> bool {
        seconds
            .into_iter()
            .any(|seconds| catch_unwind(AssertUnwindSafe(|| ran.assert_released_after(seconds.seconds()))).is_ok())
    }

    /// Runs a future that does not wait, from code that is not async (a fake's response closure).
    fn at_once<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut context) {
                return output;
            }
        }
    }

    #[test]
    fn the_options_are_read_back() {
        let options = <Deliver as Job>::options();
        assert_eq!(options.tries, None);
        assert_eq!(options.max_errors, Some(3));
        assert!(options.debounce_for.is_none());
        // A unique job's dispatch can queue nothing, and `send` would still return `Ok`.
        assert!(options.unique_for.is_none());
        assert_eq!(window::<Deliver>(), 86_400);
    }

    #[laravel::test(app = with_queue_settings)]
    async fn send_pushes_one_job_per_operation_on_the_connection_and_queue_of_the_settings(app: Application) {
        let queue = laravel::queue::fake();
        let klaviyo = app.resolve::<Klaviyo>().await;
        klaviyo.send(Profile::new().email("a@example.test")).await.unwrap();
        klaviyo
            .send(Event::new("Placed Order", Profile::new().email("a@example.test")))
            .await
            .unwrap();
        klaviyo
            .send(ListMembers::new("L", Member::Email("a@example.test".into())))
            .await
            .unwrap();
        queue.assert_pushed_times::<Deliver>(3);
        queue.assert_pushed_where::<Deliver>(|job| {
            job.connection() == "redis"
                && job.queue() == "klaviyo"
                && matches!(job.job().stored.operation, Queued::Profile(_))
                && job
                    .job()
                    .stored
                    .stamp
                    .as_ref()
                    .is_some_and(|stamp| stamp.at > 0 && stamp.id.len() == 36)
        });
        // Only a profile import takes a stamp.
        queue.assert_pushed_where::<Deliver>(|job| {
            job.connection() == "redis"
                && job.queue() == "klaviyo"
                && matches!(&job.job().stored.operation, Queued::Event(event) if event.time.is_some())
                && job.job().stored.stamp.is_none()
        });
        queue.assert_pushed_where::<Deliver>(|job| {
            matches!(&job.job().stored.operation, Queued::AddToList(_)) && job.job().stored.stamp.is_none()
        });
    }

    #[laravel::test(app = turned_off)]
    async fn a_disabled_service_and_the_fake_push_nothing(app: Application) {
        let queue = laravel::queue::fake();
        let klaviyo = app.resolve::<Klaviyo>().await;
        klaviyo.send(Profile::new().email("a@example.test")).await.unwrap();
        Klaviyo::fake()
            .send(Profile::new().email("a@example.test"))
            .await
            .unwrap();
        queue.assert_nothing_pushed();
    }

    #[laravel::test(app = on_database)]
    async fn the_jobs_print_no_personal_data(app: Application) {
        let _ = app;
        let profile = Profile::new()
            .email("Sentinel@Example.com")
            .phone_number("+16505550100")
            .first_name("Sentinelname")
            .property("note", "Sentinelnote");
        let import = deliver(profile.clone().reference("Sentinelreference"));
        let event = deliver(
            Event::new("Sentinelmetric", profile)
                .unique_id("Sentinelunique")
                .value(1.0, "Sentinelcurrency")
                .reference("Sentinelreference"),
        );
        let member = deliver(ListMembers::new("Sentinellist", Member::ProfileId("Sentinelid".into())));
        // The delivery events keep the reference on their public field, and `Debug` leaves it out.
        let delivered = Delivered {
            operation: OperationKind::Profile,
            reference: Some("Sentinelreference".into()),
            profile_id: None,
        };
        let failed = DeliveryFailed {
            operation: OperationKind::Profile,
            reference: Some("Sentinelreference".into()),
            error: "fixed".into(),
        };
        let text = format!("{import:?} {event:?} {member:?} {delivered:?} {failed:?}").to_lowercase();
        for sentinel in [
            "sentinel@example.com",
            "+16505550100",
            "16505550100",
            "sentinelname",
            "sentinelnote",
            "sentinelreference",
            "sentinelmetric",
            "sentinelunique",
            "sentinelcurrency",
            "sentinellist",
            "sentinelid",
        ] {
            assert!(!text.contains(sentinel), "{sentinel} in {text}");
        }
        assert!(text.contains("[redacted]"));
    }

    #[test]
    fn a_stored_operation_that_does_not_fit_gives_one_fixed_message() {
        let wrap = |operation: serde_json::Value| json!({ "operation": operation, "stamp": null });
        let shapes = [
            wrap(json!({ "Profile": "Sentinel@Example.com" })),
            wrap(json!({ "Event": { "metric": 5, "profile": {}, "unique_id": "Sentinel@Example.com" } })),
            wrap(json!({ "Profile": { "properties": "Sentinel@Example.com" } })),
            wrap(json!({ "AddToList": { "list_id": "L", "member": { "Email": 5 } } })),
            // A consent change has no stored form.
            wrap(json!({ "Subscribe": { "email": "Sentinel@Example.com", "email_consent": "Marketing" } })),
            wrap(json!({ "Unsubscribe": { "email": "Sentinel@Example.com", "email_consent": "Marketing" } })),
            json!({ "operation": { "Profile": { "email": "a@example.test" } }, "stamp": "Sentinel@Example.com" }),
            // An earlier build's shape, with the send time and the ID beside the operation.
            json!({ "operation": { "Profile": { "email": "a@example.test" } }, "sent_at": 1, "id": "x" }),
            // The operation alone, without the stamp.
            json!({ "Profile": { "email": "Sentinel@Example.com" } }),
            json!("Sentinel@Example.com"),
        ];
        for shape in shapes {
            let error = serde_json::from_value::<Stored>(shape).unwrap_err().to_string();
            assert_eq!(error, DOES_NOT_FIT);
        }
        let good = Stored {
            operation: Profile::new().email("a@example.test").into(),
            stamp: Some(guard::Stamp {
                at: 1_796_332_326_000,
                process: "p".into(),
                sequence: 7,
                id: "01938a6e-0000-7000-8000-000000000000".into(),
            }),
        };
        let loaded: Stored = serde_json::from_value(serde_json::to_value(&good).unwrap()).unwrap();
        assert_eq!((loaded.operation, loaded.stamp), (good.operation, good.stamp));
    }

    #[test]
    fn the_failure_text_never_copies_a_framework_error() {
        let own = laravel::Error::from(Error::PhoneIgnored);
        assert_eq!(failure_text("klaviyo.deliver", &own), Error::PhoneIgnored.to_string());
        let expired = laravel::Error::msg("`klaviyo.deliver` has run past its `retry_for`");
        assert_eq!(
            failure_text("klaviyo.deliver", &expired),
            "the retry window ended before Klaviyo accepted the operation"
        );
        // Another job's text is not this job's window.
        assert_eq!(
            failure_text("app.other", &expired),
            "the job failed with an error that is not the package's own"
        );
        // Any other text, such as a panic message with customer data, is not copied.
        let panic = laravel::Error::msg("panicked at Sentinel@Example.com");
        assert_eq!(
            failure_text("klaviyo.deliver", &panic),
            "the job failed with an error that is not the package's own"
        );
    }

    #[laravel::test(app = on_database)]
    async fn a_429_releases_the_job_for_retry_after_and_holds_the_endpoint(app: Application) {
        app.freeze_time();
        let http = client::fake()
            .with(
                "a.klaviyo.com/*",
                client::response().status(429).header("retry-after", "37"),
            )
            .prevent_stray_requests();
        let ran = app.job(event_job()).await;
        ran.assert_released();
        // 37 seconds and up to four of jitter.
        assert!(released_in(&ran, 37..=41));
        http.assert_sent_count(1);
        // The next job of the endpoint waits without a request.
        assert!(released_in(&app.job(event_job()).await, 37..=41));
        http.assert_sent_count(1);
        // Another endpoint is not held.
        app.job(deliver(Profile::new().email("a@example.test")))
            .await
            .assert_released();
        http.assert_sent_count(2);
        // After the wait the entry is gone.
        app.travel(2.minutes());
        assert_eq!(guard::wait_ms(&["events"]).await, None);
        app.job(event_job()).await.assert_released();
        http.assert_sent_count(3);
    }

    #[laravel::test(app = on_database)]
    async fn retry_after_is_a_floor_and_a_missing_one_waits_ten_seconds(app: Application) {
        app.freeze_time();
        let http = client::fake()
            .with("a.klaviyo.com/api/events", 429)
            .with(
                "a.klaviyo.com/api/profile-import",
                client::response().status(429).header("retry-after", "7200"),
            )
            .prevent_stray_requests();
        assert!(released_in(&app.job(event_job()).await, 10..=14));
        // Two hours stay two hours.
        let ran = app.job(deliver(Profile::new().email("a@example.test"))).await;
        assert!(released_in(&ran, 7200..=7204));
        // An hour later another job of the endpoint waits the hour that is left, without a request.
        app.travel(1.hours());
        let ran = app.job(deliver(Profile::new().email("b@example.test"))).await;
        assert!(released_in(&ran, 3600..=3604));
        http.assert_sent_count(2);
    }

    #[laravel::test(app = on_database)]
    async fn a_wait_past_the_window_holds_the_endpoint_before_the_job_fails(app: Application) {
        app.freeze_time();
        let events = laravel::event::fake();
        for (header, held_ms) in [
            ("86400", 86_400_000),
            ("172800", 172_800_000),
            // Out of every range: taken as a year, and nothing overflows.
            ("18446744073709551615", guard::LONGEST_HOLD * 1000),
        ] {
            laravel::cache::flush().await.unwrap();
            let http = client::fake()
                .with(
                    "a.klaviyo.com/api/events",
                    client::response().status(429).header("retry-after", header),
                )
                .prevent_stray_requests();
            // No retry of this job can come inside its 24 hours: it fails now.
            app.job(event_job()).await.assert_failed_with::<Error>();
            http.assert_sent_count(1);
            // The hold was published first.
            assert_eq!(guard::wait_ms(&["events"]).await, Some(held_ms), "{header}");
            let next = app.job(event_job()).await;
            http.assert_sent_count(1);
            if held_ms == 86_400_000 {
                // A second later the hold left is under a day: the job is released for it.
                app.travel(1.seconds());
                assert!(released_in(&app.job(event_job()).await, 86_399..=86_403));
                app.freeze_time();
            } else {
                // A hold as long as the job's window fails the job without a request.
                next.assert_failed_with::<Error>();
            }
            http.assert_sent_count(1);
        }
        events.assert_not_dispatched::<Delivered>();
    }

    #[laravel::test(app = on_database)]
    async fn a_shorter_wait_does_not_replace_a_longer_one(app: Application) {
        app.freeze_time();
        let http = client::fake()
            .with(
                "a.klaviyo.com/api/events",
                client::sequence()
                    .push(client::response().status(429).header("retry-after", "60"))
                    .when_empty(202),
            )
            .prevent_stray_requests();
        assert!(released_in(&app.job(event_job()).await, 60..=64));
        // Another worker meets the burst limit: two seconds. The minute stays.
        guard::hold("events", 2).await;
        assert!(released_in(&app.job(event_job()).await, 60..=64));
        app.travel(30.seconds());
        assert!(released_in(&app.job(event_job()).await, 30..=34));
        // A later end replaces it.
        guard::hold("events", 90).await;
        assert!(released_in(&app.job(event_job()).await, 90..=94));
        http.assert_sent_count(1);
    }

    #[laravel::test(app = on_database)]
    async fn a_held_lock_skips_the_write_and_never_writes_without_it(app: Application) {
        app.freeze_time();
        let events = laravel::event::fake();
        let http = client::fake()
            .with(
                "a.klaviyo.com/api/events",
                client::response().status(429).header("retry-after", "90"),
            )
            .with("a.klaviyo.com/api/profile-import", imported("01ID"))
            .prevent_stray_requests();
        // Another worker holds the lock of the entry and has not written yet.
        let contender = laravel::cache::lock("klaviyo:not-before:events:lock", 5.seconds()).unwrap();
        assert!(contender.acquire().await.unwrap());
        // The job waits a second for the lock and writes nothing. It still waits its own 90 seconds.
        assert!(released_in(&app.job(event_job()).await, 90..=94));
        assert_eq!(guard::wait_ms(&["events"]).await, None);
        // The contender writes its value and lets go. Nothing replaced it.
        assert!(contender.release().await.unwrap());
        guard::hold("events", 600).await;
        assert_eq!(guard::wait_ms(&["events"]).await, Some(600_000));

        // A stamp's lock: the import is accepted and reported, the stamp is not written.
        let older = stored(Profile::new().email("a@example.test"));
        let key = format!("klaviyo:latest:{}:lock", guard::keyed("profile|email:a@example.test"));
        let contender = laravel::cache::lock(&key, 5.seconds()).unwrap();
        assert!(contender.acquire().await.unwrap());
        app.travel(1.seconds());
        app.job(deliver(Profile::new().email("a@example.test")))
            .await
            .assert_succeeded();
        events.assert_dispatched_times::<Delivered>(1);
        assert!(contender.release().await.unwrap());
        // With no stamp for the email, the older import by the email is sent.
        app.job(Deliver { stored: older }).await.assert_succeeded();
        http.assert_sent_count(3);
    }

    /// A cache store with only the six required methods, so it has no locks.
    #[derive(Default)]
    struct NoLocks(std::sync::Mutex<std::collections::HashMap<String, String>>);

    impl laravel::cache::Store for NoLocks {
        async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
            Ok(self.0.lock().unwrap().get(key).cloned())
        }
        async fn put(&self, key: &str, value: String, _: std::time::Duration) -> laravel::Result<()> {
            self.0.lock().unwrap().insert(key.to_owned(), value);
            Ok(())
        }
        async fn add(&self, key: &str, value: String, _: std::time::Duration) -> laravel::Result<bool> {
            let mut values = self.0.lock().unwrap();
            let absent = !values.contains_key(key);
            if absent {
                values.insert(key.to_owned(), value);
            }
            Ok(absent)
        }
        async fn increment(&self, _: &str, _: i64) -> laravel::Result<Option<i64>> {
            Ok(None)
        }
        async fn forget(&self, key: &str) -> laravel::Result<bool> {
            Ok(self.0.lock().unwrap().remove(key).is_some())
        }
        async fn flush(&self) -> laravel::Result<()> {
            self.0.lock().unwrap().clear();
            Ok(())
        }
    }

    #[laravel::test(app = on_database)]
    async fn a_store_without_locks_still_keeps_the_later_hold(app: Application) {
        app.freeze_time();
        let manager = laravel::cache::manager();
        manager.add_store(manager.default_store_name().to_owned(), NoLocks::default());
        guard::hold("events", 60).await;
        assert_eq!(guard::wait_ms(&["events"]).await, Some(60_000));
        guard::hold("events", 2).await;
        assert_eq!(guard::wait_ms(&["events"]).await, Some(60_000));
        guard::hold("events", 90).await;
        assert_eq!(guard::wait_ms(&["events"]).await, Some(90_000));
    }

    #[laravel::test(app = on_database)]
    async fn the_wait_is_counted_from_the_response(app: Application) {
        app.freeze_time();
        let app = Arc::new(app);
        let clock = Arc::clone(&app);
        // The response comes eight seconds after the request was sent.
        let _http = client::fake()
            .with("a.klaviyo.com/api/events", move |_: &client::Request| {
                clock.travel(8.seconds());
                client::response().status(429).header("retry-after", "30")
            })
            .prevent_stray_requests();
        assert!(released_in(&app.job(event_job()).await, 30..=34));
        assert_eq!(guard::wait_ms(&["events"]).await, Some(30_000));
    }

    #[laravel::test(app = on_sync)]
    async fn on_sync_a_429_is_an_error_and_not_a_release(app: Application) {
        let http = client::fake()
            .with(
                "a.klaviyo.com/*",
                client::response().status(429).header("retry-after", "37"),
            )
            .prevent_stray_requests();
        app.job(event_job()).await.assert_failed_with::<Error>();
        // The hold is still published for the queued jobs.
        assert!(guard::wait_ms(&["events"]).await.is_some());
        // `sync` reads no hold: the next job asks Klaviyo itself.
        app.job(event_job()).await.assert_failed_with::<Error>();
        http.assert_sent_count(2);
    }

    #[laravel::test(app = on_database)]
    async fn errors_fail_the_attempt_and_an_invalid_stored_operation_makes_no_request(app: Application) {
        let http = client::fake()
            .with("a.klaviyo.com/api/events", 503)
            .with(
                "a.klaviyo.com/api/profile-import",
                client::response()
                    .status(400)
                    .json(json!({ "errors": [{ "code": "invalid", "detail": "sentinel-klaviyo-text" }] })),
            )
            .prevent_stray_requests();
        // `app.job` shows a retried attempt and a final failure alike; the worker tests tell them apart.
        app.job(event_job()).await.assert_failed_with::<Error>();
        http.assert_sent_count(1);
        app.job(deliver(Profile::new().email("a@example.test")))
            .await
            .assert_failed_with::<Error>();
        http.assert_sent_count(2);
        // Stored by another version, or changed in the table: checked again before the request.
        app.job(deliver(Profile::new().first_name("Ann")))
            .await
            .assert_failed_with::<Error>();
        http.assert_sent_count(2);
    }

    #[laravel::test(app = on_database)]
    async fn a_list_member_is_one_job_with_an_identifier_only_import(app: Application) {
        app.freeze_time();
        let queue = laravel::queue::fake();
        let events = laravel::event::fake();
        let http = client::fake()
            .with("a.klaviyo.com/api/profile-import", imported("01PROFILE"))
            .with(
                "a.klaviyo.com/api/lists/*",
                client::sequence()
                    .push(client::response().status(429).header("retry-after", "20"))
                    .when_empty(204),
            )
            .prevent_stray_requests();
        let job = || deliver(ListMembers::new("LISTA", Member::Email("a@example.test".into())).reference("user-42"));
        // The list endpoint is limited: the job is released and pushes no other job.
        assert!(released_in(&app.job(job()).await, 20..=24));
        http.assert_sent_count(2);
        queue.assert_nothing_pushed();
        events.assert_not_dispatched::<Delivered>();
        // While the list endpoint is held, the job makes no request, not even the import.
        assert!(released_in(&app.job(job()).await, 20..=24));
        http.assert_sent_count(2);
        // After the wait both requests are made again.
        app.travel(21.seconds());
        app.job(job()).await.assert_succeeded();
        http.assert_sent_count(4);
        http.assert_sent(|request| {
            request.url().ends_with("/api/profile-import")
                && request.json::<serde_json::Value>().unwrap()
                    == json!({ "data": { "type": "profile", "attributes": { "email": "a@example.test" } } })
        });
        events.assert_dispatched_times::<Delivered>(1);
        events.assert_dispatched_where::<Delivered>(|event| {
            event.operation == OperationKind::AddToList
                && event.profile_id.as_deref() == Some("01PROFILE")
                && event.reference.as_deref() == Some("user-42")
        });
        // With a profile ID the job makes the list request only.
        app.job(deliver(ListMembers::new("LISTA", Member::ProfileId("01KNOWN".into()))))
            .await
            .assert_succeeded();
        http.assert_sent_count(5);
        queue.assert_nothing_pushed();
    }

    #[laravel::test(app = on_database)]
    async fn a_list_hold_published_while_the_import_runs_stops_the_list_request(app: Application) {
        app.freeze_time();
        // Another worker meets the list limit while this job's import is on its way.
        let http = client::fake()
            .with("a.klaviyo.com/api/profile-import", |_: &client::Request| {
                at_once(guard::hold("list-profiles", 45));
                imported("01PROFILE")
            })
            .prevent_stray_requests();
        let job = deliver(ListMembers::new("LISTA", Member::Email("a@example.test".into())));
        assert!(released_in(&app.job(job).await, 45..=49));
        http.assert_sent_count(1);
        http.assert_not_sent(|request| request.url().contains("/api/lists/"));
    }

    #[laravel::test(app = on_database)]
    async fn an_import_limit_holds_a_list_member_before_any_request(app: Application) {
        app.freeze_time();
        let http = client::fake()
            .with(
                "a.klaviyo.com/api/profile-import",
                client::response().status(429).header("retry-after", "15"),
            )
            .prevent_stray_requests();
        let job = || deliver(ListMembers::new("LISTA", Member::ExternalId("user-42".into())));
        assert!(released_in(&app.job(job()).await, 15..=19));
        assert!(released_in(&app.job(job()).await, 15..=19));
        http.assert_sent_count(1);
        // An import without a readable ID fails the attempt; the next one asks again.
        let unconfirmed = client::fake()
            .with(
                "a.klaviyo.com/api/profile-import",
                client::response().status(200).body(""),
            )
            .prevent_stray_requests();
        app.travel(20.seconds());
        app.job(job()).await.assert_failed_with::<Error>();
        unconfirmed.assert_sent_count(1);
    }

    #[laravel::test(app = on_database)]
    async fn an_older_import_of_a_profile_is_not_sent_after_a_newer_one(app: Application) {
        app.freeze_time();
        let events = laravel::event::fake();
        let http = client::fake()
            .with("a.klaviyo.com/api/profile-import", imported("01ID"))
            .with("a.klaviyo.com/api/lists/*", 204)
            .with("a.klaviyo.com/api/events", 202)
            .prevent_stray_requests();
        let older = deliver(
            Profile::new()
                .email("Sentinel@Example.com")
                .property("step", 1)
                .reference("older"),
        );
        app.travel(1.seconds());
        app.job(deliver(
            Profile::new().email("sentinel@example.com").property("step", 2),
        ))
        .await
        .assert_succeeded();
        // Deleted, not failed: no row is left for `queue:retry`.
        app.job(older).await.assert_deleted();
        http.assert_sent_count(1);
        events.assert_dispatched_times::<DeliveryFailed>(1);
        events.assert_dispatched_where::<DeliveryFailed>(|event| {
            event.operation == OperationKind::Profile
                && event.reference.as_deref() == Some("older")
                && event.error == "a newer change for the same profile was already sent"
        });
        // The identifier-only import of a list member is not held by a stamp and writes none.
        let before =
            laravel::cache::get::<guard::Stamp>(&format!("klaviyo:latest:{}", guard::keyed("profile|id:01ID")))
                .await
                .unwrap();
        app.job(deliver(ListMembers::new(
            "L",
            Member::Email("sentinel@example.com".into()),
        )))
        .await
        .assert_succeeded();
        http.assert_sent_count(3);
        let after = laravel::cache::get::<guard::Stamp>(&format!("klaviyo:latest:{}", guard::keyed("profile|id:01ID")))
            .await
            .unwrap();
        assert_eq!(before, after);
        // An event has no stamp, and another profile is not held.
        app.job(event_job()).await.assert_succeeded();
        let mut other = stored(Profile::new().email("other@example.test"));
        other.stamp.as_mut().unwrap().at = 0;
        app.job(Deliver { stored: other }).await.assert_succeeded();
    }

    #[laravel::test(app = on_database)]
    async fn the_stamp_is_kept_under_every_identifier_and_the_returned_id(app: Application) {
        app.freeze_time();
        let http = client::fake()
            .with("a.klaviyo.com/api/profile-import", imported("01ID"))
            .prevent_stray_requests();
        // Older imports of one person, each by one identifier.
        let older = [
            stored(Profile::new().email("ann@example.test").property("step", 1)),
            stored(Profile::new().phone_number("+15005550006").property("step", 1)),
            stored(Profile::new().external_id("user-42").property("step", 1)),
            stored(Profile::new().id("01ID").property("step", 1)),
        ];
        let other = stored(Profile::new().email("other@example.test"));
        app.travel(1.seconds());
        // A newer import by email, phone and external ID; Klaviyo answers with the ID.
        let newer = Profile::new()
            .email("Ann@Example.test")
            .phone_number("+15005550006")
            .external_id("user-42")
            .property("step", 2);
        app.job(deliver(newer)).await.assert_succeeded();
        for stored in older {
            app.job(Deliver { stored }).await.assert_deleted();
        }
        http.assert_sent_count(1);
        app.job(Deliver { stored: other }).await.assert_succeeded();
        http.assert_sent_count(2);
        // An email-only import, after an accepted one by the same email and a profile ID.
        let email_only = stored(Profile::new().email("bea@example.test"));
        app.travel(1.seconds());
        app.job(deliver(Profile::new().id("01BEA").email("bea@example.test")))
            .await
            .assert_succeeded();
        app.job(Deliver { stored: email_only }).await.assert_deleted();
        http.assert_sent_count(3);
    }

    #[laravel::test(app = on_database)]
    async fn two_imports_of_one_millisecond_from_two_processes_are_not_sent_one_after_the_other(app: Application) {
        app.freeze_time();
        let events = laravel::event::fake();
        let http = client::fake()
            .with("a.klaviyo.com/api/profile-import", imported("01ID"))
            .prevent_stray_requests();
        // One process orders two imports of one millisecond by their place.
        let first = stored(Profile::new().email("a@example.test").property("step", 1));
        let mut second = stored(Profile::new().email("a@example.test").property("step", 2));
        let (one, two) = (first.stamp.as_ref().unwrap(), second.stamp.as_mut().unwrap());
        assert_eq!(one.at, two.at);
        // Two processes do not: one millisecond, two processes, two IDs.
        two.process = "another process".into();
        assert_ne!(one.id, two.id);
        app.job(Deliver { stored: second.clone() }).await.assert_succeeded();
        app.job(Deliver { stored: first }).await.assert_deleted();
        http.assert_sent_count(1);
        events.assert_dispatched_times::<DeliveryFailed>(1);
        // The same operation again (a worker died after the request): it is sent again.
        app.job(Deliver { stored: second }).await.assert_succeeded();
        http.assert_sent_count(2);
    }

    #[laravel::test(app = turned_off)]
    async fn a_job_that_runs_after_the_package_was_turned_off_deletes_itself(app: Application) {
        let events = laravel::event::fake();
        let http = client::fake().prevent_stray_requests();
        app.job(event_job()).await.assert_deleted();
        events.assert_dispatched_times::<DeliveryFailed>(1);
        events.assert_dispatched_where::<DeliveryFailed>(|event| event.error == Error::Disabled.to_string());
        http.assert_nothing_sent();
    }
}
