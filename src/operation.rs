//! List members, the operations that can be sent, and why an operation cannot be sent.
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::consent::{EmailConsent, SmsConsent, Subscription, Unsubscription};
use crate::event::Event;
use crate::profile::{Location, Profile, Redacted, is_e164};

/// The rate-limit name of the profile import endpoint, a part of its "not before" cache key.
pub(crate) const IMPORT: &str = "profile-import";

/// The rate-limit name of the list endpoint, a part of its "not before" cache key.
pub(crate) const LIST: &str = "list-profiles";

/// 1990-01-01T00:00:00Z in Unix seconds. Klaviyo takes no time before it.
const YEAR_1990: i64 = 631_152_000;

/// 365 days in seconds. An event can be up to a year in the future.
const YEAR: i64 = 365 * 86_400;

/// The time as RFC 3339 in UTC, or `None` when the framework's `Timestamp` cannot hold it.
fn rfc3339(unix_seconds: i64) -> Option<String> {
    laravel::time::Timestamp::from_second(unix_seconds)
        .ok()
        .map(|time| time.to_string())
}

/// A list ID of Klaviyo's form: 1 to 64 ASCII letters, digits, `_` or `-`. So it is one path
/// segment and never a dot segment, and an address given by mistake is refused before a request
/// whose URL a log line would hold.
fn is_list_id(list: &str) -> bool {
    (1..=64).contains(&list.len())
        && list
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Set and not blank.
fn is_set(value: Option<&String>) -> bool {
    value.is_some_and(|value| !value.trim().is_empty())
}

/// Set and blank.
fn is_blank(value: Option<&String>) -> bool {
    value.is_some_and(|value| value.trim().is_empty())
}

/// Inserts each pair whose value is set.
fn insert_set<'a>(map: &mut Map<String, Value>, fields: impl IntoIterator<Item = (&'a str, Option<&'a String>)>) {
    for (key, value) in fields {
        if let Some(value) = value {
            map.insert(key.to_owned(), json!(value));
        }
    }
}

/// Who joins a list: a Klaviyo profile ID, or one identifier Klaviyo finds or creates the profile
/// by. An identifier is resolved again at each attempt. `ProfileId` fixes the target.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Member {
    /// Klaviyo's profile ID. No import is needed.
    ProfileId(String),
    /// An email address.
    Email(String),
    /// A phone number, in E.164 form.
    PhoneNumber(String),
    /// The application's ID for the person.
    ExternalId(String),
}

impl fmt::Debug for Member {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::ProfileId(_) => "ProfileId([redacted])",
            Self::Email(_) => "Email([redacted])",
            Self::PhoneNumber(_) => "PhoneNumber([redacted])",
            Self::ExternalId(_) => "ExternalId([redacted])",
        })
    }
}

/// One profile to add to one list. It changes no consent.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ListMembers {
    /// The list's ID.
    pub list_id: String,
    /// The profile that joins the list.
    pub member: Member,
    /// The application's opaque key for this record, such as `user-42`. It must hold no personal
    /// data. It is never sent to Klaviyo; the delivery events carry it.
    #[serde(default)]
    pub reference: Option<String>,
}

impl fmt::Debug for ListMembers {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ListMembers")
            .field("list_id", &format_args!("[redacted]"))
            .field("member", &self.member)
            .field("reference", &Redacted(&self.reference))
            .finish()
    }
}

impl ListMembers {
    /// `member` for the list `list_id`.
    #[must_use]
    pub fn new(list_id: impl Into<String>, member: Member) -> Self {
        Self {
            list_id: list_id.into(),
            member,
            reference: None,
        }
    }

    /// Sets the application's opaque key for this record, which the delivery events carry.
    #[must_use]
    pub fn reference(mut self, reference: impl Into<String>) -> Self {
        self.reference = Some(reference.into());
        self
    }
}

/// One operation for Klaviyo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[expect(
    clippy::large_enum_variant,
    reason = "an operation is moved a few times and never stored in bulk; a Box would show in every match"
)]
pub enum Operation {
    /// Creates or updates a profile: `POST /api/profile-import`.
    Profile(Profile),
    /// Tracks an event: `POST /api/events`.
    Event(Event),
    /// Adds a profile to a list: `POST /api/lists/{id}/relationships/profiles`, after an import of
    /// the identifier alone when the profile ID is not known.
    AddToList(ListMembers),
    /// Records a consent: `POST /api/profile-subscription-bulk-create-jobs`.
    Subscribe(Subscription),
    /// Records a revoked consent: `POST /api/profile-subscription-bulk-delete-jobs`.
    Unsubscribe(Unsubscription),
}

