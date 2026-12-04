//! The service: the requests of one operation, and the fake.
use std::sync::{Mutex, MutexGuard, PoisonError};

use laravel::http::client::reqwest::{Method, Url};
use laravel::http::client::{Client, Error as HttpError, reqwest};
use laravel::prelude::*;
use laravel::queue::{Job, PendingDispatch};
use serde_json::Value;

use crate::config::KlaviyoConfig;
use crate::error::{ApiError, ApiErrorItem, Error, TransportError};
use crate::guard;
use crate::job::{Deliver, Stored, SyncProfile};
use crate::operation::{IMPORT, LIST, Member, Operation, Queued};

/// Sends operations to Klaviyo. Take it as `Inject<Klaviyo>`.
///
/// The service provider builds the live service from the settings. Tests swap in
/// [`Klaviyo::fake`].
#[derive(Debug)]
pub struct Klaviyo {
    inner: Inner,
}

#[derive(Debug)]
enum Inner {
    Live(Box<Live>),
    Fake(Mutex<Vec<Operation>>),
}

#[derive(Debug)]
struct Live {
    config: KlaviyoConfig,
    origin: Url,
    client: Client,
}

/// What Klaviyo answered to an accepted operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Receipt {
    /// The profile ID, after a profile import or a list add. Never blank.
    pub profile_id: Option<String>,
}

/// Why `deliver` made no accepted request.
pub(crate) enum Failure {
    /// The endpoint answered with an error. A 429 holds only this endpoint.
    Failed {
        /// The rate-limit name of the endpoint.
        endpoint: &'static str,
        /// What it answered.
        error: Error,
    },
    /// The list endpoint is held: the list request was not made.
    Held {
        /// The milliseconds the hold has left.
        wait_ms: i64,
    },
}

/// A response with a 2xx status, reduced to what the package reads.
struct Answer {
    status: u16,
    phone_ignored: bool,
    body: Option<Value>,
}

