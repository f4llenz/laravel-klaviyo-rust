# Changelog

All notable changes will be documented here.

## Unreleased

- Documentation only: the README and the documentation of `Klaviyo::send` list the cases where `send`
  returns `Ok(())` and no job waits on the queue, such as when no key is set.

## 0.4.0 - 2026-12-27

- Requires `laravel-rust` 0.7.0 (was 0.4.0). No API change in this crate. No release of this crate
  supports `laravel-rust` 0.5 or 0.6. The README lists the version to use on an older
  `laravel-rust`. Read the framework's
  [upgrade guide](https://github.com/laravel/rust-framework/blob/v0.7.0/docs/upgrade.md) first.
- HTTPS requests use HTTP/2 when the server supports it, because the framework's HTTP client now does.
- `laravel-rust` now runs a query outside a transaction again after a lost database connection. On
  the `database` queue, a connection that drops while `send` queues a job can leave two jobs with
  the same operation. Klaviyo drops the repeat of an event, because both have its `unique_id`.

## 0.3.0 - 2026-12-18

- Requires `laravel-rust` 0.4.0 (was 0.2.0). No API change in this crate. No release of this crate
  supports `laravel-rust` 0.3. The README says which version to use on `laravel-rust` 0.2 and 0.1.6.
- Documentation only: the README says which version to use on `laravel-rust` 0.1.6.

## 0.2.0 - 2026-12-04

- Same code as 0.1.2. The version number changes because 0.1.1 and 0.1.2 required
  `laravel-rust` 0.2 inside the 0.1 series, so `cargo update` could move an application on
  `laravel-rust` 0.1.6 to a version that does not compile with it. 0.1.1 and 0.1.2 are yanked.
- Use 0.1.0 with `laravel-rust` 0.1.6, and 0.2 with `laravel-rust` 0.2. From now on, a new
  `laravel-rust` minor version gives a new minor version of this crate.

## 0.1.2 - 2026-12-04

- Documentation only. The README starts with two short examples and links the Go package.
  Operator details (stored data, rate-limit holds, the import stamps, SQS, error text, the API
  revision, `APP_KEY` rotation, changing the account) move to `docs/operations.md`.

## 0.1.1 - 2026-12-04

- Requires `laravel-rust` 0.2.0 (was 0.1.6). An application on `laravel-rust` 0.2 can now use
  this crate. No API change in this crate.

## 0.1.0 - 2026-12-04

- First version, for `laravel-rust` 0.1.6. Adds `Profile`, `Event`, `ListMembers`, `Subscription`
  and `Unsubscription`; `Klaviyo` with `send` (queued, with retries, rate-limit waits and a check
  that a newer profile import wins) and `send_now`; the `Delivered` and `DeliveryFailed` delivery
  events; `Klaviyo::fake()` for tests; and the `klaviyo:check` command.
- Profile imports are not debounced: ten sends of one profile queue ten jobs and can make ten
  requests. The queue's
  debounce keeps the job pushed last, which can be the older import when a dispatch waits for a
  transaction's commit. The newest `send` wins through the import stamp, with the limits the README
  lists.
- A list ID must be 1 to 64 ASCII letters, digits, `_` or `-`. Any other value is refused with
  `InvalidOperation::ListId` before any request.
