//! A Klaviyo profile and its location.
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Prints whether a value of the caller is set, never the value.
pub(crate) struct Redacted<'a, T>(pub(crate) &'a Option<T>);

impl<T> fmt::Debug for Redacted<'_, T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(if self.0.is_some() { "Some([redacted])" } else { "None" })
    }
}

/// A Klaviyo profile: identifiers and attributes. A field that is `None` is not sent, so Klaviyo
/// leaves it unchanged.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(default)]
pub struct Profile {
    /// Klaviyo's profile ID.
    pub id: Option<String>,
    /// The email address.
    pub email: Option<String>,
    /// The phone number, in E.164 form (`+` and 1 to 15 digits).
    pub phone_number: Option<String>,
    /// The application's ID for the person.
    pub external_id: Option<String>,
    /// The first name.
    pub first_name: Option<String>,
    /// The last name.
    pub last_name: Option<String>,
    /// The organization the person belongs to.
    pub organization: Option<String>,
    /// The locale, such as `en-US`.
    pub locale: Option<String>,
    /// The person's title at their organization.
    pub title: Option<String>,
    /// The URL of an image of the person.
    pub image: Option<String>,
    /// Where the person is.
    pub location: Option<Location>,
    /// Custom properties.
    pub properties: Map<String, Value>,
    /// The application's opaque key for this record, such as `user-42`. It must hold no personal
    /// data. It is never sent to Klaviyo; the delivery events carry it.
    pub reference: Option<String>,
}

impl fmt::Debug for Profile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Profile")
            .field("id", &Redacted(&self.id))
            .field("email", &Redacted(&self.email))
            .field("phone_number", &Redacted(&self.phone_number))
            .field("external_id", &Redacted(&self.external_id))
            .field("first_name", &Redacted(&self.first_name))
            .field("last_name", &Redacted(&self.last_name))
            .field("organization", &Redacted(&self.organization))
            .field("locale", &Redacted(&self.locale))
            .field("title", &Redacted(&self.title))
            .field("image", &Redacted(&self.image))
            .field("location", &Redacted(&self.location))
            .field("properties", &self.properties.len())
            .field("reference", &Redacted(&self.reference))
            .finish()
    }
}

impl Profile {
    /// A profile with no field set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets Klaviyo's profile ID.
    #[must_use]
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Sets the email address.
    #[must_use]
    pub fn email(mut self, email: impl Into<String>) -> Self {
        self.email = Some(email.into());
        self
    }

    /// Sets the phone number, in E.164 form. Setting it subscribes nothing.
    #[must_use]
    pub fn phone_number(mut self, phone: impl Into<String>) -> Self {
        self.phone_number = Some(phone.into());
        self
    }

    /// Sets the application's ID for the person.
    #[must_use]
    pub fn external_id(mut self, id: impl Into<String>) -> Self {
        self.external_id = Some(id.into());
        self
    }

    /// Sets the first name.
    #[must_use]
    pub fn first_name(mut self, name: impl Into<String>) -> Self {
        self.first_name = Some(name.into());
        self
    }

    /// Sets the last name.
    #[must_use]
    pub fn last_name(mut self, name: impl Into<String>) -> Self {
        self.last_name = Some(name.into());
        self
    }

    /// Sets the location.
    #[must_use]
    pub fn location(mut self, location: Location) -> Self {
        self.location = Some(location);
        self
    }

    /// Sets a custom property.
    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.properties.insert(key.into(), value.into());
        self
    }

    /// Sets the application's opaque key for this record, which the delivery events carry.
    #[must_use]
    pub fn reference(mut self, reference: impl Into<String>) -> Self {
        self.reference = Some(reference.into());
        self
    }
}

/// Where a profile's person is. A field that is `None` is not sent.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
#[serde(default)]
pub struct Location {
    /// The first line of the street address.
    pub address1: Option<String>,
    /// The second line of the street address.
    pub address2: Option<String>,
    /// The city.
    pub city: Option<String>,
    /// The region, such as a state or province.
    pub region: Option<String>,
    /// The postal code.
    pub zip: Option<String>,
    /// The country.
    pub country: Option<String>,
    /// The time zone, such as `America/New_York`.
    pub timezone: Option<String>,
    /// The IP address.
    pub ip: Option<String>,
    /// The latitude, in degrees.
    pub latitude: Option<f64>,
    /// The longitude, in degrees.
    pub longitude: Option<f64>,
}

impl fmt::Debug for Location {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Location")
            .field("address1", &Redacted(&self.address1))
            .field("address2", &Redacted(&self.address2))
            .field("city", &Redacted(&self.city))
            .field("region", &Redacted(&self.region))
            .field("zip", &Redacted(&self.zip))
            .field("country", &Redacted(&self.country))
            .field("timezone", &Redacted(&self.timezone))
            .field("ip", &Redacted(&self.ip))
            .field("latitude", &Redacted(&self.latitude))
            .field("longitude", &Redacted(&self.longitude))
            .finish()
    }
}

/// Whether `phone` is E.164: `+`, then 1 to 15 ASCII digits of which the first is not 0.
pub(crate) fn is_e164(phone: &str) -> bool {
    phone.strip_prefix('+').is_some_and(|digits| {
        (1..=15).contains(&digits.len()) && !digits.starts_with('0') && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::is_e164;

    #[test]
    fn e164_numbers_pass() {
        for phone in ["+1", "+16505550100", "+442079460958", "+123456789012345"] {
            assert!(is_e164(phone), "{phone}");
        }
    }

    #[test]
    fn other_numbers_fail() {
        for phone in [
            "",
            "+",
            "+0123",
            "+1234567890123456",
            "16505550100",
            "+1 650 555 0100",
            " +16505550100",
            "+16505550100 ",
            "+1-650-555-0100",
            "+1650555010a",
            "＋16505550100",
            "+١٦٥٠",
            "++16505550100",
        ] {
            assert!(!is_e164(phone), "{phone}");
        }
    }
}