impl Profile {
    /// The checks of a profile, also inside an event.
    fn validate(&self) -> Result<(), InvalidOperation> {
        let identifiers = [&self.id, &self.email, &self.phone_number, &self.external_id];
        if !identifiers.into_iter().any(|value| is_set(value.as_ref())) {
            return Err(InvalidOperation::NoIdentifier);
        }
        if [&self.id, &self.email, &self.external_id]
            .into_iter()
            .any(|value| is_blank(value.as_ref()))
        {
            return Err(InvalidOperation::BlankIdentifier);
        }
        if self.phone_number.as_deref().is_some_and(|phone| !is_e164(phone)) {
            return Err(InvalidOperation::PhoneNotE164);
        }
        if self.location.as_ref().is_some_and(|location| {
            [location.latitude, location.longitude]
                .into_iter()
                .flatten()
                .any(|number| !number.is_finite())
        }) {
            return Err(InvalidOperation::NotFinite);
        }
        Ok(())
    }

    /// One text per identifier that is set, with its kind, in the order ID, email, phone, external
    /// ID. The email is trimmed and lower-case.
    pub(crate) fn identities(&self) -> Vec<String> {
        let mut identities = Vec::new();
        if let Some(id) = &self.id {
            identities.push(format!("id:{id}"));
        }
        if let Some(email) = &self.email {
            identities.push(format!("email:{}", email.trim().to_lowercase()));
        }
        if let Some(phone) = &self.phone_number {
            identities.push(format!("phone:{phone}"));
        }
        if let Some(external) = &self.external_id {
            identities.push(format!("external:{external}"));
        }
        identities
    }

    /// The JSON:API `profile` resource: the attributes that are set, and the ID when it is set.
    fn resource(&self) -> Value {
        let mut attributes = Map::new();
        insert_set(
            &mut attributes,
            [
                ("email", self.email.as_ref()),
                ("phone_number", self.phone_number.as_ref()),
                ("external_id", self.external_id.as_ref()),
                ("first_name", self.first_name.as_ref()),
                ("last_name", self.last_name.as_ref()),
                ("organization", self.organization.as_ref()),
                ("locale", self.locale.as_ref()),
                ("title", self.title.as_ref()),
                ("image", self.image.as_ref()),
            ],
        );
        if let Some(location) = self.location.as_ref().map(Location::attributes)
            && !location.is_empty()
        {
            attributes.insert("location".to_owned(), Value::Object(location));
        }
        if !self.properties.is_empty() {
            attributes.insert("properties".to_owned(), Value::Object(self.properties.clone()));
        }
        let mut resource = json!({ "type": "profile", "attributes": attributes });
        if let Some(id) = &self.id {
            resource["id"] = json!(id);
        }
        resource
    }
}

impl Location {
    /// The fields that are set.
    fn attributes(&self) -> Map<String, Value> {
        let mut attributes = Map::new();
        insert_set(
            &mut attributes,
            [
                ("address1", self.address1.as_ref()),
                ("address2", self.address2.as_ref()),
                ("city", self.city.as_ref()),
                ("region", self.region.as_ref()),
                ("zip", self.zip.as_ref()),
                ("country", self.country.as_ref()),
                ("timezone", self.timezone.as_ref()),
                ("ip", self.ip.as_ref()),
            ],
        );
        for (key, value) in [("latitude", self.latitude), ("longitude", self.longitude)] {
            if let Some(value) = value {
                attributes.insert(key.to_owned(), json!(value));
            }
        }
        attributes
    }
}

impl Event {
    /// The checks of an event. `now` is Unix seconds.
    fn validate(&self, now: i64) -> Result<(), InvalidOperation> {
        if self.metric.trim().is_empty() || self.metric.chars().count() >= 128 {
            return Err(InvalidOperation::MetricName);
        }
        if self.unique_id.trim().is_empty() {
            return Err(InvalidOperation::BlankUniqueId);
        }
        if self.profile.reference.is_some() {
            return Err(InvalidOperation::ReferenceOnEventProfile);
        }
        self.profile.validate()?;
        if self.value.is_some_and(|value| !value.is_finite()) {
            return Err(InvalidOperation::NotFinite);
        }
        if self.properties.len() > 400 {
            return Err(InvalidOperation::TooManyProperties);
        }
        if self
            .time
            .is_some_and(|time| time < YEAR_1990 || time > now.saturating_add(YEAR) || rfc3339(time).is_none())
        {
            return Err(InvalidOperation::TimeOutOfRange);
        }
        Ok(())
    }

    /// The body of `POST /api/events`.
    fn body(&self) -> Value {
        let mut attributes = json!({
            "properties": self.properties,
            "unique_id": self.unique_id,
            "metric": { "data": { "type": "metric", "attributes": { "name": self.metric } } },
            "profile": { "data": self.profile.resource() },
        });
        if let Some(time) = self.time.and_then(rfc3339) {
            attributes["time"] = json!(time);
        }
        if let Some(value) = self.value {
            attributes["value"] = json!(value);
        }
        if let Some(currency) = &self.value_currency {
            attributes["value_currency"] = json!(currency);
        }
        if self.backfill {
            attributes["backfill"] = json!(true);
        }
        json!({ "data": { "type": "event", "attributes": attributes } })
    }
}

