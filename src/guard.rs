//! The keyed hash, the import stamps and the rate-limit "not before" entries.
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use hmac::{Hmac, KeyInit, Mac};
use laravel::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::config::KlaviyoConfig;

/// How long an import stamp is kept, in milliseconds: 25 hours, one more than the jobs' window.
const STAMP_LIFETIME_MS: i64 = 25 * 3_600_000;

/// The longest hold that is published, in seconds: 365 days. It keeps the arithmetic in range.
pub(crate) const LONGEST_HOLD: i64 = 365 * 86_400;

/// The framework's error text for a cache store that has no locks.
const NO_LOCKS: &str = "this cache store doesn't support locks";

/// The order of a profile import, which `send` or `send_now` gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stamp {
    /// When the import was taken, in Unix milliseconds of the wall clock.
    pub(crate) at: i64,
    /// A random ID of the process that took the import.
    pub(crate) process: String,
    /// The import's place among the imports this process took.
    pub(crate) sequence: u64,
    /// The import's own ID; the same on every attempt.
    pub(crate) id: String,
}

impl Stamp {
    /// Whether this import is newer than `other`: taken in a later millisecond, or in the same
    /// millisecond and later by the same process. Of two processes, one millisecond orders nothing.
    fn after(&self, other: &Self) -> bool {
        self.at > other.at || (self.at == other.at && self.process == other.process && self.sequence > other.sequence)
    }
}

