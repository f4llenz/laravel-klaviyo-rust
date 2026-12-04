//! The application's own consent job: its payload is the record ID, and when it runs it loads the
//! consent the person has now and sends that with `send_now`. On the SQLite worker.
mod common;

use common::configure;
use laravel::container::{Inject, Registrar};
use laravel::db;
use laravel::foundation::{ApplicationBuilder, ServiceProvider};
use laravel::http::client;
use laravel::queue::{Attempt, Queueable, job};
use laravel::testing::prelude::*;
use laravel_klaviyo::{EmailConsent, Error, Klaviyo, Operation, SmsConsent, Subscription, Unsubscription};

const CREATE: &str = "profile-subscription-bulk-create-jobs";
const DELETE: &str = "profile-subscription-bulk-delete-jobs";

/// The application's record: the address and number, and what the person consents to now.
struct User {
    email: String,
    phone: Option<String>,
    wants_email: bool,
}

impl User {
    async fn find(id: i64) -> laravel::Result<Option<Self>> {
        let row = db::query!("SELECT email, phone, wants_email FROM users WHERE id = {id}")
            .select_one_as::<(String, Option<String>, i64)>()
            .await?;
        Ok(row.map(|(email, phone, wants_email)| Self {
            email,
            phone,
            wants_email: wants_email != 0,
        }))
    }
}

/// Stores the person's choice, as the application does before it dispatches the job.
async fn save(id: i64, email: &str, phone: Option<&str>, wants_email: bool) {
    let wants_email = i64::from(wants_email);
    db::query!(
        "INSERT INTO users (id, email, phone, wants_email) VALUES ({id}, {email}, {phone}, {wants_email})
         ON CONFLICT (id) DO UPDATE SET email = excluded.email, phone = excluded.phone, wants_email = excluded.wants_email"
    )
    .statement()
    .await
    .unwrap();
}

/// Sends the consent the user has now. The payload is the record ID and nothing else.
#[derive(Debug, Queueable)]
struct SyncConsent {
    user_id: i64,
}

#[job(name = "app.sync-consent", retry_for = 24.hours(), max_errors = 3,
      backoff = [10.seconds(), 1.minutes(), 5.minutes()])]
impl SyncConsent {
    async fn handle(self, klaviyo: Inject<Klaviyo>, attempt: &Attempt) -> laravel::Result<()> {
        let Some(user) = User::find(self.user_id).await? else {
            return Ok(()); // the record is gone: nothing to send
        };
        // The consent as it is now, not as it was when the job was queued.
        let change: Operation = if user.wants_email {
            let grant = Subscription::new().email(&user.email, EmailConsent::Marketing);
            match &user.phone {
                Some(phone) => grant.sms(phone, SmsConsent::Marketing).into(),
                None => grant.into(),
            }
        } else {
            Unsubscription::new().email(&user.email, EmailConsent::Marketing).into()
        };
        match klaviyo.send_now(change).await {
            Ok(_) => Ok(()),
            // Klaviyo's rate limit: come back after the time it names. This is not an error.
            Err(Error::RateLimited { retry_after }) => {
                attempt.release(std::time::Duration::from_secs(retry_after.unwrap_or(10)));
                Ok(())
            }
            // A timeout or a 5xx: the framework retries after the backoff.
            Err(error) if error.is_transient() => Err(error.into()),
            // Anything else will not get better: fail the job now.
            Err(error) => {
                attempt.fail(error);
                Ok(())
            }
        }
    }
}

/// Registers the test's own job, as an application's provider does.
#[derive(Debug, Clone, Copy)]
struct AppProvider;

impl ServiceProvider for AppProvider {
    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"));
    }
}

laravel::db::migrations!(fn migrations = "tests/migrations");

fn on_sqlite() -> ApplicationBuilder {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("klaviyo-consent-{}.sqlite", laravel::str::uuid()));
    configure()
        .with_providers(|providers| {
            providers.add(AppProvider);
        })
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

/// The application's own table.
async fn users_table() {
    db::query!(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, phone TEXT, wants_email INTEGER NOT NULL)"
    )
    .statement()
    .await
    .unwrap();
}

async fn work(app: &Application) {
    app.command("queue:work --stop-when-empty").await.assert_exit_code(0);
}

fn path(request: &client::Request) -> String {
    request.url().rsplit("/api/").next().unwrap_or_default().to_owned()
}