impl Answer {
    /// `data.id` of an import, when it is a string that is not blank.
    fn profile_id(&self) -> Option<String> {
        self.body
            .as_ref()
            .and_then(|body| body.pointer("/data/id"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
    }
}

impl Klaviyo {
    /// The live service, from settings that pass the checks.
    pub(crate) fn new(config: KlaviyoConfig) -> laravel::Result<Self> {
        let origin = config.check().map_err(|message| laravel::abort_with(500, message))?;
        // No redirect is followed, so the key and the customer data go nowhere else, and the jobs
        // are the only place that retries. Plain `http` (allowed on loopback only) skips the
        // environment's proxy, which would see the key and the body in plaintext.
        let plaintext = origin.scheme() == "http";
        let client = Client::new().configure_transport(move |transport| {
            let transport = transport
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never());
            if plaintext { transport.no_proxy() } else { transport }
        });
        Ok(Self {
            inner: Inner::Live(Box::new(Live { config, origin, client })),
        })
    }

    /// Validates the operation and queues it: a profile, an event or a list member.
    ///
    /// A consent change cannot be queued, so `send` does not take a `Subscription` or an
    /// `Unsubscription`. Send it with [`Klaviyo::send_now`], from a job of the application's own
    /// that loads the person's current consent when it runs:
    ///
    /// ```compile_fail,E0277
    /// # async fn example(klaviyo: &laravel_klaviyo::Klaviyo) {
    /// use laravel_klaviyo::{EmailConsent, Subscription};
    ///
    /// let _ = klaviyo.send(Subscription::new().email("ann@example.test", EmailConsent::Marketing)).await;
    /// # }
    /// ```
    ///
    /// When the package is disabled, `send` validates and then does nothing.
    ///
    /// # Errors
    ///
    /// `Invalid` before anything is queued, and `Queue` when the dispatch fails or, on the `sync`
    /// connection, when the job fails.
    pub async fn send(&self, operation: impl Into<Queued>) -> Result<(), Error> {
        let mut operation = operation.into();
        let now = laravel::now().timestamp().as_second();
        operation.stamp(now);
        operation.validate(now).map_err(Error::Invalid)?;
        let live = match &self.inner {
            Inner::Fake(sent) => {
                lock(sent).push(operation.into());
                return Ok(());
            }
            Inner::Live(live) => live,
        };
        let config = &live.config;
        if !config.is_enabled() {
            let kind = Operation::from(operation).kind();
            tracing::debug!(?kind, "klaviyo: disabled, the operation is not queued");
            return Ok(());
        }
        let stored = Stored {
            operation,
            sent_at: guard::send_time(),
            id: laravel::str::uuid7().to_string(),
        };
        dispatch(stored, config.queue_connection.as_deref(), config.queue.as_deref())
            .await
            .map_err(|error| Error::Queue { error })
    }

    /// Validates the operation and sends it in this call. It takes every operation, a consent
    /// change included.
    ///
    /// ```no_run
    /// # async fn example(klaviyo: &laravel_klaviyo::Klaviyo) -> Result<(), laravel_klaviyo::Error> {
    /// use laravel_klaviyo::{EmailConsent, Subscription};
    ///
    /// klaviyo
    ///     .send_now(Subscription::new().email("ann@example.test", EmailConsent::Marketing))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// After Klaviyo accepts a profile import, a queued import of the same profile from before this
    /// call is not sent after it.
    ///
    /// # Errors
    ///
    /// `Invalid` before any request, `Disabled`, and what Klaviyo answered: `Api`, `Http`,
    /// `RateLimited`, `Transport`, `Unconfirmed` and `PhoneIgnored`.
    pub async fn send_now(&self, operation: impl Into<Operation>) -> Result<Receipt, Error> {
        let mut operation = operation.into();
        let now = laravel::now().timestamp().as_second();
        operation.stamp(now);
        operation.validate(now).map_err(Error::Invalid)?;
        let live = match &self.inner {
            Inner::Fake(sent) => {
                lock(sent).push(operation);
                return Ok(Receipt::default());
            }
            Inner::Live(live) => live,
        };
        if !live.config.is_enabled() {
            return Err(Error::Disabled);
        }
        // The time of this call: a queued import that `send` took before it is older.
        let stamp =
            matches!(operation, Operation::Profile(_)).then(|| (guard::send_time(), laravel::str::uuid7().to_string()));
        let receipt = match self.deliver(&operation, false).await {
            Ok(receipt) => receipt,
            Err(Failure::Failed { error, .. }) => return Err(error),
            // Not reached: without the gate no hold is read.
            Err(Failure::Held { wait_ms }) => {
                return Err(Error::RateLimited {
                    retry_after: u64::try_from(wait_ms.saturating_add(999) / 1000).ok(),
                });
            }
        };
        if let Some(stamp) = stamp {
            guard::write_stamp(&import_guards(&operation, &receipt), &stamp).await;
        }
        Ok(receipt)
    }

    /// The requests of one operation: one, or for a list member named by an identifier, an import
    /// of that identifier alone and then the list request with the profile ID it answered with.
    /// `gated` is the queued path: it reads the list endpoint's hold again before the list request,
    /// because another worker can publish one while the import runs.
    pub(crate) async fn deliver(&self, operation: &Operation, gated: bool) -> Result<Receipt, Failure> {
        let at = |endpoint| move |error| Failure::Failed { endpoint, error };
        if let Operation::AddToList(members) = operation {
            let profile_id = match (&members.member, members.import()) {
                (Member::ProfileId(id), _) => id.clone(),
                (_, import) => {
                    let answer = self
                        .exchange(Method::POST, &["profile-import"], import.as_ref())
                        .await
                        .map_err(at(IMPORT))?;
                    let id = answer
                        .profile_id()
                        .ok_or(Error::Unconfirmed { status: answer.status })
                        .map_err(at(IMPORT))?;
                    if gated && let Some(wait_ms) = guard::wait_ms(&[LIST]).await {
                        return Err(Failure::Held { wait_ms });
                    }
                    id
                }
            };
            let (segments, body) = members.request(&profile_id);
            self.exchange(Method::POST, &segments, Some(&body))
                .await
                .map_err(at(LIST))?;
            return Ok(Receipt {
                profile_id: Some(profile_id),
            });
        }
        let Some((segment, body)) = operation.request() else {
            return Ok(Receipt::default());
        };
        let endpoint = operation.endpoints()[0];
        let answer = self
            .exchange(Method::POST, &[segment], Some(&body))
            .await
            .map_err(at(endpoint))?;
        if answer.phone_ignored && operation.wants_sms() {
            return Err(at(endpoint)(Error::PhoneIgnored));
        }
        Ok(match operation {
            Operation::Profile(_) => Receipt {
                profile_id: answer.profile_id(),
            },
            _ => Receipt::default(),
        })
    }

    /// The account ID of the key, from `GET /api/accounts`. Only a 200 counts: it is the one success
    /// status the spec gives for this request. An ID that is missing or blank is `None`.
    pub(crate) async fn account(&self) -> Result<Option<String>, Error> {
        let answer = self.exchange(Method::GET, &["accounts"], None).await?;
        Ok(answer
            .body
            .as_ref()
            .and_then(|body| body.pointer("/data/0/id"))
            .and_then(Value::as_str)
            .filter(|id| answer.status == 200 && !id.trim().is_empty())
            .map(str::to_owned))
    }

    /// Whether the live service sends requests. The fake counts as enabled.
    pub(crate) fn is_enabled(&self) -> bool {
        match &self.inner {
            Inner::Live(live) => live.config.is_enabled(),
            Inner::Fake(_) => true,
        }
    }

    /// One request: the origin, `api`, then `segments`, each encoded as one path segment. One
    /// deadline of 10 seconds covers the whole exchange.
    async fn exchange(&self, method: Method, segments: &[&str], body: Option<&Value>) -> Result<Answer, Error> {
        let Inner::Live(live) = &self.inner else {
            return Err(Error::Disabled);
        };
        let Live { config, origin, client } = live.as_ref();
        let Some(key) = config.private_api_key.as_deref().filter(|_| config.is_enabled()) else {
            return Err(Error::Disabled);
        };
        let mut url = origin.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().push("api").extend(segments);
        }
        let mut request = client
            .request(method, url)
            .header("authorization", format!("Klaviyo-API-Key {key}"))
            .header("revision", &config.revision)
            .accept("application/vnd.api+json")
            .timeout(10.seconds());
        if let Some(body) = body {
            request = request.body(body.to_string(), "application/vnd.api+json");
        }

        let mut head = None;
        let exchange = laravel::task::timeout(10.seconds(), async {
            let streamed = request.stream().await?;
            let retry_after = streamed
                .header("retry-after")
                .and_then(|value| value.trim().parse::<u64>().ok());
            let phone_ignored = streamed
                .header("x-klaviyo-partial-failure")
                .is_some_and(|value| value.contains("phone_number"));
            head = Some((streamed.status().as_u16(), retry_after, phone_ignored));
            streamed.into_response().await
        })
        .await;

        let Some((status, retry_after, phone_ignored)) = head else {
            return Err(Error::Transport(match exchange {
                Err(_) => TransportError::Timeout,
                Ok(Err(HttpError::Connection(connection))) if connection.is_timeout() => TransportError::Timeout,
                Ok(Err(HttpError::Connection(_))) => TransportError::Connect,
                Ok(_) => TransportError::Other,
            }));
        };
        let body = match exchange {
            Ok(Ok(response)) => response.json::<Value>().ok(),
            _ => None,
        };
        if (200..300).contains(&status) {
            return Ok(Answer {
                status,
                phone_ignored,
                body,
            });
        }
        if status == 429 {
            return Err(Error::RateLimited { retry_after });
        }
        match body.as_ref().and_then(|body| body["errors"].as_array()) {
            Some(errors) if !errors.is_empty() => Err(Error::Api(ApiError {
                status,
                errors: errors.iter().map(item).collect(),
            })),
            _ => Err(Error::Http { status }),
        }
    }

