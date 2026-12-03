//! A tracked event.
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::profile::{Profile, Redacted};

/// One tracked event: a metric, the profile it happened to, and its properties.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Event {
    /// The metric name, such as `Placed Order`. Klaviyo takes fewer than 128 characters.
    pub metric: String,
    /// The profile the event happened to. Its attributes are sent with the event.
    pub profile: Profile,
    /// The event's properties. Sent also when empty.
    #[serde(default)]
    pub properties: Map<String, Value>,
    /// When the event happened, in Unix seconds. `None` until the event is sent, which sets the time
    /// of the send.
    #[serde(default)]
    pub time: Option<i64>,
    /// A monetary value.
    #[serde(default)]
    pub value: Option<f64>,
    /// The currency of `value`, such as `USD`.
    #[serde(default)]
    pub value_currency: Option<String>,
    /// Klaviyo keeps one event per profile, metric and `unique_id`, so a retry is not counted twice.
    /// `Event::new` sets a new one.
    pub unique_id: String,
    /// When true, Klaviyo records the event and triggers no flow.
    #[serde(default)]
    pub backfill: bool,
    /// The application's opaque key for this record, such as `order-17`. It must hold no personal
    /// data. It is never sent to Klaviyo; the delivery events carry it.
    #[serde(default)]
    pub reference: Option<String>,
}

impl fmt::Debug for Event {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Event")
            .field("metric", &format_args!("[redacted]"))
            .field("profile", &self.profile)
            .field("properties", &self.properties.len())
            .field("time", &self.time)
            .field("value", &Redacted(&self.value))
            .field("value_currency", &Redacted(&self.value_currency))
            .field("unique_id", &format_args!("[redacted]"))
            .field("backfill", &self.backfill)
            .field("reference", &Redacted(&self.reference))
            .finish()
    }
}

impl Event {
    /// An event of `metric` for `profile`, with a new `unique_id` (a UUID v7).
    #[must_use]
    pub fn new(metric: impl Into<String>, profile: Profile) -> Self {
        Self {
            metric: metric.into(),
            profile,
            properties: Map::new(),
            time: None,
            value: None,
            value_currency: None,
            unique_id: laravel::str::uuid7().to_string(),
            backfill: false,
            reference: None,
        }
    }

    /// Replaces the generated `unique_id`, such as with the application's order ID.
    #[must_use]
    pub fn unique_id(mut self, id: impl Into<String>) -> Self {
        self.unique_id = id.into();
        self
    }

    /// Sets an event property.
    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.properties.insert(key.into(), value.into());
        self
    }

    /// Sets the monetary value and its currency.
    #[must_use]
    pub fn value(mut self, value: f64, currency: impl Into<String>) -> Self {
        self.value = Some(value);
        self.value_currency = Some(currency.into());
        self
    }

    /// Sets when the event happened, in Unix seconds.
    #[must_use]
    pub fn time(mut self, unix_seconds: i64) -> Self {
        self.time = Some(unix_seconds);
        self
    }

    /// Klaviyo records the event and triggers no flow.
    #[must_use]
    pub fn backfill(mut self) -> Self {
        self.backfill = true;
        self
    }

    /// Sets the application's opaque key for this record, which the delivery events carry.
    #[must_use]
    pub fn reference(mut self, reference: impl Into<String>) -> Self {
        self.reference = Some(reference.into());
        self
    }
}
