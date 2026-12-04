# Changelog

All notable changes will be documented here.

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
