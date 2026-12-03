//! Settings, their defaults and checks, the boot checks, and `Debug` without the key.
mod common;

use common::{Capture, KEY, configure, create};
use laravel::testing::prelude::*;
use laravel_klaviyo::{Klaviyo, KlaviyoConfig};

fn from_env() -> Application {
    configure()
        .with_envs([
            ("KLAVIYO_REVISION", "2025-07-15.pre"),
            ("KLAVIYO_ENABLED", "false"),
            ("KLAVIYO_BASE_URL", "http://127.0.0.1:4010"),
            ("KLAVIYO_QUEUE_CONNECTION", "redis"),
            ("KLAVIYO_QUEUE", "klaviyo"),
        ])
        .create()
}

fn without_key() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(laravel_klaviyo::KlaviyoServiceProvider);
        })
        .create()
}

fn settings(key: Option<&str>, enabled: Option<bool>) -> KlaviyoConfig {
    KlaviyoConfig {
        private_api_key: key.map(str::to_owned),
        revision: "2026-10-15".into(),
        enabled,
        base_url: "https://a.klaviyo.com".into(),
        queue_connection: None,
        queue: None,
    }
}

#[laravel::test(app = create)]
async fn the_defaults(app: Application) {
    let config = app.config().section::<KlaviyoConfig>();
    assert_eq!(config.private_api_key.as_deref(), Some(KEY));
    assert_eq!(config.revision, "2026-10-15");
    assert_eq!(config.enabled, None);
    assert_eq!(config.base_url, "https://a.klaviyo.com");
    assert_eq!(config.queue_connection, None);
    assert_eq!(config.queue, None);
    assert!(config.is_enabled());
}

#[laravel::test(app = from_env)]
async fn the_settings_come_from_the_environment(app: Application) {
    let config = app.config().section::<KlaviyoConfig>();
    assert_eq!(config.revision, "2025-07-15.pre");
    assert_eq!(config.enabled, Some(false));
    assert_eq!(config.base_url, "http://127.0.0.1:4010");
    assert_eq!(config.queue_connection.as_deref(), Some("redis"));
    assert_eq!(config.queue.as_deref(), Some("klaviyo"));
    assert!(!config.is_enabled());
}

#[laravel::test(app = without_key)]
async fn without_a_key_the_package_is_disabled(app: Application) {
    let config = app.config().section::<KlaviyoConfig>();
    assert_eq!(config.private_api_key, None);
    assert!(!config.is_enabled());
}

#[test]
fn is_enabled_needs_a_key_and_no_false() {
    assert!(settings(Some(KEY), None).is_enabled());
    assert!(settings(Some(KEY), Some(true)).is_enabled());
    assert!(!settings(Some(KEY), Some(false)).is_enabled());
    assert!(!settings(None, None).is_enabled());
    assert!(!settings(Some(""), None).is_enabled());
    assert!(!settings(None, Some(true)).is_enabled());
}

async fn boot(envs: &[(&'static str, &'static str)]) -> laravel::Result<()> {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(laravel_klaviyo::KlaviyoServiceProvider);
        })
        .with_envs(envs.iter().copied())
        .create()
        .boot()
        .await
}

