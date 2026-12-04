//! Klaviyo for Laravel Rust: profiles, events, lists and consent.

mod client;
mod config;
mod consent;
mod error;
mod event;
mod guard;
mod job;
mod operation;
mod profile;
mod provider;

pub use client::{Klaviyo, Receipt};
pub use config::KlaviyoConfig;
pub use consent::{EmailConsent, SmsConsent, Subscription, Unsubscription};
pub use error::{ApiError, ApiErrorItem, Error, TransportError};
pub use event::Event;
pub use job::{Delivered, DeliveryFailed};
pub use operation::{InvalidOperation, ListMembers, Member, Operation, OperationKind, Queued};
pub use profile::{Location, Profile};
pub use provider::KlaviyoServiceProvider;
