//! The package's settings and their checks.
use std::fmt;
use std::net::IpAddr;

use laravel::config::Section;
use laravel::http::client::reqwest::Url;

/// The package's settings, read from the environment.
#[derive(Clone, Section)]
pub struct KlaviyoConfig {
    /// The private API key (`pk_…`). `Debug` does not print it.
    #[env("KLAVIYO_PRIVATE_API_KEY")]
    pub private_api_key: Option<String>,
    /// The API revision sent with every request, such as `2026-10-15`.
    #[env("KLAVIYO_REVISION", default = "2026-10-15")]
    pub revision: String,
    /// On or off. Unset: on when the key is set.
    #[env("KLAVIYO_ENABLED")]
    pub enabled: Option<bool>,
    /// The API origin: `https`, or `http` on a loopback host for a local mock.
    #[env("KLAVIYO_BASE_URL", default = "https://a.klaviyo.com")]
    pub base_url: String,
    /// The queue connection of the package's jobs. Unset: the default connection.
    #[env("KLAVIYO_QUEUE_CONNECTION")]
    pub queue_connection: Option<String>,
    /// The queue of the package's jobs. Unset: the connection's default queue.
    #[env("KLAVIYO_QUEUE")]
    pub queue: Option<String>,
}

impl fmt::Debug for KlaviyoConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KlaviyoConfig")
            .field(
                "private_api_key",
                &self.private_api_key.as_ref().map(|_| format_args!("[redacted]")),
            )
            .field("revision", &self.revision)
            .field("enabled", &self.enabled)
            .field("base_url", &self.base_url)
            .field("queue_connection", &self.queue_connection)
            .field("queue", &self.queue)
            .finish()
    }
}

impl KlaviyoConfig {
    /// Whether requests are sent: `enabled` is not false, and the key is set and not empty.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled != Some(false) && self.private_api_key.as_deref().is_some_and(|key| !key.is_empty())
    }

    /// The canonical origin of `base_url`, or a message that names the variable and never its
    /// value.
    pub(crate) fn check(&self) -> Result<Url, String> {
        let key = self.private_api_key.as_deref().unwrap_or_default();
        if self.enabled == Some(true) && key.is_empty() {
            return Err("KLAVIYO_ENABLED is true and KLAVIYO_PRIVATE_API_KEY is not set".into());
        }
        if !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("KLAVIYO_PRIVATE_API_KEY holds a space or a character a header cannot carry".into());
        }
        if !is_revision(&self.revision) {
            return Err("KLAVIYO_REVISION must look like 2026-10-15 or 2026-10-15.pre".into());
        }
        origin(&self.base_url).map_err(|reason| format!("KLAVIYO_BASE_URL {reason}"))
    }
}

/// `YYYY-MM-DD`, optionally followed by `.` and letters or digits.
fn is_revision(value: &str) -> bool {
    let (date, suffix) = value
        .split_once('.')
        .map_or((value, None), |(date, suffix)| (date, Some(suffix)));
    let bytes = date.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| {
            if index == 4 || index == 7 {
                *byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
        && suffix.is_none_or(|suffix| !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// The parsed origin: `https`, or `http` on `localhost` or a loopback IP address; no user name or
/// password, no path other than `/`, no query and no fragment.
fn origin(base: &str) -> Result<Url, &'static str> {
    let url = Url::parse(base).map_err(|_| "is not a URL")?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if host.is_empty() || !(url.scheme() == "https" || (url.scheme() == "http" && loopback)) {
        return Err("must be https, or http on a loopback host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not hold a user name or password");
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err("must be an origin, without a path, query or fragment");
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisions() {
        for good in ["2026-10-15", "2024-02-15.pre", "2026-01-15.1"] {
            assert!(is_revision(good), "{good}");
        }
        for bad in [
            "",
            "latest",
            "2026-10-1",
            "2026/10/15",
            "v2026-10-15",
            "2026-10-15.",
            "2026-10-15.p re",
            "2026-10-15.pre.1",
            "2026-10-15\r\nx: y",
        ] {
            assert!(!is_revision(bad), "{bad}");
        }
    }

    #[test]
    fn origins() {
        for (good, canonical) in [
            ("https://a.klaviyo.com", "https://a.klaviyo.com/"),
            ("https://a.klaviyo.com/", "https://a.klaviyo.com/"),
            ("http://127.0.0.1:4010", "http://127.0.0.1:4010/"),
            ("http://[::1]:4010", "http://[::1]:4010/"),
            ("http://localhost:4010", "http://localhost:4010/"),
        ] {
            assert_eq!(origin(good).unwrap().as_str(), canonical);
        }
        for bad in [
            "http://a.klaviyo.com",
            "https://a.klaviyo.com/api",
            "https://a.klaviyo.com?x=1",
            "https://a.klaviyo.com/#x",
            "https://user:pw@a.klaviyo.com",
            "https://user@a.klaviyo.com",
            "http://localhost.evil.com",
            "http://10.0.0.1",
            "ftp://127.0.0.1",
            "a.klaviyo.com",
            "",
        ] {
            assert!(origin(bad).is_err(), "{bad}");
        }
    }
}
