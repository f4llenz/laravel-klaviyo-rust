//! List members, the operations that can be sent, and why an operation cannot be sent.
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::consent::{Subscription, Unsubscription};
use crate::event::Event;
use crate::profile::{Profile, Redacted};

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
    /// A list ID is blank, `.` or `..`.
    #[error("the list ID is blank or a dot segment")]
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
