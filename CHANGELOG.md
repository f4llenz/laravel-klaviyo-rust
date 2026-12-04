# Changelog

All notable changes will be documented here.

## Unreleased

- First version, for `laravel-rust` 0.1.6. Adds `Profile`, `Event`, `ListMembers`, `Subscription`
  and `Unsubscription`; `Klaviyo` with `send` (queued, with retries, rate-limit waits and a check
  that a newer profile import wins) and `send_now`; the `Delivered` and `DeliveryFailed` delivery
  events; `Klaviyo::fake()` for tests; and the `klaviyo:check` command.