#[laravel::test(app = create)]
async fn a_retried_job_sends_the_consent_the_person_has_now(app: Application) {
    app.freeze_time();
    users_table().await;
    save(1, "Sentinel@Example.com", None, true).await;
    let http = client::fake()
        .with(
            format!("a.klaviyo.com/api/{CREATE}").as_str(),
            client::sequence().push(503).when_empty(202),
        )
        .with(format!("a.klaviyo.com/api/{DELETE}").as_str(), 202)
        .prevent_stray_requests();
    SyncConsent { user_id: 1 }.dispatch().await.unwrap();
    // The queue keeps the record ID and no contact data.
    let stored = db::query!("SELECT payload FROM jobs")
        .select_as::<String>()
        .await
        .unwrap();
    assert!(stored[0].contains("\"user_id\":1"), "{}", stored[0]);
    assert!(
        !stored[0].to_lowercase().contains("sentinel@example.com"),
        "{}",
        stored[0]
    );
    work(&app).await; // the grant meets a 503 and waits ten seconds

    // Two seconds later the person takes the consent back. The application stores that and
    // dispatches the job again.
    app.travel(2.seconds());
    save(1, "Sentinel@Example.com", None, false).await;
    SyncConsent { user_id: 1 }.dispatch().await.unwrap();
    work(&app).await;
    // The first job comes back. It loads the record and sends what is true now: the revocation.
    app.travel(15.seconds());
    work(&app).await;
    let order: Vec<String> = http.sent().iter().map(path).collect();
    assert_eq!(order, [CREATE, DELETE, DELETE]);
    let jobs = db::query!("SELECT COUNT(*) FROM jobs").scalar::<i64>().await.unwrap();
    let failed = db::query!("SELECT COUNT(*) FROM failed_jobs")
        .scalar::<i64>()
        .await
        .unwrap();
    assert_eq!((jobs, failed), (Some(0), Some(0)));
}

#[laravel::test(app = create)]
async fn the_job_waits_for_retry_after_and_retries_a_transient_error(app: Application) {
    app.freeze_time();
    users_table().await;
    save(2, "b@example.test", None, true).await;
    {
        let _http = client::fake()
            .with(
                "a.klaviyo.com/*",
                client::response().status(429).header("retry-after", "37"),
            )
            .prevent_stray_requests();
        app.job(SyncConsent { user_id: 2 })
            .await
            .assert_released_after(37.seconds());
    }
    {
        let _http = client::fake().with("a.klaviyo.com/*", 429).prevent_stray_requests();
        app.job(SyncConsent { user_id: 2 })
            .await
            .assert_released_after(10.seconds());
    }
    {
        let _http = client::fake().with("a.klaviyo.com/*", 503).prevent_stray_requests();
        app.job(SyncConsent { user_id: 2 }).await.assert_failed_with::<Error>();
    }
    let http = client::fake().with("a.klaviyo.com/*", 202).prevent_stray_requests();
    app.job(SyncConsent { user_id: 2 }).await.assert_succeeded();
    http.assert_sent_count(1);
    // A record that is gone sends nothing.
    app.job(SyncConsent { user_id: 404 }).await.assert_succeeded();
    http.assert_sent_count(1);
}

#[laravel::test(app = create)]
async fn an_ignored_phone_number_fails_the_job_at_once(app: Application) {
    users_table().await;
    save(3, "c@example.test", Some("+16505550100"), true).await;
    let http = client::fake()
        .with(
            "a.klaviyo.com/*",
            client::response()
                .status(202)
                .header("x-klaviyo-partial-failure", "phone_number"),
        )
        .prevent_stray_requests();
    // Klaviyo recorded the email consent and ignored the number: permanent.
    let klaviyo = app.resolve::<Klaviyo>().await;
    let error = klaviyo
        .send_now(
            Subscription::new()
                .email("c@example.test", EmailConsent::Marketing)
                .sms("+16505550100", SmsConsent::Marketing),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::PhoneIgnored) && !error.is_transient(),
        "{error:?}"
    );
    http.assert_sent_count(1);
    app.job(SyncConsent { user_id: 3 }).await.assert_failed_with::<Error>();
    http.assert_sent_count(2);
}

#[laravel::test(app = create)]
async fn the_job_against_the_fake_records_the_consent_change(app: Application) {
    users_table().await;
    save(4, "d@example.test", None, true).await;
    save(5, "e@example.test", None, false).await;
    let http = client::fake().prevent_stray_requests();
    let klaviyo = Klaviyo::fake();
    app.swap(klaviyo);
    app.job(SyncConsent { user_id: 4 }).await.assert_succeeded();
    app.job(SyncConsent { user_id: 5 }).await.assert_succeeded();
    let klaviyo = app.resolve::<Klaviyo>().await;
    klaviyo.assert_sent_count(2);
    klaviyo.assert_sent(|operation| {
        matches!(operation, Operation::Subscribe(grant) if grant.email.as_deref() == Some("d@example.test"))
    });
    klaviyo.assert_sent(|operation| {
        matches!(operation, Operation::Unsubscribe(revoke) if revoke.email.as_deref() == Some("e@example.test"))
    });
    http.assert_nothing_sent();
}
