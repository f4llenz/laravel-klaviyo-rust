# Laravel Klaviyo for Rust

[![Latest version](https://img.shields.io/crates/v/laravel-klaviyo-rust?style=flat-square)](https://crates.io/crates/laravel-klaviyo-rust)
[![Tests](https://img.shields.io/github/actions/workflow/status/f4llenz/laravel-klaviyo-rust/ci.yml?branch=main&label=tests&style=flat-square)](https://github.com/f4llenz/laravel-klaviyo-rust/actions/workflows/ci.yml)
[![Documentation](https://docs.rs/laravel-klaviyo-rust/badge.svg)](https://docs.rs/laravel-klaviyo-rust)

Send profiles, events, list members and consent changes to [Klaviyo](https://www.klaviyo.com)
from a [Laravel Rust](https://laravel.com/rust) application. Profiles, events and list members go
through the queue, with retries that wait out Klaviyo's rate limits. Consent changes are sent in the
call. A fake service makes your tests simple.

This is a v0 release, and so is Laravel Rust: the API can change before v1.0. For Laravel Go, see
[laravel-klaviyo-go](https://github.com/f4llenz/laravel-klaviyo-go). That package also queues
consent changes, and has an optional debounce.

An order, queued:

```rust
use laravel_klaviyo::{Error, Event, Klaviyo, Profile};

pub async fn order_placed(klaviyo: &Klaviyo, email: &str, order_id: u64, total: f64) -> Result<(), Error> {
    let event = Event::new("Placed Order", Profile::new().email(email))
        .unique_id(format!("order-{order_id}-placed")) // Klaviyo drops a repeat of this ID
        .value(total, "USD");
    klaviyo.send(event).await
}
```

A newsletter box the visitor ticked, sent in the request:

```rust
use laravel_klaviyo::{EmailConsent, Error, Klaviyo, Subscription};

pub async fn newsletter_opt_in(klaviyo: &Klaviyo, email: &str) -> Result<(), Error> {
    let consent = Subscription::new().email(email, EmailConsent::Marketing).list("Y6nRLr");
    klaviyo.send_now(consent).await?;
    Ok(())
}
```

[Installation](#installation) · [Settings](#settings) · [Sending a profile](#sending-a-profile) ·
[Tracking an event](#tracking-an-event) · [Adding a list member](#adding-a-list-member) ·
[Consent](#consent) · [Phone numbers](#phone-numbers) · [Queue and retries](#queue-and-retries) ·
[Delivery events](#delivery-events) · [Errors](#errors) · [Stored data](#what-the-queue-and-the-cache-keep) ·
[Your own profile job](#a-profile-job-of-your-own) · [Backfills](#backfills) ·
[The check command](#the-check-command) · [Testing](#testing) ·
[Differences from the PHP packages](#differences-from-the-php-packages) · [Operations](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/docs/operations.md)

## Installation

Requires Rust 1.99 or newer. Built and tested with `laravel-rust` 0.7.0.

```sh
cargo add laravel-klaviyo-rust
```

On an older `laravel-rust`, use the version built with it:

| `laravel-rust` | This package |
| --- | --- |
| 0.4 | `cargo add laravel-klaviyo-rust@0.3` |
| 0.2 | `cargo add laravel-klaviyo-rust@0.2` |
| 0.1.6 | `cargo add laravel-klaviyo-rust@0.1` |

No version supports `laravel-rust` 0.3, 0.5 or 0.6.

The library name is `laravel_klaviyo`. Register the service provider in `src/app.rs`:

```rust,no_run
use laravel::prelude::*;
use laravel_klaviyo::KlaviyoServiceProvider;

Application::configure().with_providers(|providers| {
    providers.add(KlaviyoServiceProvider);
});
```

Then set the private API key in `.env`:

```sh
KLAVIYO_PRIVATE_API_KEY=pk_your-private-key
```

Without a key, or with `KLAVIYO_ENABLED=false`, the package is off. `send` still checks each
operation, but it queues nothing and returns `Ok(())`. The only sign is a log line at the `debug`
level. See [What `Ok` from `send` means](#what-ok-from-send-means). `send_now` returns
`Error::Disabled`, and `klaviyo:check` exits with code 1. Local and test environments need no extra
settings.

Give the key these scopes:

- `profiles:write` for profiles;
- `events:write` for events;
- `lists:write` and `profiles:write` for list members;
- `lists:write`, `profiles:write` and `subscriptions:write` for consent changes, also without a
  list;
- `accounts:read` for `klaviyo:check`.

A key without a write scope fails every operation of that kind with HTTP 403.

## Settings

| Variable | Default | What it does |
| --- | --- | --- |
| `KLAVIYO_PRIVATE_API_KEY` | not set | The private API key. Klaviyo's private keys start with `pk_`. The application logs a warning at boot when the key does not. |
| `KLAVIYO_ENABLED` | not set | Not set: the package is on when the key is set. `true` without a key stops the application at boot. `false` turns the package off. |
| `KLAVIYO_REVISION` | `2026-10-15` | The API revision, in the form `YYYY-MM-DD` with an optional `.suffix`. See [The API revision](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/docs/operations.md#the-api-revision). |
| `KLAVIYO_BASE_URL` | `https://a.klaviyo.com` | The API origin. Only `https`, or `http` on `localhost` or a loopback address. No path, query, fragment or user name. |
| `KLAVIYO_QUEUE_CONNECTION` | not set | The queue connection for the package's jobs. Not set: the application's default. |
| `KLAVIYO_QUEUE` | not set | The queue for the package's jobs. Not set: the connection's default. |

A value that fails these checks stops the application at boot. The message names the variable and
never repeats the value. The key must hold visible ASCII characters only.

## Sending a profile

Take `Klaviyo` as `Inject<Klaviyo>` in a handler, a job or a command. Build a `Profile` and call
`send`:

```rust
use laravel_klaviyo::{Klaviyo, Location, Profile};

/// A user your application has stored.
pub struct User {
    pub id: u64,
    pub email: String,
    pub first_name: String,
    pub last_name: String,
    pub company: String,
    pub city: String,
    pub country: String,
    pub plan: String,
}

pub async fn sync_user(klaviyo: &Klaviyo, user: &User) {
    // `Location` has public fields. Start from `Location::default()` and set the ones you have.
    let mut location = Location::default();
    location.city = Some(user.city.clone());
    location.country = Some(user.country.clone());

    let mut profile = Profile::new()
        .email(&user.email)
        .external_id(user.id.to_string())
        .first_name(&user.first_name)
        .last_name(&user.last_name)
        .location(location)
        .property("plan", user.plan.as_str())
        .reference(format!("user-{}", user.id));
    // A field without a setter is set by assignment.
    profile.organization = Some(user.company.clone());

    if let Err(error) = klaviyo.send(profile).await {
        tracing::warn!(%error, "klaviyo: the profile was not queued");
    }
}
```

`send` checks the operation, queues one job and returns. The job sends the profile to
`POST /api/profile-import`, which creates or updates it.

**Send the whole profile each time.** Each `send` queues its own job. An import that still
waits when a newer import of the same profile is accepted is not sent (see
[A newer import wins](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/docs/operations.md#a-newer-import-wins)). A call that sets only `last_name` can so drop a
waiting call that set `first_name`. Each `send(profile)` must carry every attribute your
application manages for that profile.

The rules:

- A profile needs at least one identifier: `id` (Klaviyo's profile ID), `email`, `phone_number`
  or `external_id`. A blank identifier is refused.
- `phone_number` must be in E.164 form. See [Phone numbers](#phone-numbers).
- A field that is `None` is left out of the request. Klaviyo then leaves the field unchanged. The
  package never clears a field.
- `organization`, `locale`, `title` and `image` have no setter. Set them by assignment.
- `Location` is marked `#[non_exhaustive]`, so you cannot build it with a struct literal. Build it
  from `Location::default()` and set its public fields.
- `reference` is your own key for the record. It is never sent to Klaviyo. See
  [Delivery events](#delivery-events).

The example logs the error and continues. On the `sync` queue connection `send` also returns
Klaviyo's own errors. With `?`, each of them would fail the customer's request after your
application stored its data. The error's text holds no customer data.

## Tracking an event

```rust
use laravel_klaviyo::{Event, Klaviyo, Profile};

/// An order your application has stored.
pub struct Order {
    pub id: u64,
    pub email: String,
    pub first_name: String,
    pub total: f64,
}

pub async fn track_order(klaviyo: &Klaviyo, order: &Order) {
    let profile = Profile::new().email(&order.email).first_name(&order.first_name);
    let event = Event::new("Placed Order", profile)
        .unique_id(format!("order-{}-placed", order.id))
        .value(order.total, "USD")
        .property("OrderId", order.id)
        .reference(format!("order-{}", order.id));

    if let Err(error) = klaviyo.send(event).await {
        tracing::warn!(%error, "klaviyo: the event was not queued");
    }
}
```

The rules:

- `Event::new` sets a new UUID v7 as `unique_id`. Klaviyo drops a repeat with the same profile,
  metric and `unique_id`. When one fact can be sent twice, derive the ID from your record, as
  `order-17-placed` above. Two `Event::new` calls with the generated ID are two events in Klaviyo.
- Put the profile attributes the event needs on the event's own profile. A queued profile import
  and an event are two jobs with no order between them. Klaviyo creates or updates the profile
  from the event, and a flow that the event starts can run before the import.
- The event's profile has no `reference`. The event has its own.
- `time` is the moment you call `send`, unless you set it with `.time(unix_seconds)`. It must be
  after 1990 and at most one year ahead.
- The metric name is not blank and shorter than 128 characters. An event has at most 400
  properties. `value` must be a finite number.
- Klaviyo answers 202 to an event for an address at `example.com` or `test.com`, and then drops
  it. Use a real address of your own when you try the package by hand.

## Adding a list member

```rust
use laravel_klaviyo::{Error, Klaviyo, ListMembers, Member};

pub async fn joined_waitlist(klaviyo: &Klaviyo, user_id: u64, email: &str) -> Result<(), Error> {
    let member = ListMembers::new("Y6nRLr", Member::Email(email.to_owned())).reference(format!("user-{user_id}"));
    klaviyo.send(member).await
}
```

A list ID is 1 to 64 ASCII letters, digits, `_` or `-`, the form of Klaviyo's list IDs. The package
refuses any other value with `InvalidOperation::ListId`, before any request, so an address passed
by mistake never reaches a URL or a log. This applies to `ListMembers` and to `Subscription::list`.

Send a list member once, when the person joins. Do not send it with every profile sync: the list
endpoint has Klaviyo's lowest rate limit. A `Profile` has no lists.

Adding a member changes no consent. To subscribe a person through a list, use a
[`Subscription`](#consent) with `.list(id)`.

`Member` names the profile in one of four ways: `ProfileId`, `Email`, `PhoneNumber` or
`ExternalId`. With an identifier, the job makes two requests. It first imports that identifier
alone to get the profile ID, then adds that ID to the list. The import carries no other attribute,
so it changes nothing on the profile. Both requests are safe to repeat.

The job keeps no state between attempts, so each attempt resolves the identifier again. When
Klaviyo merges two profiles between attempts, the next attempt adds the profile that remains. When
the identifier moves to another profile between attempts, the next attempt adds that profile. Use
`Member::ProfileId` to fix the target. It is also one request in place of two. `Delivered` carries
the profile ID that was added.

## Consent

Consent is explicit and typed. The package never assumes consent.

- `Subscription::email(address, EmailConsent::Marketing)` subscribes an address to email marketing.
- `Subscription::sms(phone, consent)` subscribes a number to SMS. Klaviyo: "Consent must be
  explicit for SMS." SMS has two consents, marketing and transactional. Pick
  `SmsConsent::Marketing`, `SmsConsent::Transactional` or `SmsConsent::MarketingAndTransactional`.
  A box that says "send me order updates by text" is `Transactional`, not `Marketing`.
- The request names only the channels you gave a consent for. There is no default channel. A
  subscription without a consent is refused with `InvalidOperation::NoConsent`.
- `email_address(address)` gives the profile's email address and no email consent. Use it to add
  an SMS consent to a known email profile:
  `Subscription::new().email_address(address).sms(phone, SmsConsent::Marketing)`. With
  `profile_id(id)`, Klaviyo finds the profile by the ID. An address without an email consent is set
  on the profile, so it can replace the profile's stored email. Email consent needs an explicit
  email channel: `email(address, EmailConsent::Marketing)`.
- A profile import, an event or a list member never changes consent.

What Klaviyo does with it:

- **Lists and double opt-in.** With `.list(id)`, the list's opt-in process applies. Without a
  list, Klaviyo uses the account's default opt-in setting, which is double opt-in unless you
  changed it.
- **An accepted request.** `Ok` from `send_now` means that Klaviyo accepted the request. With
  double opt-in, Klaviyo first sends a confirmation message. The profile shows as subscribed only
  after the person confirms. Klaviyo answers 202 in both cases.
- **A subscribe removes suppressions.** Klaviyo: "This API will remove any `UNSUBSCRIBE`,
  `SPAM_REPORT` or `USER_SUPPRESSED` suppressions from the provided profiles." The package does not
  read the profile first. Send a `Subscription` only for a consent the person has now.
- **A repeated subscribe** sets the same consent again. With double opt-in the person can get a
  second confirmation message.
- **Historical imports.** `historical(consented_at)` records a consent given in the past (Unix
  seconds, after 1990). Klaviyo sends no opt-in message and runs no "Added to list" flow. One time
  applies to every channel of the subscription.
- **Unsubscribe is for every list.** An `Unsubscription` revokes the consent it names for every
  list. It takes no list.
- **Age gating.** On an account with age gating, an SMS subscribe needs `date_of_birth(date)`.
  Without it Klaviyo answers 400.
- **Source.** `custom_source(text)` records where you collected the consent.

### `send` does not take a consent change

`klaviyo.send(subscription)` does not compile. Use `send_now`. A consent has a current value that
only your application knows. A queued grant that waits on a timeout or a rate limit could reach
Klaviyo after the person took the consent back, and Klaviyo would then remove the suppression. So
the package sends a consent change only in the call, and never keeps a copy to send later.

For a retry, a rate-limit wait or a fast web request, queue a job of your own. It carries your
record ID, and it loads the consent the person has when it runs.

### The application's consent job

```rust,no_run
use laravel::container::Inject;
use laravel::prelude::*;
use laravel::queue::{Attempt, Queueable, job};
use laravel_klaviyo::{EmailConsent, Error, Klaviyo, Operation, Subscription, Unsubscription};
# struct User { email: String, wants_email: bool }
# impl User {
#     async fn find(_id: i64) -> laravel::Result<Option<Self>> { Ok(None) }
# }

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
            Subscription::new()
                .email(&user.email, EmailConsent::Marketing)
                .custom_source("Account page")
                .into()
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

/// In the handler, after the application stored the person's choice.
async fn consent_changed(user_id: i64) -> laravel::Result<()> {
    SyncConsent { user_id }.dispatch().await?;
    Ok(())
}
# fn main() {}
```

`User` and `User::find` stand for your own record and its query.

How it works:

- **Order.** Every attempt reads the record. A grant that meets a 503 and comes back after the
  person revoked sends the revocation. This fixes stale retries only. Two jobs for one user that
  run at the same time can still cross: one reads the grant, the other reads the revocation and
  sends it, and then the first sends the grant. When the order matters, run the jobs of one record
  one at a time, for example with a cache lock held around the read and `send_now`. Klaviyo also
  processes an accepted request (202) later, on its own.
- **No contact data in the queue.** The `jobs` and `failed_jobs` rows hold only the user ID. A
  `queue:retry` of an old failed row sends the consent of the day it runs.
- **`retry_for` with `max_errors`, not `tries`.** A release counts as a try. With `tries`, a few
  rate-limit waits would fail the job.
- **`RateLimited` comes before `is_transient()`.** A 429 is transient, but it must not count as an
  error. `retry_after` is `None` when Klaviyo sent no number of seconds. The job then waits 10
  seconds, as the package's own jobs do.
- **`PhoneIgnored` fails the job.** Klaviyo accepted the request and ignored the SMS change, a
  grant or a revocation. A retry would not apply the SMS change. Correct the number, then send
  only the intended SMS change again, a revocation included.
- **Store first, then dispatch.** Inside a database transaction, the framework holds the dispatch
  until the commit.
- **`send_now` reads no rate-limit hold of the package.** The 429 itself tells the job how long
  to wait.
- **Carry the record ID, not the consent.** A job that carries a built `Subscription` sends a
  stored consent late, and the package cannot stop it.
- **Historical imports and backfills** use the same job. Load the stored time of consent, and check
  that the person has not revoked since.

### In a request, without a job

For a form with no stored record, such as a newsletter box for a visitor, call `send_now` in the
request and handle the error there:

```rust
use laravel_klaviyo::{EmailConsent, Error, Klaviyo, SmsConsent, Subscription};

/// The visitor ticked "Email me offers" and "Text me offers" on the checkout form.
pub async fn offers_opt_in(klaviyo: &Klaviyo, email: &str, phone_e164: &str) {
    let consent = Subscription::new()
        .email(email, EmailConsent::Marketing)
        .sms(phone_e164, SmsConsent::Marketing)
        .list("Y6nRLr")
        .custom_source("Checkout form");
    match klaviyo.send_now(consent).await {
        Ok(_) => {}
        Err(Error::PhoneIgnored) => {
            // Klaviyo accepted the email part for processing; with double opt-in, the person
            // still has to confirm. The number was not usable: correct it, then resend only the
            // intended SMS change.
        }
        Err(error) => tracing::warn!(%error, "klaviyo: the consent was not sent"),
    }
}
```

To take a consent back, send an `Unsubscription` the same way:
`Unsubscription::new().email(address, EmailConsent::Marketing)`.

## Phone numbers

Every phone number must be in E.164 form: `+`, then 1 to 15 digits, the first of which is not 0.
The package refuses any other value with `InvalidOperation::PhoneNotE164`, before any request. This
applies to a profile, an event's profile, a list member, a subscription and an unsubscription.

The package does not parse national numbers, because only your application knows their region.
Klaviyo ignores a bad number in a subscribe and still answers with success, so a consent would be
lost without a sign.

If your application stores national numbers, convert them first, for example with
[`laravel-phone-rust`](https://crates.io/crates/laravel-phone-rust):
`Phone::parse("06 12345678", &["NL"])?.e164()` gives `+31612345678`. Pass that value to
`phone_number` or `sms`.

## Queue and retries

Deferred delivery and retries need an asynchronous queue connection, such as `database` or
`redis`, and a running worker (`laravel queue:work`). On the `sync` connection, the default in
tests, each job runs once inside `send`. It has no retry and no rate-limit wait. Its error comes back as `Error::Queue`, and `DeliveryFailed` is dispatched.

**Use a shared cache store with locks.** The default cache store must be one that the web
processes and the workers share, such as `database` or `redis`. The package keeps two things
there: the rate-limit holds and the import stamps. With a store per process each of them works
per process only. No operation is lost.

**The window.** Each job has 24 hours (`retry_for`) and three errors (`max_errors`):

- A transient error is retried after a backoff of 10 seconds, 1 minute or 5 minutes. The delay is
  chosen by the job's attempt number, and a rate-limit release is an attempt. So a release keeps
  the error allowance but moves the next error to the longer delay: after two releases, the first
  error waits 5 minutes. The third error fails the job. Transient errors are a failed connection, a timeout, HTTP 408, 429 and 5xx, and a list
  member's import without a readable profile ID.
- Every other error fails the job at once, for example HTTP 400, 401, 403 and 409.
- A rate-limit wait is a release, not an error. It does not count toward the three errors.
- An attempt may take 45 seconds. Each request has a deadline of 10 seconds.

Delivery is at least once. A retry, a worker that stops after a request, and `queue:retry` all
send the stored operation again. On the `database` queue, a database connection that drops while
`send` queues the job can leave two jobs with the same operation. A repeated import sets the same
data again. Klaviyo drops a repeated event by its `unique_id`. Adding a member twice changes
nothing.

### What `Ok` from `send` means

`Ok(())` means that the operation passed the checks and that `send` met no error. It does not say
that Klaviyo has the operation: `Delivered` does. In these cases `send` returns `Ok(())` and no job
waits on the queue:

- **The package is off**: no key is set, or `KLAVIYO_ENABLED` is `false`. The operation is dropped.
- **The queue connection is `discard`.** The framework drops the job.
- **The queue connection is `sync`.** Outside a database transaction, the job already ran inside
  `send`. `Ok` then means that Klaviyo accepted the operation, or that a newer import of the
  profile was already sent.
- **`send` runs inside a database transaction.** The framework holds the job until the commit. A
  rollback drops the job. When the push after the commit fails, the transaction returns the error,
  not `send`.
- **In tests**, `Klaviyo::fake()` records the operation, and the framework's `queue::fake()`
  records the job.

### Rate limits

Klaviyo limits each account with a burst window (one second) and a steady window (one minute). The
endpoints this package calls:

| Endpoint | Burst | Steady |
| --- | --- | --- |
| `POST /api/profile-import` | 75/s | 750/m |
| `POST /api/events` | 350/s | 3500/m |
| `POST /api/lists/{id}/relationships/profiles` | 10/s | 150/m |
| `POST /api/profile-subscription-bulk-create-jobs` | 75/s | 750/m |
| `POST /api/profile-subscription-bulk-delete-jobs` | 75/s | 750/m |
| `GET /api/accounts` (`klaviyo:check`) | 1/s | 15/m |

On a 429 the job sets a hold on that endpoint and releases itself for Klaviyo's `Retry-After`
(10 seconds without it). The endpoint's other queued jobs wait out the hold without a request. A
wait of 24 hours or more fails the job, and on the `sync` connection the 429 comes back as an
error. `send_now` returns `Error::RateLimited { retry_after }`, and you decide. See
[Rate-limit holds](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/docs/operations.md#rate-limit-holds).

Profile imports are not debounced. An older import is not sent after a newer one was accepted,
within limits. See [A newer import wins](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/docs/operations.md#a-newer-import-wins). On SQS, see
[SQS](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/docs/operations.md#sqs).

## Delivery events

The job dispatches a framework event after it settles:

- `Delivered`: Klaviyo accepted the operation. It has `operation` (the kind), `reference`, and
  `profile_id` after a profile import or a list add.
- `DeliveryFailed`: the operation will not be sent. It has `operation`, `reference` and `error`, a
  text without customer data. It comes once: when the job failed for good, when the package was
  turned off while the job waited, or when a newer import of the profile was already sent.

```rust,no_run
use laravel::event::Event as Listened;
use laravel::prelude::*;
use laravel_klaviyo::{Delivered, DeliveryFailed};

Application::configure().with_events(|events, _| {
    events.listen(async |delivered: Listened<Delivered>| {
        tracing::info!(reference = ?delivered.reference, "Klaviyo accepted the operation");
    });
    events.listen(async |failed: Listened<DeliveryFailed>| {
        tracing::warn!(reference = ?failed.reference, error = %failed.error, "Klaviyo did not get the operation");
    });
});
```

`reference` is the value you set with `.reference(..)` on a profile, an event or a list member. Use
an opaque key without personal data, such as `user-42`. The package never sends it to Klaviyo, and
never prints or logs it: `Debug` of the operations and of these two events leaves it out. It is
stored with the queued operation, and it reaches only these two events. A consent change has no reference and
no delivery event: `send_now` returns the result to you.

A stored payload that does not fit the package's types has no event. The job fails with a fixed
message.

A listener cannot change how the job ends. If it returns an error, panics or takes longer than five
seconds, the job logs a warning and continues. `Delivered` can come twice for one operation when a
worker stops after the request and before the job is deleted.

## Errors

`send` and `send_now` return `laravel_klaviyo::Error`:

| Variant | Meaning | Transient |
| --- | --- | --- |
| `Invalid(reason)` | The operation failed a check before any request. | no |
| `Disabled` | The package is off or has no key. | no |
| `Api(ApiError)` | Klaviyo answered with an error document. | for 408 and 5xx |
| `Http { status }` | An error status without a document, or a redirect, which is never followed. | for 408 and 5xx |
| `RateLimited { retry_after }` | HTTP 429, with `Retry-After` in seconds when Klaviyo sent a number. | yes |
| `Transport(kind)` | No usable response: `Connect`, `Timeout` or `Other`. | `Connect` and `Timeout` |
| `Unconfirmed { status }` | A list member's import answered without a readable profile ID. | yes |
| `PhoneIgnored` | Klaviyo accepted a subscribe or an unsubscribe with an SMS consent and ignored its phone number. | no |
| `Queue { error }` | The dispatch failed, or the job failed inside `send` on `sync`. | no |

`Error::is_transient` tells you whether another attempt can help.

No text of an error holds the key, a value of the operation, or Klaviyo's `title` and `detail`.
The raw values stay on the public fields of `ApiErrorItem`. See
[Error text](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/docs/operations.md#error-text).

A 409 on an import means that the phone number belongs to another profile.
`ApiErrorItem::duplicate_profile_id` holds that profile's ID when Klaviyo sends it. The package
does not retry without the number: your application decides which identifier wins.

## What the queue and the cache keep

A queued job keeps its operation unhashed in the `jobs` table, and in `failed_jobs` after it
fails: contact data, names, location, properties and your `reference`. The key and consent values
are never stored, and the cache keeps no profile identifier in the clear. See
[Stored data](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/docs/operations.md#stored-data), and flush failed jobs on a schedule.

## A profile job of your own

Your application may need to keep customer data out of the queue, or to send the data as it is
when the job runs. Then queue a job of your own with a record ID, and call `send_now(profile)` in
it. Use the shape of the [consent job](#the-applications-consent-job): load the record, build the
`Profile`, call `send_now`, release on `RateLimited`, return `Err` on a transient error and fail
the job on any other error. `send_now(profile)` also writes the import stamp, so a queued import
from before is not sent after it.

## Backfills

A backfill is a loop over `send`. The queue paces it: a 429 releases the job for `Retry-After`, and
does not count as an error, for 24 hours.

- **Profiles.** About 750 imports a minute pass. 100,000 profiles take about 2.2 hours.
- **List members.** Each is an import and a list request, and the list endpoint passes 150 a
  minute. 100,000 list members take about 11 hours. More than about 200,000 do not fit in one day:
  split the backfill over several days.
- **Events.** Call `Event::backfill()`, so Klaviyo records the event and starts no flow. Set the
  real time with `.time(..)`, and a `unique_id` derived from your record.
- **Consents.** Use the [consent job](#the-applications-consent-job) with
  `Subscription::historical(consented_at)`, so no opt-in message goes out. The job reads the
  record, so a person who revoked during the backfill gets the revocation.

## The check command

`klaviyo:check` asks Klaviyo which account the key belongs to. It calls `GET /api/accounts`, sends
no customer data and changes nothing in Klaviyo.

```sh
laravel klaviyo:check
```

| Exit | When | Output |
| --- | --- | --- |
| 0 | Klaviyo answered 200 with an account ID. | "Klaviyo accepted the key. Account: …" and a line that names the write scopes each kind of operation needs, on standard output. |
| 2 | Klaviyo answered 403. The key is valid but has no `accounts:read` scope. | A line on standard error. The account and the write scopes are not confirmed. |
| 1 | Anything else: no account ID, another 2xx, 401, 429, a failed connection, or the package is off. | The error on standard error. |

The check cannot prove a write scope without writing. Check the four scopes of
[Installation](#installation) in Klaviyo. The command never prints the key. The account ID is the
account's public key, which is not a secret.

## Testing

Swap in the fake. It takes what the live service takes and runs the same checks. It records each
operation and sends nothing. `send_now` on the fake returns an empty `Receipt`.

```rust,no_run
use laravel::testing::prelude::*;
use laravel_klaviyo::{Klaviyo, Operation, Profile};

#[laravel::test]
async fn the_signup_is_synced(app: Application) {
    let fake = app.swap(Klaviyo::fake());

    let klaviyo = app.resolve::<Klaviyo>().await;
    klaviyo.send(Profile::new().email("ann@example.test")).await.unwrap();

    fake.assert_sent_count(1);
    fake.assert_sent(|operation| {
        matches!(operation, Operation::Profile(profile) if profile.email.as_deref() == Some("ann@example.test"))
    });
}
```

In a real test, the code under test is usually a route: call it with `app.post(..)` and then assert
on the fake. The fake has `sent`, `assert_sent`, `assert_not_sent`, `assert_sent_count` and
`assert_nothing_sent`. Their messages name the number and the kinds of the recorded operations,
never their fields.

The fake also serves the consent job. Swap it in, run the job with `app.job(SyncConsent { user_id })`,
and assert the `Operation::Subscribe` or `Operation::Unsubscribe` that `send_now` recorded.

To test what your code does with a `Receipt` or an error, use the live service with the framework's
HTTP fake:

```rust,no_run
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel_klaviyo::{Error, Klaviyo, ListMembers, Member};

#[laravel::test]
async fn a_rate_limited_list_add(app: Application) {
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/profile-import",
            json!({ "data": { "type": "profile", "id": "01GDDKASAP8TKDDA2GRZDSVP4H" } }),
        )
        .with(
            "a.klaviyo.com/api/lists/Y6nRLr/relationships/profiles",
            client::response().status(429).header("retry-after", "20"),
        )
        .prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;

    let member = ListMembers::new("Y6nRLr", Member::Email("ann@example.test".into()));
    let error = klaviyo.send_now(member).await.unwrap_err();

    assert!(matches!(error, Error::RateLimited { retry_after: Some(20) }));
    http.assert_sent_count(2);
}
```

The test application needs `KLAVIYO_PRIVATE_API_KEY` set, for example with `with_envs`. No test
should call the live Klaviyo API.

## Differences from the PHP packages

Compared with Klaviyo's PHP SDK (`klaviyo/api`) and the Laravel packages
`jeffersongoncalves/laravel-klaviyo`, `eonvisualmedia/laravel-klaviyo` and
`broken-titan/laravel-klaviyo-channel`:

| PHP | This package |
| --- | --- |
| `klaviyo/api` retries 429, 503, 504 and 524 inside the call and sleeps in the process. | No retry inside a request. The job releases itself for `Retry-After`, or fails the attempt for the framework's backoff. `send_now` returns the error with `retry_after`. |
| `klaviyo/api` throws an `ApiException` whose message holds the response body. | Typed errors. `title` and `detail` are never printed. |
| `klaviyo/api` has a generated client for every endpoint. The caller builds the array bodies. | Five typed operations. The caller never builds a JSON:API body. |
| `jeffersongoncalves/laravel-klaviyo` creates a profile with `POST /profiles/` (409 for a known profile) and updates it by ID. | One upsert through `/api/profile-import`. |
| `jeffersongoncalves/laravel-klaviyo` sends events without `unique_id`, puts the value inside `properties`, and takes an email only. | `unique_id` always; `value` and `value_currency` as attributes; any identifier. |
| `jeffersongoncalves/laravel-klaviyo` has no queue, no retries, no error classes and no consent calls. | Queued jobs for profiles, events and list members, error classes, and typed consent operations through `send_now`. |
| `eonvisualmedia/laravel-klaviyo` posts several events from one queued job, with no retries and no 429 handling. One failed response fails the whole job. | One job per operation, with the retry and rate-limit rules above. |
| `eonvisualmedia/laravel-klaviyo` identifies on login, keeps a session identity, and has Blade components for `klaviyo.js`. | Not included: the server API only. |
| `broken-titan/laravel-klaviyo-channel` is a notification channel over the legacy `track` and `identify` calls. | Operations on the current API with the private key; no notification channel. |
| None of them has a test double. | `Klaviyo::fake()` with assertions. |
| None of them checks a phone number or names a consent type. | An E.164 check, and `EmailConsent` and `SmsConsent`. |
| None of them orders a grant and a revocation, or two updates of one profile. | No consent change waits in the package's queue, and an older profile import is not sent after a newer one, within limits. |

## Contributing

See [CONTRIBUTING](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/CONTRIBUTING.md).
To report a vulnerability, see
[SECURITY](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/SECURITY.md).

## Changelog

See [CHANGELOG](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/CHANGELOG.md).

## License

The MIT licence. See [LICENSE.md](https://github.com/f4llenz/laravel-klaviyo-rust/blob/main/LICENSE.md).