impl Subscription {
    /// The checks of a subscription. `now` is Unix seconds.
    fn validate(&self, now: i64) -> Result<(), InvalidOperation> {
        if self.email_consent.is_none() && self.sms_consent.is_none() {
            return Err(InvalidOperation::NoConsent);
        }
        if (self.email_consent.is_some() && !is_set(self.email.as_ref()))
            || (self.sms_consent.is_some() && self.phone_number.is_none())
        {
            return Err(InvalidOperation::ConsentWithoutIdentifier);
        }
        if self.phone_number.as_deref().is_some_and(|phone| !is_e164(phone)) {
            return Err(InvalidOperation::PhoneNotE164);
        }
        if [&self.profile_id, &self.email]
            .into_iter()
            .any(|value| is_blank(value.as_ref()))
        {
            return Err(InvalidOperation::BlankIdentifier);
        }
        if self.list_id.as_deref().is_some_and(|list| !is_list_id(list)) {
            return Err(InvalidOperation::ListId);
        }
        if self
            .consented_at
            .is_some_and(|at| at < YEAR_1990 || at >= now || rfc3339(at).is_none())
        {
            return Err(InvalidOperation::ConsentTimeOutOfRange);
        }
        Ok(())
    }

    /// The body of `POST /api/profile-subscription-bulk-create-jobs`.
    fn body(&self) -> Value {
        // One validated time builds `historical_import` and every channel, or neither.
        let consented_at = self.consented_at.and_then(rfc3339);
        let consent = || match &consented_at {
            Some(at) => json!({ "consent": "SUBSCRIBED", "consented_at": at }),
            None => json!({ "consent": "SUBSCRIBED" }),
        };
        let mut attributes = Map::new();
        insert_set(
            &mut attributes,
            [
                ("email", self.email.as_ref()),
                ("phone_number", self.phone_number.as_ref()),
            ],
        );
        if let Some(date) = self.age_gated_date_of_birth {
            attributes.insert("age_gated_date_of_birth".to_owned(), json!(date.to_string()));
        }
        attributes.insert(
            "subscriptions".to_owned(),
            subscriptions(self.email_consent, self.sms_consent, consent),
        );
        let mut profile = json!({ "type": "profile", "attributes": attributes });
        if let Some(id) = &self.profile_id {
            profile["id"] = json!(id);
        }
        let mut job = json!({ "profiles": { "data": [profile] } });
        if consented_at.is_some() {
            job["historical_import"] = json!(true);
        }
        if let Some(source) = &self.custom_source {
            job["custom_source"] = json!(source);
        }
        let mut data = json!({ "type": "profile-subscription-bulk-create-job", "attributes": job });
        if let Some(list) = &self.list_id {
            data["relationships"] = json!({ "list": { "data": { "type": "list", "id": list } } });
        }
        json!({ "data": data })
    }
}

impl Unsubscription {
    /// The checks of an unsubscription.
    fn validate(&self) -> Result<(), InvalidOperation> {
        if self.email_consent.is_none() && self.sms_consent.is_none() {
            return Err(InvalidOperation::NoConsent);
        }
        if (self.email_consent.is_some() && !is_set(self.email.as_ref()))
            || (self.sms_consent.is_some() && self.phone_number.is_none())
        {
            return Err(InvalidOperation::ConsentWithoutIdentifier);
        }
        if self.phone_number.as_deref().is_some_and(|phone| !is_e164(phone)) {
            return Err(InvalidOperation::PhoneNotE164);
        }
        if is_blank(self.email.as_ref()) {
            return Err(InvalidOperation::BlankIdentifier);
        }
        Ok(())
    }

    /// The body of `POST /api/profile-subscription-bulk-delete-jobs`. No list: the consent is
    /// revoked for every list.
    fn body(&self) -> Value {
        let mut attributes = Map::new();
        insert_set(
            &mut attributes,
            [
                ("email", self.email.as_ref()),
                ("phone_number", self.phone_number.as_ref()),
            ],
        );
        attributes.insert(
            "subscriptions".to_owned(),
            subscriptions(
                self.email_consent,
                self.sms_consent,
                || json!({ "consent": "UNSUBSCRIBED" }),
            ),
        );
        json!({ "data": { "type": "profile-subscription-bulk-delete-job", "attributes": {
            "profiles": { "data": [{ "type": "profile", "attributes": attributes }] } } } })
    }
}