    /// A service that records operations and sends nothing. Use with `app.swap(Klaviyo::fake())`.
    ///
    /// It takes what the live service takes and runs the same checks: an invalid operation is
    /// recorded nowhere and returns `Error::Invalid`. `send_now` returns an empty receipt. To test
    /// what the application does with a receipt or an error, use the live service with
    /// `laravel::http::client::fake()`.
    #[must_use]
    pub fn fake() -> Self {
        Self {
            inner: Inner::Fake(Mutex::new(Vec::new())),
        }
    }

    /// The operations the fake recorded from `send` and `send_now`, in order.
    ///
    /// # Panics
    ///
    /// On the live service.
    #[must_use]
    #[track_caller]
    pub fn sent(&self) -> Vec<Operation> {
        match &self.inner {
            Inner::Fake(sent) => lock(sent).clone(),
            Inner::Live(_) => panic!("Klaviyo::sent needs Klaviyo::fake()"),
        }
    }

    /// Asserts that at least one recorded operation matches `predicate`.
    ///
    /// # Panics
    ///
    /// When none does, and on the live service.
    #[track_caller]
    pub fn assert_sent(&self, predicate: impl Fn(&Operation) -> bool) {
        let sent = self.sent();
        assert!(
            sent.iter().any(predicate),
            "no operation that was sent matches the predicate; {}",
            summary(&sent)
        );
    }

