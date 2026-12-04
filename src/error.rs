//! Errors, and the rule for what their text may print.
use std::fmt;

use crate::operation::InvalidOperation;

/// Why an operation was not sent, or was not accepted. Neither `Display` nor `Debug` prints the
/// key, a value of the operation, or Klaviyo's `title` and `detail`.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The operation failed a check before any request.
    #[error("the operation is invalid: {0}")]
    Invalid(InvalidOperation),
    /// The package is turned off or has no private API key.
    #[error("Klaviyo is disabled or has no private API key")]
    Disabled,
    /// Klaviyo answered with a JSON:API error document.
    #[error("Klaviyo rejected the request: {0}")]
    Api(ApiError),
    /// Klaviyo answered with an error status and no error document, or with a redirect.
    #[error("Klaviyo answered with HTTP {status}")]
    Http {
        /// The HTTP status.
        status: u16,
    },
    /// HTTP 429: Klaviyo's rate limit was reached. Wait `retry_after` seconds before the next
    /// request; `None` when Klaviyo sent no whole number of seconds.
    #[error("Klaviyo's rate limit was reached{}", retry_text(*.retry_after))]
    RateLimited {
        /// The `Retry-After` header, in seconds.
        retry_after: Option<u64>,
    },
    /// No usable response arrived.
    #[error("the request to Klaviyo failed: {0}")]
    Transport(TransportError),
    /// A list member's import was accepted without a readable profile ID, so the list request was
    /// not made. Another attempt repeats the import.
    #[error("Klaviyo answered HTTP {status} without a readable profile ID")]
    Unconfirmed {
        /// The HTTP status.
        status: u16,
    },
    /// Klaviyo accepted the request and ignored its phone number, so the SMS change (a grant or a
    /// revocation) did not apply. Klaviyo accepted any email part for processing; with double
    /// opt-in, the person still has to confirm it. Correct the number, then send only the intended
    /// SMS change again.
    #[error("Klaviyo accepted the request and ignored the phone number")]
    PhoneIgnored,
    /// A queued import was not sent, because a newer import of the same profile was already
    /// accepted. This is the text of its `DeliveryFailed`; no method returns it.
    #[error("a newer change for the same profile was already sent")]
    Superseded,
    /// The dispatch failed, or the job failed inside `send` on the `sync` connection. The text
    /// never holds the framework's error, whose text can depend on the queue driver; on `sync` it
    /// holds the package's own error, which `error.downcast_ref::<Error>()` returns.
    #[error("{}", queue_text(.error))]
    Queue {
        /// The framework's error.
        error: laravel::Error,
    },
}

/// " (retry after N seconds)", or nothing.
fn retry_text(retry_after: Option<u64>) -> String {
    retry_after.map_or_else(String::new, |seconds| format!(" (retry after {seconds} seconds)"))
}

fn queue_text(error: &laravel::Error) -> String {
    match error.downcast_ref::<Error>() {
        Some(own) => format!("the operation failed on the sync connection: {own}"),
        None => "the operation could not be queued".to_owned(),
    }
}

/// `Error(` and the `Display` text. A derived `Debug` would print the framework error inside
/// `Queue`, with its inner error and context.
impl fmt::Debug for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Error({self})")
    }
}

impl Error {
    /// Whether another attempt may succeed: a connect failure or a timeout, HTTP 408, 429 and
    /// 5xx, and an import without a readable profile ID. Every other error is permanent.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::RateLimited { .. } | Self::Unconfirmed { .. } => true,
            Self::Transport(kind) => matches!(kind, TransportError::Connect | TransportError::Timeout),
            Self::Api(ApiError { status, .. }) | Self::Http { status } => *status == 408 || *status >= 500,
            _ => false,
        }
    }
}

/// Why no usable response arrived. It never holds the HTTP client's error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TransportError {
    /// No connection could be made.
    #[error("could not connect")]
    Connect,
    /// No status arrived within 10 seconds.
    #[error("timed out")]
    Timeout,
    /// The request could not be sent.
    #[error("the request could not be sent")]
    Other,
}

/// A JSON:API error document. `Display` and `Debug` print the status and, for each entry, a known
/// code and a pointer made of the package's own field names; anything else prints as `other`.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ApiError {
    /// The HTTP status.
    pub status: u16,
    /// The entries of `errors`.
    pub errors: Vec<ApiErrorItem>,
}

/// One entry of `errors`. The fields hold Klaviyo's text as it came: read them with care, because
/// `detail` can repeat request data.
#[derive(Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ApiErrorItem {
    /// Klaviyo's `code`, such as `invalid`.
    pub code: String,
    /// Klaviyo's `title`. Never printed.
    pub title: String,
    /// Klaviyo's `detail`. It can repeat request data. Never printed.
    pub detail: String,
    /// `source.pointer`, such as `/data/attributes/phone_number`.
    pub pointer: Option<String>,
    /// `source.parameter`. Never printed.
    pub parameter: Option<String>,
    /// `meta.duplicate_profile_id` of a 409: the profile that already has the identifier.
    pub duplicate_profile_id: Option<String>,
}

/// The codes that are printed. Klaviyo publishes no list: `invalid` is in its error guide, and
/// the others are the codes of the REST framework its API answers with.
const CODES: [&str; 12] = [
    "invalid",
    "not_found",
    "throttled",
    "duplicate_profile",
    "not_authenticated",
    "authentication_failed",
    "permission_denied",
    "method_not_allowed",
    "not_acceptable",
    "unsupported_media_type",
    "parse_error",
    "error",
];

/// The words a printed pointer is made of: the field names of the package's own requests.
const FIELDS: [&str; 46] = [
    "data",
    "attributes",
    "relationships",
    "id",
    "type",
    "meta",
    "email",
    "phone_number",
    "external_id",
    "first_name",
    "last_name",
    "organization",
    "locale",
    "title",
    "image",
    "location",
    "address1",
    "address2",
    "city",
    "region",
    "zip",
    "country",
    "timezone",
    "ip",
    "latitude",
    "longitude",
    "properties",
    "metric",
    "name",
    "profile",
    "profiles",
    "time",
    "value",
    "value_currency",
    "unique_id",
    "backfill",
    "subscriptions",
    "sms",
    "marketing",
    "transactional",
    "consent",
    "consented_at",
    "historical_import",
    "custom_source",
    "age_gated_date_of_birth",
    "list",
];

/// The code when it is a known one, else `other`.
fn known_code(code: &str) -> &str {
    CODES.iter().find(|known| **known == code).copied().unwrap_or("other")
}

/// The pointer when it is `/data`, or `/data/` and parts that are each a field name of the
/// package's requests or a number of at most three digits, else `other`.
fn known_pointer(pointer: &str) -> &str {
    let known = |part: &str| {
        FIELDS.contains(&part)
            || (!part.is_empty() && part.len() <= 3 && part.bytes().all(|byte| byte.is_ascii_digit()))
    };
    match pointer.strip_prefix("/data") {
        Some("") => pointer,
        Some(rest) if rest.strip_prefix('/').is_some_and(|parts| parts.split('/').all(known)) => pointer,
        _ => "other",
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "HTTP {}", self.status)?;
        for item in &self.errors {
            write!(formatter, " [{}", known_code(&item.code))?;
            if let Some(pointer) = &item.pointer {
                write!(formatter, " at {}", known_pointer(pointer))?;
            }
            formatter.write_str("]")?;
        }
        Ok(())
    }
}

/// The same text as `Display`.
impl fmt::Debug for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

/// The known code, or `other`.
impl fmt::Debug for ApiErrorItem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(known_code(&self.code))
    }
}