/// The `subscriptions` object: a key for each channel whose consent is set, and nothing else.
fn subscriptions(email: Option<EmailConsent>, sms: Option<SmsConsent>, consent: impl Fn() -> Value) -> Value {
    let mut channels = Map::new();
    if let Some(email) = email {
        let kind = match email {
            EmailConsent::Marketing => "marketing",
        };
        channels.insert("email".to_owned(), json!({ kind: consent() }));
    }
    if let Some(sms) = sms {
        let kinds: &[&str] = match sms {
            SmsConsent::Marketing => &["marketing"],
            SmsConsent::Transactional => &["transactional"],
            SmsConsent::MarketingAndTransactional => &["marketing", "transactional"],
        };
        let kinds: Map<String, Value> = kinds.iter().map(|kind| ((*kind).to_owned(), consent())).collect();
        channels.insert("sms".to_owned(), Value::Object(kinds));
    }
    Value::Object(channels)
}

impl ListMembers {
    /// The checks of a list member.
    fn validate(&self) -> Result<(), InvalidOperation> {
        if !is_list_id(&self.list_id) {
            return Err(InvalidOperation::ListId);
        }
        match &self.member {
            Member::PhoneNumber(phone) if !is_e164(phone) => Err(InvalidOperation::PhoneNotE164),
            Member::ProfileId(text) | Member::Email(text) | Member::ExternalId(text) if text.trim().is_empty() => {
                Err(InvalidOperation::BlankIdentifier)
            }
            _ => Ok(()),
        }
    }

    /// The body of the import that finds or creates the profile by its one identifier. It carries
    /// no other attribute, so it changes nothing else on the profile. `None` for a profile ID.
    pub(crate) fn import(&self) -> Option<Value> {
        let attributes = match &self.member {
            Member::ProfileId(_) => return None,
            Member::Email(email) => json!({ "email": email }),
            Member::PhoneNumber(phone) => json!({ "phone_number": phone }),
            Member::ExternalId(id) => json!({ "external_id": id }),
        };
        Some(json!({ "data": { "type": "profile", "attributes": attributes } }))
    }

    /// The path segments after `/api` and the body of the list request for `profile_id`.
    pub(crate) fn request(&self, profile_id: &str) -> ([&str; 4], Value) {
        (
            ["lists", &self.list_id, "relationships", "profiles"],
            json!({ "data": [{ "type": "profile", "id": profile_id }] }),
        )
    }
}

impl From<Profile> for Operation {
    fn from(profile: Profile) -> Self {
        Self::Profile(profile)
    }
}

impl From<Event> for Operation {
    fn from(event: Event) -> Self {
        Self::Event(event)
    }
}

impl From<ListMembers> for Operation {
    fn from(members: ListMembers) -> Self {
        Self::AddToList(members)
    }
}

impl From<Subscription> for Operation {
    fn from(subscription: Subscription) -> Self {
        Self::Subscribe(subscription)
    }
}

impl From<Unsubscription> for Operation {
    fn from(unsubscription: Unsubscription) -> Self {
        Self::Unsubscribe(unsubscription)
    }
}

impl Operation {
    /// Which operation this is.
    #[must_use]
    pub const fn kind(&self) -> OperationKind {
        match self {
            Self::Profile(_) => OperationKind::Profile,
            Self::Event(_) => OperationKind::Event,
            Self::AddToList(_) => OperationKind::AddToList,
            Self::Subscribe(_) => OperationKind::Subscribe,
            Self::Unsubscribe(_) => OperationKind::Unsubscribe,
        }
    }

    /// The reference of a profile, an event or a list member. `None` for a consent change.
    #[must_use]
    pub fn reference(&self) -> Option<&str> {
        match self {
            Self::Profile(profile) => profile.reference.as_deref(),
            Self::Event(event) => event.reference.as_deref(),
            Self::AddToList(members) => members.reference.as_deref(),
            Self::Subscribe(_) | Self::Unsubscribe(_) => None,
        }
    }

    /// Sets an event's `time` to `now` (Unix seconds) where it is `None`.
    pub(crate) fn stamp(&mut self, now: i64) {
        if let Self::Event(event) = self {
            event.time.get_or_insert(now);
        }
    }

    /// The checks `send`, `send_now` and the fake run. `now` is Unix seconds.
    pub(crate) fn validate(&self, now: i64) -> Result<(), InvalidOperation> {
        match self {
            Self::Profile(profile) => profile.validate(),
            Self::Event(event) => event.validate(now),
            Self::AddToList(members) => members.validate(),
            Self::Subscribe(subscription) => subscription.validate(now),
            Self::Unsubscribe(unsubscription) => unsubscription.validate(),
        }
    }