/// HMAC-SHA256 of `input` as 64 hex characters, under the application key, or under the private
/// API key when the application has none. It names a person in a cache key without their address.
pub(crate) fn keyed(input: &str) -> String {
    let config = laravel::config();
    let key = config
        .app
        .key
        .as_deref()
        .filter(|key| !key.is_empty())
        .or(config.section::<KlaviyoConfig>().private_api_key.as_deref())
        .unwrap_or_default();
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(input.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A new import's stamp: the wall clock, this process and its next place in this process. Only
/// profile imports take one, so other operations do not count.
pub(crate) fn stamp() -> Stamp {
    static PROCESS: LazyLock<String> = LazyLock::new(|| laravel::str::uuid().to_string());
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    Stamp {
        at: now_ms(),
        process: PROCESS.clone(),
        sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        id: laravel::str::uuid7().to_string(),
    }
}

/// Writes `value` under `key` unless `later` says the stored value is as late or later.
async fn write_later<T>(key: &str, value: &T, seconds: i64, later: fn(&T, &T) -> bool) -> laravel::Result<()>
where
    T: Serialize + DeserializeOwned + Sync,
{
    if laravel::cache::get::<T>(key)
        .await?
        .is_none_or(|stored| later(value, &stored))
    {
        laravel::cache::put(key, value, seconds.seconds()).await?;
    }
    Ok(())
}

/// Keeps the later of the stored value and `value` under `key`, for `lifetime_ms` rounded up to a
/// second. `later(new, stored)` says whether `new` replaces `stored`. A cache lock makes the read
/// and the write one step; only a store that has no locks gets them without one. When the lock is
/// not had within a second, or the cache fails, nothing is written and the result is `false`: a
/// write without the lock could replace a later value with an earlier one.
async fn keep_later<T>(key: &str, value: &T, lifetime_ms: i64, later: fn(&T, &T) -> bool) -> bool
where
    T: Serialize + DeserializeOwned + Sync,
{
    let seconds = lifetime_ms.max(1).saturating_add(999) / 1000;
    let locked = match laravel::cache::lock(&format!("{key}:lock"), 5.seconds()) {
        Ok(lock) => {
            lock.block(1.seconds())
                .get(|| write_later(key, value, seconds, later))
                .await
        }
        Err(error) => Err(error),
    };
    let kept = match locked {
        Ok(()) => true,
        Err(error) if error.to_string() == NO_LOCKS => write_later(key, value, seconds, later).await.is_ok(),
        Err(_) => false,
    };
    if !kept {
        tracing::warn!("klaviyo: a cache entry was not written");
    }
    kept
}

/// Unix milliseconds.
fn now_ms() -> i64 {
    laravel::now().timestamp().as_millisecond()
}

/// The cache key of an import stamp.
fn stamp_key(guard: &str) -> String {
    format!("klaviyo:latest:{}", keyed(guard))
}

/// Notes that Klaviyo accepted an import, under every guard of the profile, so an older import of
/// the same profile is not sent after it. A stored stamp stays unless this one is newer: of two
/// processes' stamps with one time, the first accepted wins.
pub(crate) async fn write_stamp(guards: &[String], stamp: &Stamp) {
    for guard in guards {
        keep_later(&stamp_key(guard), stamp, STAMP_LIFETIME_MS, Stamp::after).await;
    }
}

/// Whether another import of the same profile was accepted that this one is not newer than. A
/// missing entry, the import's own entry and a cache error all mean "send".
pub(crate) async fn superseded(guards: &[String], stamp: &Stamp) -> bool {
    for guard in guards {
        match laravel::cache::get::<Stamp>(&stamp_key(guard)).await {
            Ok(Some(stored)) if stored.id != stamp.id && !stamp.after(&stored) => return true,
            Ok(_) => {}
            Err(_) => tracing::warn!("klaviyo: a cache entry could not be read"),
        }
    }
    false
}

/// The cache key of an endpoint's "not before" entry.
fn hold_key(endpoint: &str) -> String {
    format!("klaviyo:not-before:{endpoint}")
}

/// The milliseconds a request to one of `endpoints` must still wait: the longest hold that ends in
/// the future, or `None`.
pub(crate) async fn wait_ms(endpoints: &[&str]) -> Option<i64> {
    let now = now_ms();
    let mut longest = None;
    for endpoint in endpoints {
        match laravel::cache::get::<i64>(&hold_key(endpoint)).await {
            Ok(Some(until)) if until > now => longest = longest.max(Some(until - now)),
            Ok(_) => {}
            Err(_) => tracing::warn!("klaviyo: a cache entry could not be read"),
        }
    }
    longest
}

/// Publishes that `endpoint` takes no request for `seconds` from now, at least 1 and at most
/// [`LONGEST_HOLD`]. A later "not before" that is already stored stays.
pub(crate) async fn hold(endpoint: &str, seconds: i64) {
    let lifetime_ms = seconds.clamp(1, LONGEST_HOLD) * 1000;
    keep_later(
        &hold_key(endpoint),
        &now_ms().saturating_add(lifetime_ms),
        lifetime_ms,
        |new, stored| stored < new,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Duration;

    use laravel::testing::prelude::*;

    use super::*;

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

    fn create() -> Application {
        with(&[])
    }

    fn other_app_key() -> Application {
        with(&[("APP_KEY", "base64:c2VudGluZWwta2V5LWZvci10aGUtdGVzdHMtMDAwMDA=")])
    }

    fn without_app_key() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(|providers| {
                providers.add(crate::KlaviyoServiceProvider);
            })
            .with_envs([("KLAVIYO_PRIVATE_API_KEY", "pk_sentinel-key")])
            .with_config(|config, _| config.app.key = None)
            .create()
    }

    /// HMAC-SHA256 of `input` under `key`, as hex.
    fn hmac(key: &str, input: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(input.as_bytes());
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    async fn stored(guard: &str) -> Option<Stamp> {
        laravel::cache::get::<Stamp>(&stamp_key(guard)).await.unwrap()
    }

    /// A stamp of the process `process`, with its place in that process.
    fn stamp_of(at: i64, process: &str, sequence: u64, id: &str) -> Stamp {
        Stamp {
            at,
            process: process.to_owned(),
            sequence,
            id: id.to_owned(),
        }
    }

    /// A stamp of a process of its own.
    fn stamp(at: i64, id: &str) -> Stamp {
        stamp_of(at, id, 0, id)
    }

    #[laravel::test(app = create)]
    async fn the_keyed_hash_is_the_hmac_under_the_application_key(app: Application) {
        let keyed = keyed("profile|email:sentinel@example.com");
        assert_eq!(keyed.len(), 64);
        assert!(
            keyed
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
        assert_eq!(keyed, super::keyed("profile|email:sentinel@example.com"));
        assert_ne!(keyed, super::keyed("profile|email:other@example.com"));
        let app_key = app.config().app.key.clone().unwrap();
        assert_eq!(keyed, hmac(&app_key, "profile|email:sentinel@example.com"));
        assert!(!keyed.contains("sentinel"));
    }

    #[laravel::test(app = other_app_key)]
    async fn another_application_key_gives_another_hash(app: Application) {
        let _ = app;
        let keyed = keyed("profile|email:sentinel@example.com");
        assert_eq!(
            keyed,
            hmac(
                "base64:c2VudGluZWwta2V5LWZvci10aGUtdGVzdHMtMDAwMDA=",
                "profile|email:sentinel@example.com"
            )
        );
        assert_ne!(keyed, hmac("pk_sentinel-key", "profile|email:sentinel@example.com"));
    }

    #[laravel::test(app = without_app_key)]
    async fn without_an_application_key_the_private_key_is_used(app: Application) {
        assert_eq!(app.config().app.key, None);
        assert_eq!(
            keyed("profile|email:sentinel@example.com"),
            hmac("pk_sentinel-key", "profile|email:sentinel@example.com")
        );
    }

    #[laravel::test(app = create)]
    async fn a_stamp_holds_the_clock_and_its_place_in_this_process(app: Application) {
        app.freeze_time();
        let now = laravel::now().timestamp().as_millisecond();
        let (first, second) = (super::stamp(), super::stamp());
        assert_eq!((first.at, second.at), (now, now));
        assert_eq!(first.process, second.process);
        assert!(second.sequence > first.sequence);
        assert_ne!(first.id, second.id);
        assert!(second.after(&first) && !first.after(&second));
        app.travel(1.hours());
        assert_eq!(super::stamp().at, now + 3_600_000);
    }

    #[laravel::test(app = create)]
    async fn the_stamp_keeps_the_later_time_and_the_first_of_one_time(app: Application) {
        let _ = app;
        let guards = ["profile|email:a@example.test".to_owned(), "profile|id:01ID".to_owned()];
        write_stamp(&guards, &stamp(60, "a")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp(60, "a")));
        assert_eq!(stored(&guards[1]).await, Some(stamp(60, "a")));
        write_stamp(&guards, &stamp(2, "b")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp(60, "a")));
        write_stamp(&guards, &stamp(60, "c")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp(60, "a")));
        write_stamp(&guards[..1], &stamp(90, "d")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp(90, "d")));
        assert_eq!(stored(&guards[1]).await, Some(stamp(60, "a")));
        // In one millisecond, the later stamp of the same process replaces the earlier one.
        write_stamp(&guards[..1], &stamp_of(90, "p", 2, "e")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp(90, "d")));
        write_stamp(&guards[..1], &stamp_of(100, "p", 2, "e")).await;
        write_stamp(&guards[..1], &stamp_of(100, "p", 3, "f")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp_of(100, "p", 3, "f")));
        write_stamp(&guards[..1], &stamp_of(100, "p", 1, "g")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp_of(100, "p", 3, "f")));
        // The key holds no part of the address.
        assert!(!stamp_key(&guards[0]).contains("example"));
    }

    #[laravel::test(app = create)]
    async fn an_import_is_superseded_by_a_later_stamp_or_by_one_of_its_time_with_another_id(app: Application) {
        let _ = app;
        let guards = ["profile|email:a@example.test".to_owned(), "profile|id:01ID".to_owned()];
        // No entry: send.
        assert!(!superseded(&guards, &stamp(60, "a")).await);
        write_stamp(&guards[1..], &stamp(60, "a")).await;
        // Its own entry: send again.
        assert!(!superseded(&guards, &stamp(60, "a")).await);
        // An older one is superseded; so is one of the same time from another process.
        assert!(superseded(&guards, &stamp(59, "b")).await);
        assert!(superseded(&guards, &stamp(60, "b")).await);
        assert!(!superseded(&guards, &stamp(61, "b")).await);
        // One guard is enough.
        assert!(superseded(&guards[1..], &stamp(59, "b")).await);
        assert!(!superseded(&guards[..1], &stamp(59, "b")).await);
        // In one millisecond, the same process orders its stamps by their place.
        write_stamp(&guards[..1], &stamp_of(90, "p", 5, "c")).await;
        assert!(superseded(&guards[..1], &stamp_of(90, "p", 4, "d")).await);
        assert!(!superseded(&guards[..1], &stamp_of(90, "p", 6, "d")).await);
        assert!(superseded(&guards[..1], &stamp_of(90, "q", 6, "d")).await);
    }

    #[laravel::test(app = create)]
    async fn a_hold_keeps_the_later_end_and_is_at_most_a_year(app: Application) {
        app.freeze_time();
        assert_eq!(wait_ms(&["events"]).await, None);
        hold("events", 60).await;
        hold("events", 2).await;
        assert_eq!(wait_ms(&["events", "profile-import"]).await, Some(60_000));
        hold("profile-import", 90).await;
        assert_eq!(wait_ms(&["events", "profile-import"]).await, Some(90_000));
        assert_eq!(wait_ms(&["list-profiles"]).await, None);
        hold("list-profiles", i64::MAX).await;
        assert_eq!(wait_ms(&["list-profiles"]).await, Some(LONGEST_HOLD * 1000));
        app.travel(91.seconds());
        assert_eq!(wait_ms(&["events", "profile-import"]).await, None);
    }

    #[laravel::test(app = create)]
    async fn a_held_lock_skips_the_write_and_never_writes_without_it(app: Application) {
        let _ = app;
        let guard = "profile|email:held@example.test".to_owned();
        let contender = laravel::cache::lock(&format!("{}:lock", stamp_key(&guard)), 5.seconds()).unwrap();
        assert!(contender.acquire().await.unwrap());
        // This write waits a second for the lock, then writes nothing.
        assert!(!keep_later(&stamp_key(&guard), &stamp(90, "a"), 60_000, Stamp::after).await);
        assert_eq!(stored(&guard).await, None);
        // The contender writes and lets go; nothing replaced its value.
        write_later(&stamp_key(&guard), &stamp(120, "b"), 60, Stamp::after)
            .await
            .unwrap();
        assert!(contender.release().await.unwrap());
        assert_eq!(stored(&guard).await, Some(stamp(120, "b")));
    }

    #[laravel::test(app = create)]
    async fn send_now_writes_no_stamp_while_its_lock_is_held(app: Application) {
        use laravel::http::client;

        use crate::{Klaviyo, Profile};

        let _http = client::fake()
            .with(
                "a.klaviyo.com/api/profile-import",
                json!({ "data": { "type": "profile", "id": "01HELD" } }),
            )
            .prevent_stray_requests();
        let guard = "profile|email:lock@example.test".to_owned();
        let contender = laravel::cache::lock(&format!("{}:lock", stamp_key(&guard)), 5.seconds()).unwrap();
        assert!(contender.acquire().await.unwrap());
        let klaviyo = app.resolve::<Klaviyo>().await;
        // The import is accepted; only its stamp under the email is skipped.
        let receipt = klaviyo
            .send_now(Profile::new().email("lock@example.test"))
            .await
            .unwrap();
        assert_eq!(receipt.profile_id.as_deref(), Some("01HELD"));
        assert!(contender.release().await.unwrap());
        assert_eq!(stored(&guard).await, None);
        assert!(stored("profile|id:01HELD").await.is_some());
    }

    /// A cache store with only the six required methods, so it has no locks.
    #[derive(Default)]
    struct NoLocks(Mutex<HashMap<String, String>>);

    impl laravel::cache::Store for NoLocks {
        async fn get(&self, key: &str) -> laravel::Result<Option<String>> {
            Ok(self.0.lock().unwrap().get(key).cloned())
        }
        async fn put(&self, key: &str, value: String, _: Duration) -> laravel::Result<()> {
            self.0.lock().unwrap().insert(key.to_owned(), value);
            Ok(())
        }
        async fn add(&self, key: &str, value: String, _: Duration) -> laravel::Result<bool> {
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

    #[laravel::test(app = create)]
    async fn a_store_without_locks_still_keeps_the_later_value(app: Application) {
        let _ = app;
        let manager = laravel::cache::manager();
        manager.add_store(manager.default_store_name().to_owned(), NoLocks::default());
        // The framework's text for this store, which the package compares with.
        let lock = laravel::cache::lock("x", 5.seconds()).unwrap();
        assert_eq!(lock.acquire().await.unwrap_err().to_string(), NO_LOCKS);
        let guards = ["profile|email:a@example.test".to_owned()];
        write_stamp(&guards, &stamp(60, "a")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp(60, "a")));
        write_stamp(&guards, &stamp(2, "b")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp(60, "a")));
        write_stamp(&guards, &stamp(90, "c")).await;
        assert_eq!(stored(&guards[0]).await, Some(stamp(90, "c")));
    }
}