#[tokio::test]
async fn boot_refuses_bad_settings_without_printing_them() {
    let cases: [(&[(&str, &str)], &str); 11] = [
        (
            &[("KLAVIYO_ENABLED", "true")],
            "KLAVIYO_ENABLED is true and KLAVIYO_PRIVATE_API_KEY is not set",
        ),
        (
            &[("KLAVIYO_ENABLED", "true"), ("KLAVIYO_PRIVATE_API_KEY", "")],
            "KLAVIYO_ENABLED is true and KLAVIYO_PRIVATE_API_KEY is not set",
        ),
        (
            &[("KLAVIYO_PRIVATE_API_KEY", "pk_sentinel key")],
            "KLAVIYO_PRIVATE_API_KEY holds a space or a character a header cannot carry",
        ),
        (
            &[("KLAVIYO_PRIVATE_API_KEY", "pk_sentinel-key\r\nx: y")],
            "KLAVIYO_PRIVATE_API_KEY holds a space or a character a header cannot carry",
        ),
        (
            &[("KLAVIYO_PRIVATE_API_KEY", KEY), ("KLAVIYO_REVISION", "latest")],
            "KLAVIYO_REVISION must look like 2026-10-15 or 2026-10-15.pre",
        ),
        (
            &[
                ("KLAVIYO_PRIVATE_API_KEY", KEY),
                ("KLAVIYO_BASE_URL", "http://a.klaviyo.com"),
            ],
            "KLAVIYO_BASE_URL must be https, or http on a loopback host",
        ),
        (
            &[
                ("KLAVIYO_PRIVATE_API_KEY", KEY),
                ("KLAVIYO_BASE_URL", "https://a.klaviyo.com/api"),
            ],
            "KLAVIYO_BASE_URL must be an origin, without a path, query or fragment",
        ),
        (
            &[
                ("KLAVIYO_PRIVATE_API_KEY", KEY),
                ("KLAVIYO_BASE_URL", "https://a.klaviyo.com?x=1"),
            ],
            "KLAVIYO_BASE_URL must be an origin, without a path, query or fragment",
        ),
        (
            &[
                ("KLAVIYO_PRIVATE_API_KEY", KEY),
                ("KLAVIYO_BASE_URL", "https://user:sentinel-password@a.klaviyo.com"),
            ],
            "KLAVIYO_BASE_URL must not hold a user name or password",
        ),
        (
            &[
                ("KLAVIYO_PRIVATE_API_KEY", KEY),
                ("KLAVIYO_BASE_URL", "http://localhost.evil.com"),
            ],
            "KLAVIYO_BASE_URL must be https, or http on a loopback host",
        ),
        (
            &[("KLAVIYO_PRIVATE_API_KEY", KEY), ("KLAVIYO_BASE_URL", "a.klaviyo.com")],
            "KLAVIYO_BASE_URL is not a URL",
        ),
    ];
    for (envs, expected) in cases {
        let error = boot(envs).await.unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(error.to_string().contains(expected), "{text}");
        assert!(
            !text.contains("sentinel-password") && !text.contains("sentinel"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn boot_accepts_good_settings() {
    for envs in [
        &[("KLAVIYO_PRIVATE_API_KEY", KEY)][..],
        &[
            ("KLAVIYO_PRIVATE_API_KEY", KEY),
            ("KLAVIYO_BASE_URL", "https://a.klaviyo.com/"),
        ][..],
        &[
            ("KLAVIYO_PRIVATE_API_KEY", KEY),
            ("KLAVIYO_BASE_URL", "http://127.0.0.1:4010"),
        ][..],
        &[("KLAVIYO_PRIVATE_API_KEY", KEY), ("KLAVIYO_REVISION", "2026-01-15.pre")][..],
        &[("KLAVIYO_ENABLED", "false")][..],
        &[][..],
    ] {
        boot(envs).await.unwrap();
    }
}

#[tokio::test]
async fn a_key_without_the_private_prefix_is_warned_about_without_printing_it() {
    let capture = Capture::install();
    boot(&[("KLAVIYO_PRIVATE_API_KEY", "Sentinelpublic")]).await.unwrap();
    let text = capture.text();
    assert!(text.contains("does not start with pk_"), "{text}");
    assert!(!text.to_lowercase().contains("sentinelpublic"), "{text}");
}

#[laravel::test(app = create)]
async fn debug_of_the_settings_and_the_service_has_no_key(app: Application) {
    let config = format!("{:?}", app.config().section::<KlaviyoConfig>());
    assert!(config.contains("private_api_key: Some([redacted])"), "{config}");
    let service = format!("{:?}", app.resolve::<Klaviyo>().await);
    for text in [config, service, format!("{:?}", Klaviyo::fake())] {
        assert!(!text.contains("sentinel"), "{text}");
    }
}
