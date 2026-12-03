//! The test application and a log capture, shared by the integration tests.
#![allow(dead_code, reason = "each test file uses part of this module")]

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, OnceLock};

use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_klaviyo::KlaviyoServiceProvider;
use tracing_subscriber::layer::SubscriberExt;

/// The private API key of the test applications.
pub const KEY: &str = "pk_sentinel-key";

/// Texts that no error, `Debug` output or log line may hold. Searched for without regard to case.
pub const SENTINELS: [&str; 7] = [
    "sentinel-key",
    "sentinel@example.com",
    "+16505550100",
    "16505550100",
    "sentinelname",
    "sentinelnote",
    "sentinel-klaviyo-text",
];

/// A test application with the provider and the private API key.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(KlaviyoServiceProvider);
        })
        .with_envs([("KLAVIYO_PRIVATE_API_KEY", KEY)])
}

pub fn create() -> Application {
    configure().create()
}

/// Asserts that `text` holds none of `SENTINELS`, without regard to case.
pub fn assert_no_sentinel(text: &str) {
    let lower = text.to_lowercase();
    for sentinel in SENTINELS {
        assert!(!lower.contains(sentinel), "{sentinel} in {text}");
    }
}

/// Records every log event of this test binary: level, message and fields, one line each.
///
/// One subscriber is installed for the whole binary with `set_global_default`: a thread-local one
/// missed lines now and then. Tests run in parallel, so the capture also holds the lines of other
/// tests; each positive check names a line that only its own test writes.
#[derive(Clone)]
pub struct Capture(Arc<Mutex<Vec<String>>>);

impl Capture {
    /// The capture of this test binary, installed on first use.
    pub fn install() -> Self {
        static CAPTURE: OnceLock<Capture> = OnceLock::new();
        CAPTURE
            .get_or_init(|| {
                let capture = Capture(Arc::default());
                tracing::subscriber::set_global_default(tracing_subscriber::registry().with(capture.clone()))
                    .expect("no other global subscriber in the test binary");
                capture
            })
            .clone()
    }

    /// Every line so far.
    pub fn text(&self) -> String {
        self.0.lock().unwrap().join("\n")
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Line(String);
        impl tracing::field::Visit for Line {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                let _ = write!(self.0, " {}={value:?}", field.name());
            }
        }
        let mut line = Line(event.metadata().level().to_string());
        event.record(&mut line);
        self.0.lock().unwrap().push(line.0);
    }
}
