//! Consent changes: a consent the person gave, and a consent the person took back.
use std::fmt;

use laravel::time::civil::Date;
use serde::{Deserialize, Serialize};

use crate::profile::Redacted;

/// The email consent a subscription grants or an unsubscription revokes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum EmailConsent {
    /// Marketing email.
    Marketing,
}

/// The SMS consent a subscription grants or an unsubscription revokes. SMS consent is always
/// explicit: a box that says "text me order updates" is `Transactional`, not `Marketing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SmsConsent {
    /// Marketing messages.
    Marketing,
    /// Transactional messages.
    Transactional,
    /// Marketing and transactional messages.
    MarketingAndTransactional,
}

/// A consent the person gave. Nothing is subscribed that this value does not name: a channel is
/// subscribed only when its consent is set.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(default)]
pub struct Subscription {
    /// Klaviyo's profile ID. Klaviyo uses it for the lookup when it is set.
    pub profile_id: Option<String>,
    /// The email address.
    pub email: Option<String>,
    /// The phone number, in E.164 form.
    pub phone_number: Option<String>,
    /// The email consent given. `None` leaves the email channel as it is.
    pub email_consent: Option<EmailConsent>,
    /// The SMS consent given. `None` leaves the SMS channel as it is.
    pub sms_consent: Option<SmsConsent>,
    /// The list the profile joins. The list's opt-in process applies.
    pub list_id: Option<String>,
    /// When the consent was given, in Unix seconds. Set for a historical import only.
    pub consented_at: Option<i64>,
    /// Where the consent was collected, stored on the consent record.
    pub custom_source: Option<String>,
    /// The date of birth, which an account with SMS age gating needs for an SMS consent.
    pub age_gated_date_of_birth: Option<Date>,
}

impl fmt::Debug for Subscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Subscription")
            .field("profile_id", &Redacted(&self.profile_id))
            .field("email", &Redacted(&self.email))
            .field("phone_number", &Redacted(&self.phone_number))
            .field("email_consent", &self.email_consent)
            .field("sms_consent", &self.sms_consent)
            .field("list_id", &Redacted(&self.list_id))
            .field("consented_at", &self.consented_at)
            .field("custom_source", &Redacted(&self.custom_source))
            .field("age_gated_date_of_birth", &Redacted(&self.age_gated_date_of_birth))
            .finish()
    }
}

impl Subscription {
    /// A subscription that names no channel yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribes the address to email with the consent given.
    #[must_use]
    pub fn email(mut self, address: impl Into<String>, consent: EmailConsent) -> Self {
        self.email = Some(address.into());
        self.email_consent = Some(consent);
        self
    }

    /// Subscribes the number to SMS with the consent given.
    #[must_use]
    pub fn sms(mut self, phone: impl Into<String>, consent: SmsConsent) -> Self {
        self.phone_number = Some(phone.into());
        self.sms_consent = Some(consent);
        self
    }

    /// The profile's email address, with no email consent: email consent needs an explicit email
    /// channel, [`Subscription::email`]. Klaviyo sets the address on the profile, so it can replace
    /// the stored email. With [`Subscription::profile_id`], Klaviyo finds the profile by the ID.
    #[must_use]
    pub fn email_address(mut self, address: impl Into<String>) -> Self {
        self.email = Some(address.into());
        self
    }

    /// Names the profile by Klaviyo's profile ID.
    #[must_use]
    pub fn profile_id(mut self, id: impl Into<String>) -> Self {
        self.profile_id = Some(id.into());
        self
    }

    /// The list the profile joins. The list's opt-in process applies.
    #[must_use]
    pub fn list(mut self, list_id: impl Into<String>) -> Self {
        self.list_id = Some(list_id.into());
        self
    }

    /// A historical import: the consent was given at `consented_at` (Unix seconds, in the past).
    /// Klaviyo sends no opt-in message and starts no "Added to list" flow.
    #[must_use]
    pub fn historical(mut self, consented_at: i64) -> Self {
        self.consented_at = Some(consented_at);
        self
    }

    /// Where the consent was collected, stored on the consent record.
    #[must_use]
    pub fn custom_source(mut self, source: impl Into<String>) -> Self {
        self.custom_source = Some(source.into());
        self
    }

    /// The date of birth, which an account with SMS age gating needs for an SMS consent.
    #[must_use]
    pub fn date_of_birth(mut self, date: Date) -> Self {
        self.age_gated_date_of_birth = Some(date);
        self
    }
}

/// A consent the person took back, for every list.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(default)]
pub struct Unsubscription {
    /// The email address.
    pub email: Option<String>,
    /// The phone number, in E.164 form.
    pub phone_number: Option<String>,
    /// The email consent revoked. `None` leaves the email channel as it is.
    pub email_consent: Option<EmailConsent>,
    /// The SMS consent revoked. `None` leaves the SMS channel as it is.
    pub sms_consent: Option<SmsConsent>,
}

impl fmt::Debug for Unsubscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Unsubscription")
            .field("email", &Redacted(&self.email))
            .field("phone_number", &Redacted(&self.phone_number))
            .field("email_consent", &self.email_consent)
            .field("sms_consent", &self.sms_consent)
            .finish()
    }
}

impl Unsubscription {
    /// An unsubscription that names no channel yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Revokes the address's email consent.
    #[must_use]
    pub fn email(mut self, address: impl Into<String>, consent: EmailConsent) -> Self {
        self.email = Some(address.into());
        self.email_consent = Some(consent);
        self
    }

    /// Revokes the number's SMS consent.
    #[must_use]
    pub fn sms(mut self, phone: impl Into<String>, consent: SmsConsent) -> Self {
        self.phone_number = Some(phone.into());
        self.sms_consent = Some(consent);
        self
    }
}