    /// What names the profile of an import for the import stamp: one text per identifier that is
    /// set. Every other operation has none.
    pub(crate) fn guards(&self) -> Vec<String> {
        match self {
            Self::Profile(profile) => profile
                .identities()
                .into_iter()
                .map(|identity| format!("profile|{identity}"))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The endpoints the operation calls, by their rate-limit name. A list member named by an
    /// identifier calls the import endpoint and then the list endpoint.
    pub(crate) fn endpoints(&self) -> Vec<&'static str> {
        match self {
            Self::Profile(_) => vec![IMPORT],
            Self::Event(_) => vec!["events"],
            Self::AddToList(members) if members.import().is_some() => vec![IMPORT, LIST],
            Self::AddToList(_) => vec![LIST],
            Self::Subscribe(_) => vec!["subscribe"],
            Self::Unsubscribe(_) => vec!["unsubscribe"],
        }
    }

    /// The path segment after `/api` and the body of the one request of every operation but a
    /// list member, which `ListMembers::import` and `ListMembers::request` build.
    pub(crate) fn request(&self) -> Option<(&'static str, Value)> {
        match self {
            Self::Profile(profile) => Some(("profile-import", json!({ "data": profile.resource() }))),
            Self::Event(event) => Some(("events", event.body())),
            Self::AddToList(_) => None,
            Self::Subscribe(subscription) => Some(("profile-subscription-bulk-create-jobs", subscription.body())),
            Self::Unsubscribe(unsubscription) => Some(("profile-subscription-bulk-delete-jobs", unsubscription.body())),
        }
    }

    /// Whether the request asks Klaviyo to record or revoke an SMS consent for a phone number.
    pub(crate) fn wants_sms(&self) -> bool {
        match self {
            Self::Subscribe(subscription) => subscription.sms_consent.is_some(),
            Self::Unsubscribe(unsubscription) => unsubscription.sms_consent.is_some(),
            _ => false,
        }
    }
}

/// An operation that `Klaviyo::send` queues: a profile, an event or a list member. A consent change
/// is not one; it is sent with `Klaviyo::send_now`, from a job of the application that loads the
/// current consent when it runs.
///
/// ```compile_fail,E0277
/// use laravel_klaviyo::{EmailConsent, Queued, Subscription};
///
/// let queued: Queued = Subscription::new().email("ann@example.test", EmailConsent::Marketing).into();
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[expect(
    clippy::large_enum_variant,
    reason = "an operation is moved a few times and never stored in bulk; a Box would show in every match"
)]
pub enum Queued {
    /// Creates or updates a profile.
    Profile(Profile),
    /// Tracks an event.
    Event(Event),
    /// Adds a profile to a list.
    AddToList(ListMembers),
}

impl From<Profile> for Queued {
    fn from(profile: Profile) -> Self {
        Self::Profile(profile)
    }
}

impl From<Event> for Queued {
    fn from(event: Event) -> Self {
        Self::Event(event)
    }
}

impl From<ListMembers> for Queued {
    fn from(members: ListMembers) -> Self {
        Self::AddToList(members)
    }
}

impl Queued {
    /// Sets an event's `time` to `now` (Unix seconds) where it is `None`.
    pub(crate) fn stamp(&mut self, now: i64) {
        if let Self::Event(event) = self {
            event.time.get_or_insert(now);
        }
    }

    /// The checks of `Operation::validate`. `now` is Unix seconds.
    pub(crate) fn validate(&self, now: i64) -> Result<(), InvalidOperation> {
        match self {
            Self::Profile(profile) => profile.validate(),
            Self::Event(event) => event.validate(now),
            Self::AddToList(members) => members.validate(),
        }
    }
}

impl From<Queued> for Operation {
    fn from(queued: Queued) -> Self {
        match queued {
            Queued::Profile(profile) => Self::Profile(profile),
            Queued::Event(event) => Self::Event(event),
            Queued::AddToList(members) => Self::AddToList(members),
        }
    }
}

/// Which operation it is. Holds no personal data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OperationKind {
    /// A profile import.
    Profile,
    /// An event.
    Event,
    /// A list member.
    AddToList,
    /// A consent given.
    Subscribe,
    /// A consent taken back.
    Unsubscribe,
}