    /// Asserts that no recorded operation matches `predicate`.
    ///
    /// # Panics
    ///
    /// When one does, and on the live service.
    #[track_caller]
    pub fn assert_not_sent(&self, predicate: impl Fn(&Operation) -> bool) {
        let sent = self.sent();
        assert!(
            !sent.iter().any(predicate),
            "an operation that was sent matches the predicate; {}",
            summary(&sent)
        );
    }

    /// Asserts that `count` operations were recorded.
    ///
    /// # Panics
    ///
    /// When another number was, and on the live service.
    #[track_caller]
    pub fn assert_sent_count(&self, count: usize) {
        let sent = self.sent();
        assert!(sent.len() == count, "expected {count} operations; {}", summary(&sent));
    }

    /// Asserts that no operation was recorded.
    ///
    /// # Panics
    ///
    /// When one was, and on the live service.
    #[track_caller]
    pub fn assert_nothing_sent(&self) {
        let sent = self.sent();
        assert!(sent.is_empty(), "expected no operation; {}", summary(&sent));
    }
}

fn lock(sent: &Mutex<Vec<Operation>>) -> MutexGuard<'_, Vec<Operation>> {
    sent.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The number of recorded operations and their kinds, never their fields.
fn summary(sent: &[Operation]) -> String {
    let kinds: Vec<_> = sent.iter().map(Operation::kind).collect();
    format!("{} were sent: {kinds:?}", kinds.len())
}

/// One entry of a JSON:API `errors` array.
fn item(error: &Value) -> ApiErrorItem {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    ApiErrorItem {
        code: text(&error["code"]).unwrap_or_default(),
        title: text(&error["title"]).unwrap_or_default(),
        detail: text(&error["detail"]).unwrap_or_default(),
        pointer: text(&error["source"]["pointer"]),
        parameter: text(&error["source"]["parameter"]),
        duplicate_profile_id: text(&error["meta"]["duplicate_profile_id"]),
    }
}

/// The guards of an accepted profile import: its identifiers, and the ID Klaviyo answered with.
/// Every other operation has none.
pub(crate) fn import_guards(operation: &Operation, receipt: &Receipt) -> Vec<String> {
    let mut guards = operation.guards();
    if let (Operation::Profile(_), Some(id)) = (operation, &receipt.profile_id) {
        let returned = format!("profile|id:{id}");
        if !guards.contains(&returned) {
            guards.push(returned);
        }
    }
    guards
}

/// Whether the connection's driver refuses a delayed push to the queue, so the debounced job, which
/// is pushed with a delay, cannot go there: SQS takes no delay on a FIFO queue. The name is the one
/// the driver builds: a queue URL as it is, any other queue with the connection's suffix, which the
/// driver puts before a `.fifo` ending.
fn refuses_delay(connection: Option<&str>, queue: Option<&str>) -> bool {
    use laravel::config::queue::ConnectionConfig;
    let config = laravel::config();
    let sqs = match config
        .queue
        .connections
        .get(connection.unwrap_or(&config.queue.default))
    {
        Some(ConnectionConfig::Sqs(sqs)) => sqs,
        Some(ConnectionConfig::Cloud(cloud)) => &cloud.connection,
        _ => return false,
    };
    let queue = queue.unwrap_or(&sqs.queue);
    let is_url = queue.starts_with("https://") || queue.starts_with("http://");
    queue.ends_with(".fifo") || (!is_url && sqs.suffix.ends_with(".fifo"))
}

/// Queues one operation: a profile on the debounced job where the queue can delay a push, every
/// other operation on the plain one.
async fn dispatch(stored: Stored, connection: Option<&str>, queue: Option<&str>) -> laravel::Result<()> {
    match stored.operation {
        Queued::Profile(_) if !refuses_delay(connection, queue) => {
            push(SyncProfile { stored }.dispatch(), connection, queue).await
        }
        _ => push(Deliver { stored }.dispatch(), connection, queue).await,
    }
}

/// Pushes the job on the connection and the queue the settings name.
async fn push<J: Job>(
    mut pending: PendingDispatch<J>,
    connection: Option<&str>,
    queue: Option<&str>,
) -> laravel::Result<()> {
    if let Some(connection) = connection {
        pending = pending.on_connection(connection);
    }
    if let Some(queue) = queue {
        pending = pending.on_queue(queue);
    }
    pending.await.map(|_| ())
}
