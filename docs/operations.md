# Operations

Details for the people who run an application with
[laravel-klaviyo-rust](https://github.com/f4llenz/laravel-klaviyo-rust). The
[README](https://github.com/f4llenz/laravel-klaviyo-rust#readme) covers everyday use.

[Stored data](#stored-data) · [Rate-limit holds](#rate-limit-holds) · [A newer import wins](#a-newer-import-wins) · [SQS](#sqs) ·
[Error text](#error-text) · [The API revision](#the-api-revision) ·
[`APP_KEY` rotation and the import stamps](#app_key-rotation-and-the-import-stamps) ·
[Changing the account](#changing-the-account)

## Stored data

A queued job holds its operation. The `jobs` table, and the `failed_jobs` table after a job fails,
keep these values unhashed, for a profile, an event and a list member:

- the email address, the phone number and the external ID;
- the names, the organization, the title, the locale and the image URL;
- the location, with the IP address;
- every custom property and every event property;
- the `reference` you set.

The private key is never stored. No consent value, consent time, date of birth or `custom_source`
is stored by the package, because it queues no consent change. A job is deleted when it succeeds.
A failed job stays in `failed_jobs` until you flush it. Schedule `queue:flush` in
`src/console/mod.rs`:

```rust
use laravel::schedule::{self, Schedule};

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.command("queue:flush --hours=168").daily();
}
```

The cache keeps no profile identifier in the clear. Keys that name a person hold an HMAC-SHA256 of the
identifier, keyed with `APP_KEY`, or with the private API key when the application has no
`APP_KEY`. The values are times and operation IDs. The rate-limit holds name the endpoint.

## Rate-limit holds

The package holds none of Klaviyo's rate-limit numbers in its code. It reacts to the 429 and its
`Retry-After` header, so it follows whatever limit Klaviyo applies. This includes a limit that
another integration of the same account uses up.

On HTTP 429 the job does this:

1. It writes a "not before" time for that endpoint to the cache. Until then, the endpoint's other
   jobs wait without a request. A later time that is already stored stays.
2. It releases itself for the seconds of `Retry-After`, plus 0 to 4 seconds, counted from the
   response. The wait is never shorter than Klaviyo asked. Without the header the wait is 10
   seconds.
3. A wait of 24 hours or more fails the job at once, because no retry can come inside its window.
   The hold of step 1 is still written.

A shorter wait that ends after the window releases the job for the whole wait. When the job comes
back, the worker fails it, and `DeliveryFailed` says "the retry window ended before Klaviyo
accepted the operation". No request goes early.

A hold on one endpoint does not hold another endpoint's jobs. `send_now` neither reads nor writes
the holds: it returns `Error::RateLimited { retry_after }`, and you decide.

## A newer import wins

Each queued profile import carries a stamp: the wall-clock millisecond `send` took it, a random ID
of the process, the import's place among that process's imports, and an ID of its own. Other
operations carry no stamp. After Klaviyo accepts an import, the package writes its stamp to the
cache, for 25 hours. It writes it under every identifier of the profile and under the profile ID
that Klaviyo returned. Before every attempt, the job reads these entries. When an entry of one of
its identifiers is newer, the import is not sent. An entry is newer when its millisecond is later,
or, in the same millisecond, when the same process took it later. Of two processes' imports in one
millisecond, the one accepted first stays and the other is not sent. The job deletes itself and
dispatches `DeliveryFailed` with "a newer change for the same profile was already sent".

`send_now(profile)` writes the entry too. A queued import from before the call is then not sent
after it.

The limits:

- It needs a shared cache store, as the README's
  [Queue and retries](https://github.com/f4llenz/laravel-klaviyo-rust#queue-and-retries) says.
- It follows the clocks of the processes that call `send`. An import taken on a clock that is
  behind, or that stepped back, counts as older.
- Two imports in flight at the same moment can still cross. Klaviyo keeps the one it processed
  last. The check and the entry take no lock, so with more than one worker a quick burst of sends
  for one profile can run at the same time and cross. This is the common case for bursts, not a
  rare one.
- An entry lives 25 hours. A failed import that you retry later than that is sent as it was
  stored. Do not retry old failed imports: send the profile again.
- Two imports that share no identifier are not compared, for example one by email alone and one by
  phone alone. An accepted import that carries both identifiers links them.
- It orders profile imports only. An event also sets the attributes of its profile, and has no
  order with an import.
- It has nothing to do with consent. The package queues no consent change.

The package does not debounce. Ten `send` calls for one profile queue ten jobs and can make ten
requests, each counted against the import limit (75/s, 750/m). A job whose import is older than
an accepted one stops before its request. The queue's own debounce keeps the job pushed last,
which is not always the newest `send`: a dispatch inside a database transaction waits for the
commit.

## SQS

- SQS hides a released message for at most 12 hours. A longer wait comes back early, finds the
  hold and releases itself again without a request.
- The queue's message retention can end a job before its 24 hours. Set the retention above a day.
- An SQS message holds at most 1 MiB, unless you turn on the driver's overflow store.

**FIFO queues: a release holds the whole queue.** The package dispatches with no message group, so
every job of a FIFO queue is in one group. A released or retried job keeps its place at the front
of the group. One rate-limit wait of two hours, or one backoff of five minutes, then stops every
job behind it, your application's other jobs included. Give this package a queue of its own that
is not FIFO. Set `KLAVIYO_QUEUE`, and `KLAVIYO_QUEUE_CONNECTION` when the default connection has
FIFO queues only.

On a FIFO queue the package still works and loses nothing.

## Error text

No `Display` or `Debug` of an error, no log line of the package and no `DeliveryFailed` holds the
key, a value of the operation, or Klaviyo's `title` and `detail`. Klaviyo's `detail` can repeat
request data.

- `ApiError` prints the status and, for each entry, its code and its `source.pointer`. For example:
  `HTTP 400 [invalid at /data/attributes/phone_number]`.
- A code is printed only when it is one of the package's known codes. A pointer is printed only
  when it is made of the package's own field names. Anything else prints as `other`.
- The raw values stay on the public fields of `ApiErrorItem`: `code`, `title`, `detail`, `pointer`,
  `parameter` and `duplicate_profile_id`. Read them with care.
- `Queue` prints "the operation could not be queued". On `sync` it prints the package's own error
  instead. Get that error with `error.downcast_ref::<laravel_klaviyo::Error>()`.
- `Debug` of `Error` prints `Error(` and the same text as `Display`.

## The API revision

Every request sends the `revision` header, `2026-10-15` by default. The request bodies follow that
revision. Klaviyo supports a revision for two years. After that it serves the request as the next
revision ("fall-forward"), and a removed endpoint answers 410.

The package builds its request bodies for its default revision. Prefer a package update that
raises the default. To raise the revision yourself, set `KLAVIYO_REVISION`. First read Klaviyo's
changelog for the endpoints in the README's
[rate-limit table](https://github.com/f4llenz/laravel-klaviyo-rust#rate-limits).

## `APP_KEY` rotation and the import stamps

The import stamp keys are keyed hashes under `APP_KEY`. When `APP_KEY` changes, those keys change
too. Stamps written before the change are not found. For up to 25 hours, an older import that still
waits can be sent after a newer one that was accepted before the change.

No operation is lost, and no consent depends on the stamps. Let waiting imports drain before a
rotation, or send the profiles again after it. Keys in `APP_PREVIOUS_KEYS` are not read. Without an
`APP_KEY`, the private API key is the secret, and the same applies when it changes.

## Changing the account

The private key is the only account identity. A queued job does not know which account it was
queued for. Jobs that wait run with the key in use when they run.

Before you point the key at another Klaviyo account, drain or clear the queue, and clear
`failed_jobs`. Otherwise those jobs send their data to the new account. After the change, run
`klaviyo:check`: it prints the account ID of the key in use.