/// Why an operation cannot be sent. It holds no value of the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidOperation {
    /// A profile needs an ID, an email address, a phone number or an external ID.
    #[error("the profile has no identifier")]
    NoIdentifier,
    /// An ID, an email address or an external ID is set and blank.
    #[error("an identifier is blank")]
    BlankIdentifier,
    /// A phone number is not `+` and 1 to 15 digits, of which the first is not 0.
    #[error("the phone number is not in E.164 form")]
    PhoneNotE164,
    /// A list ID is not 1 to 64 ASCII letters, digits, `_` or `-`.
    #[error("the list ID is not 1 to 64 letters, digits, `_` or `-`")]
    ListId,
    /// A latitude, a longitude or an event's value is NaN or infinite.
    #[error("a number is not finite")]
    NotFinite,
    /// The metric name is blank or has 128 characters or more.
    #[error("the metric name is blank or too long")]
    MetricName,
    /// The event's `unique_id` is blank.
    #[error("the unique_id is blank")]
    BlankUniqueId,
    /// The profile of an event has a reference; the event has its own.
    #[error("an event's profile has a reference")]
    ReferenceOnEventProfile,
    /// The event has more than 400 properties.
    #[error("the event has more than 400 properties")]
    TooManyProperties,
    /// The event's time is before 1990 or more than a year ahead.
    #[error("the event time is before 1990 or more than a year ahead")]
    TimeOutOfRange,
    /// No channel has a consent.
    #[error("no consent is named")]
    NoConsent,
    /// A consent is named without the email address or phone number it is for.
    #[error("a consent is named without its email address or phone number")]
    ConsentWithoutIdentifier,
    /// A historical consent time is before 1990 or not in the past.
    #[error("the historical consent time is before 1990 or not in the past")]
    ConsentTimeOutOfRange,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-03T21:12:06Z.
    const NOW: i64 = 1_796_332_326;

    fn profile() -> Profile {
        Profile::new().email("ann@example.test")
    }

    fn event() -> Event {
        Event::new("Placed Order", profile())
    }

    fn located(latitude: f64) -> Profile {
        profile().location(Location {
            latitude: Some(latitude),
            ..Location::default()
        })
    }

    fn subscription() -> Subscription {
        Subscription::new().email("ann@example.test", EmailConsent::Marketing)
    }

    fn check(operation: impl Into<Operation>) -> Result<(), InvalidOperation> {
        operation.into().validate(NOW)
    }

    /// The operation as it loads from its own JSON.
    fn reloaded(operation: impl Into<Operation>) -> Operation {
        serde_json::from_value(serde_json::to_value(operation.into()).unwrap()).unwrap()
    }

    #[test]
    fn valid_operations_pass() {
        let operations: Vec<Operation> = vec![
            profile().into(),
            Profile::new().id("01ID").into(),
            Profile::new().phone_number("+16505550100").into(),
            Profile::new().external_id("user-42").into(),
            located(40.7).into(),
            event().into(),
            Event::new("x".repeat(127), profile()).into(),
            event().value(49.9, "USD").time(NOW).into(),
            ListMembers::new("Y6nRLr", Member::Email("ann@example.test".into())).into(),
            ListMembers::new("a".repeat(64), Member::ProfileId("01ID".into())).into(),
            subscription().into(),
            Subscription::new().sms("+16505550100", SmsConsent::Marketing).into(),
            Subscription::new()
                .email_address("ann@example.test")
                .sms("+16505550100", SmsConsent::Transactional)
                .list("Y6nRLr")
                .historical(NOW - 1)
                .into(),
            Unsubscription::new()
                .email("ann@example.test", EmailConsent::Marketing)
                .into(),
            Unsubscription::new().sms("+16505550100", SmsConsent::Marketing).into(),
        ];
        let mut properties = event();
        for index in 0..400 {
            properties = properties.property(format!("p{index}"), index);
        }
        for operation in operations.into_iter().chain([properties.into()]) {
            assert_eq!(operation.validate(NOW), Ok(()), "{operation:?}");
        }
    }

    #[test]
    fn every_check_through_a_setter() {
        use InvalidOperation::*;
        let mut many = event();
        for index in 0..401 {
            many = many.property(format!("p{index}"), index);
        }
        let cases: Vec<(InvalidOperation, Operation)> = vec![
            (NoIdentifier, Profile::new().first_name("Ann").into()),
            (NoIdentifier, Profile::new().email(" ").into()),
            (NoIdentifier, Event::new("X", Profile::new().first_name("Ann")).into()),
            (BlankIdentifier, Profile::new().id("01ID").email(" ").into()),
            (
                BlankIdentifier,
                Profile::new().email("a@example.test").external_id("").into(),
            ),
            (BlankIdentifier, ListMembers::new("L", Member::Email(" ".into())).into()),
            (BlankIdentifier, subscription().profile_id(" ").into()),
            (PhoneNotE164, profile().phone_number("650 555 0100").into()),
            (PhoneNotE164, Event::new("X", profile().phone_number("+0123")).into()),
            (
                PhoneNotE164,
                ListMembers::new("L", Member::PhoneNumber("16505550100".into())).into(),
            ),
            (
                PhoneNotE164,
                Subscription::new().sms("+1 650", SmsConsent::Marketing).into(),
            ),
            (
                PhoneNotE164,
                Unsubscription::new().sms("", SmsConsent::Marketing).into(),
            ),
            (ListId, ListMembers::new(".", Member::ProfileId("01ID".into())).into()),
            (ListId, ListMembers::new(" ", Member::ProfileId("01ID".into())).into()),
            (ListId, subscription().list("..").into()),
            (
                ListId,
                ListMembers::new("../x", Member::ProfileId("01ID".into())).into(),
            ),
            (
                ListId,
                ListMembers::new("a".repeat(65), Member::ProfileId("01ID".into())).into(),
            ),
            (ListId, subscription().list("ann@example.test").into()),
            (NotFinite, event().value(f64::NAN, "USD").into()),
            (NotFinite, event().value(f64::INFINITY, "USD").into()),
            (NotFinite, located(f64::NAN).into()),
            (MetricName, Event::new(" ", profile()).into()),
            (MetricName, Event::new("x".repeat(128), profile()).into()),
            (BlankUniqueId, event().unique_id(" ").into()),
            (
                ReferenceOnEventProfile,
                Event::new("X", profile().reference("user-1")).into(),
            ),
            (TooManyProperties, many.into()),
            (TimeOutOfRange, event().time(YEAR_1990 - 1).into()),
            (NoConsent, Subscription::new().email_address("a@example.test").into()),
            (NoConsent, Unsubscription::new().into()),
            (
                ConsentWithoutIdentifier,
                Subscription::new().email(" ", EmailConsent::Marketing).into(),
            ),
            (
                ConsentWithoutIdentifier,
                Unsubscription::new().email("", EmailConsent::Marketing).into(),
            ),
            (ConsentTimeOutOfRange, subscription().historical(NOW).into()),
        ];
        for (expected, operation) in cases {
            assert_eq!(operation.validate(NOW), Err(expected), "{operation:?}");
        }
    }

    #[test]
    fn every_check_by_assignment_and_from_a_stored_value() {
        use InvalidOperation::*;
        let mut cases: Vec<(InvalidOperation, Operation)> = Vec::new();
        let mut no_identifier = Profile::new();
        no_identifier.last_name = Some("Lee".into());
        cases.push((NoIdentifier, no_identifier.into()));
        let mut blank = profile();
        blank.id = Some(String::new());
        cases.push((BlankIdentifier, blank.into()));
        let mut phone = profile();
        phone.phone_number = Some("+1650555010a".into());
        cases.push((PhoneNotE164, phone.into()));
        let mut list = ListMembers::new("L", Member::ExternalId("user-42".into()));
        list.list_id = "..".into();
        cases.push((ListId, list.clone().into()));
        let mut member = list;
        member.list_id = "L".into();
        member.member = Member::ExternalId(" ".into());
        cases.push((BlankIdentifier, member.into()));
        let mut metric = event();
        metric.metric = String::new();
        cases.push((MetricName, metric.into()));
        let mut unique = event();
        unique.unique_id = String::new();
        cases.push((BlankUniqueId, unique.into()));
        let mut reference = event();
        reference.profile.reference = Some("user-1".into());
        cases.push((ReferenceOnEventProfile, reference.into()));
        let mut many = event();
        many.properties = (0..401)
            .map(|index| (format!("p{index}"), Value::from(index)))
            .collect();
        cases.push((TooManyProperties, many.into()));
        let mut time = event();
        time.time = Some(i64::MAX);
        cases.push((TimeOutOfRange, time.into()));
        cases.push((NoConsent, Subscription::new().into()));
        let mut sms = Subscription::new();
        sms.sms_consent = Some(SmsConsent::Marketing);
        cases.push((ConsentWithoutIdentifier, sms.into()));
        let mut revoked = Unsubscription::new();
        revoked.email_consent = Some(EmailConsent::Marketing);
        cases.push((ConsentWithoutIdentifier, revoked.into()));
        let mut unsubscription_phone = Unsubscription::new();
        unsubscription_phone.phone_number = Some("+0".into());
        unsubscription_phone.sms_consent = Some(SmsConsent::Transactional);
        cases.push((PhoneNotE164, unsubscription_phone.into()));
        let mut unsubscription_email = Unsubscription::new().sms("+16505550100", SmsConsent::Marketing);
        unsubscription_email.email = Some(" ".into());
        cases.push((BlankIdentifier, unsubscription_email.into()));
        let mut subscription_list = subscription();
        subscription_list.list_id = Some(".".into());
        cases.push((ListId, subscription_list.into()));
        let mut consented = subscription();
        consented.consented_at = Some(i64::MIN);
        cases.push((ConsentTimeOutOfRange, consented.into()));
        for (expected, operation) in cases {
            assert_eq!(operation.validate(NOW), Err(expected), "{operation:?}");
            // Every check but `NotFinite` can arrive in a stored value: JSON has no NaN.
            assert_eq!(reloaded(operation).validate(NOW), Err(expected));
        }
        // By assignment, `NotFinite` for a value and a longitude.
        let mut value = event();
        value.value = Some(f64::NEG_INFINITY);
        assert_eq!(check(value), Err(NotFinite));
        let mut longitude = profile();
        longitude.location = Some(Location {
            longitude: Some(f64::NAN),
            ..Location::default()
        });
        assert_eq!(check(longitude), Err(NotFinite));
    }

    #[test]
    fn the_time_bounds() {
        let event_at = |time: i64| check(event().time(time));
        for time in [YEAR_1990, NOW, NOW + YEAR] {
            assert_eq!(event_at(time), Ok(()), "{time}");
        }
        for time in [YEAR_1990 - 1, NOW + YEAR + 1, i64::MIN, i64::MAX] {
            assert_eq!(event_at(time), Err(InvalidOperation::TimeOutOfRange), "{time}");
        }
        let consented_at = |at: i64| check(subscription().historical(at));
        for at in [YEAR_1990, NOW - 1] {
            assert_eq!(consented_at(at), Ok(()), "{at}");
        }
        for at in [YEAR_1990 - 1, 0, NOW, NOW + YEAR + 1, i64::MIN, i64::MAX] {
            assert_eq!(consented_at(at), Err(InvalidOperation::ConsentTimeOutOfRange), "{at}");
        }
    }

    #[test]
    fn stamp_sets_a_missing_event_time_only() {
        let mut operation = Operation::from(event());
        operation.stamp(NOW);
        assert!(matches!(&operation, Operation::Event(event) if event.time == Some(NOW)));
        let mut operation = Operation::from(event().time(YEAR_1990));
        operation.stamp(NOW);
        assert!(matches!(&operation, Operation::Event(event) if event.time == Some(YEAR_1990)));
        let mut queued = Queued::from(event());
        queued.stamp(NOW);
        assert!(matches!(&queued, Queued::Event(event) if event.time == Some(NOW)));
        let mut queued = Queued::from(event().time(YEAR_1990));
        queued.stamp(NOW);
        assert!(matches!(&queued, Queued::Event(event) if event.time == Some(YEAR_1990)));
    }

    #[test]
    fn queued_runs_the_checks_of_its_operation() {
        let cases: Vec<Queued> = vec![
            profile().into(),
            Profile::new().into(),
            event().time(YEAR_1990 - 1).into(),
            event().into(),
            ListMembers::new("..", Member::ProfileId("01ID".into())).into(),
        ];
        for queued in cases {
            assert_eq!(queued.validate(NOW), Operation::from(queued.clone()).validate(NOW));
        }
    }

    #[test]
    fn the_guards_of_a_profile_and_of_the_other_operations() {
        let profile = Profile::new()
            .id("01ID")
            .email(" Ann@Example.Test ")
            .phone_number("+16505550100")
            .external_id("user-42");
        assert_eq!(
            Operation::from(profile).guards(),
            [
                "profile|id:01ID",
                "profile|email:ann@example.test",
                "profile|phone:+16505550100",
                "profile|external:user-42",
            ]
        );
        assert_eq!(
            Operation::from(Profile::new().external_id("user-42")).guards(),
            ["profile|external:user-42"]
        );
        let others: Vec<Operation> = vec![
            event().into(),
            ListMembers::new("L", Member::Email("ann@example.test".into())).into(),
            subscription().into(),
            Unsubscription::new()
                .email("ann@example.test", EmailConsent::Marketing)
                .into(),
        ];
        for operation in others {
            assert!(operation.guards().is_empty(), "{operation:?}");
        }
    }

    #[test]
    fn the_endpoints_of_each_operation() {
        let member = |member| Operation::from(ListMembers::new("L", member)).endpoints();
        assert_eq!(Operation::from(profile()).endpoints(), ["profile-import"]);
        assert_eq!(Operation::from(event()).endpoints(), ["events"]);
        assert_eq!(member(Member::ProfileId("01ID".into())), ["list-profiles"]);
        for identifier in [
            Member::Email("ann@example.test".into()),
            Member::PhoneNumber("+16505550100".into()),
            Member::ExternalId("user-42".into()),
        ] {
            assert_eq!(member(identifier), ["profile-import", "list-profiles"]);
        }
        assert_eq!(Operation::from(subscription()).endpoints(), ["subscribe"]);
        assert_eq!(
            Operation::from(Unsubscription::new().email("ann@example.test", EmailConsent::Marketing)).endpoints(),
            ["unsubscribe"]
        );
    }

    #[test]
    fn only_a_consent_change_with_an_sms_consent_wants_sms() {
        assert!(Operation::from(Subscription::new().sms("+16505550100", SmsConsent::Marketing)).wants_sms());
        assert!(!Operation::from(subscription().email_address("a@example.test")).wants_sms());
        assert!(Operation::from(Unsubscription::new().sms("+16505550100", SmsConsent::Marketing)).wants_sms());
        assert!(!Operation::from(Unsubscription::new().email("a@example.test", EmailConsent::Marketing)).wants_sms());
        assert!(!Operation::from(profile().phone_number("+16505550100")).wants_sms());
    }
}
