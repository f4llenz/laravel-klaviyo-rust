//! The live service on the framework's HTTP fake: requests, every outcome, error texts, the fake.
mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};

use common::{Capture, assert_no_sentinel, create};
use laravel::http::client;
use laravel::testing::prelude::*;
use laravel_klaviyo::{
    EmailConsent, Error, Event, InvalidOperation, Klaviyo, ListMembers, Member, Operation, OperationKind, Profile,
    Receipt, SmsConsent, Subscription, TransportError, Unsubscription,
};
use serde_json::Value;

const API: &str = "https://a.klaviyo.com/api";

fn disabled() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(laravel_klaviyo::KlaviyoServiceProvider);
        })
        .create()
}

fn turned_off() -> Application {
    common::configure().with_envs([("KLAVIYO_ENABLED", "false")]).create()
}

fn event() -> Event {
    Event::new(
        "Placed Order",
        Profile::new()
            .email("Sentinel@Example.com")
            .phone_number("+16505550100")
            .first_name("Sentinelname")
            .property("note", "Sentinelnote"),
    )
}

fn has_headers(request: &client::Request) -> bool {
    request.header("authorization") == Some("Klaviyo-API-Key pk_sentinel-key")
        && request.header("revision") == Some("2026-10-15")
        && request.header("accept") == Some("application/vnd.api+json")
        && request.header("content-type") == Some("application/vnd.api+json")
}

fn invalid(error: Error) -> InvalidOperation {
    match error {
        Error::Invalid(reason) => reason,
        other => panic!("{other:?}"),
    }
}

/// The text of the panic `run` raises.
fn panic_text(run: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(run)).expect_err("a panic");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}

#[laravel::test(app = create)]
async fn send_now_sends_each_operation_with_its_method_url_and_headers(app: Application) {
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/profile-import",
            json!({ "data": { "type": "profile", "id": "01ID" } }),
        )
        .with("a.klaviyo.com/api/lists/*", 204)
        .with("a.klaviyo.com/*", 202)
        .prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let operations: [(Operation, &[&str]); 5] = [
        (Profile::new().email("ann@example.test").into(), &["profile-import"]),
        (
            Event::new("Placed Order", Profile::new().email("ann@example.test")).into(),
            &["events"],
        ),
        (
            ListMembers::new("Y6nRLr", Member::Email("ann@example.test".into())).into(),
            &["profile-import", "lists/Y6nRLr/relationships/profiles"],
        ),
        (
            Subscription::new()
                .email("ann@example.test", EmailConsent::Marketing)
                .into(),
            &["profile-subscription-bulk-create-jobs"],
        ),
        (
            Unsubscription::new()
                .email("ann@example.test", EmailConsent::Marketing)
                .into(),
            &["profile-subscription-bulk-delete-jobs"],
        ),
    ];
    for (operation, paths) in operations {
        let before = http.sent().len();
        klaviyo.send_now(operation).await.unwrap();
        let sent = http.sent();
        let urls: Vec<String> = paths.iter().map(|path| format!("{API}/{path}")).collect();
        assert_eq!(
            sent[before..]
                .iter()
                .map(|request| request.url().to_owned())
                .collect::<Vec<_>>(),
            urls
        );
        for request in &sent[before..] {
            assert!(request.method() == "POST" && has_headers(request), "{}", request.url());
        }
    }
}

#[laravel::test(app = create)]
async fn a_list_id_is_letters_digits_underscores_and_hyphens(app: Application) {
    let http = client::fake().with("a.klaviyo.com/*", 204).prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let longest = "Y6nR_-".repeat(10) + "Lr00";
    klaviyo
        .send_now(ListMembers::new(longest.clone(), Member::ProfileId("01ID".into())))
        .await
        .unwrap();
    http.assert_sent(|request| request.url() == format!("{API}/lists/{longest}/relationships/profiles"));
    let too_long = longest + "x";
    for list in [".", "..", "", " ", "../accounts?x=1#y", "a b", "Liste\u{e9}", &too_long] {
        let error = klaviyo
            .send_now(ListMembers::new(list, Member::ProfileId("01ID".into())))
            .await
            .unwrap_err();
        assert_eq!(invalid(error), InvalidOperation::ListId, "{list:?}");
        let error = klaviyo
            .send_now(
                Subscription::new()
                    .email("a@example.test", EmailConsent::Marketing)
                    .list(list),
            )
            .await
            .unwrap_err();
        assert_eq!(invalid(error), InvalidOperation::ListId, "{list:?}");
    }
    http.assert_sent_count(1);
}

#[laravel::test(app = create)]
async fn a_list_id_holding_an_address_is_refused_with_no_request_and_no_log_line(app: Application) {
    let capture = Capture::install();
    let http = client::fake()
        .with("a.klaviyo.com/api/lists/*", 404)
        .prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let member = ListMembers::new("list-sentinel@example.test", Member::ProfileId("01ID".into()));
    let result = klaviyo.send_now(member).await;
    let logged = capture.text();
    assert!(!logged.contains("list-sentinel"), "{logged}");
    http.assert_nothing_sent();
    assert_eq!(invalid(result.unwrap_err()), InvalidOperation::ListId);
}

#[laravel::test(app = create)]
async fn no_consent_without_its_value_and_its_identifier(app: Application) {
    app.freeze_time();
    let http = client::fake().prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let now = laravel::now().timestamp().as_second();
    let refused = async |operation: Operation| invalid(klaviyo.send_now(operation).await.unwrap_err());

    assert_eq!(refused(Subscription::new().into()).await, InvalidOperation::NoConsent);
    assert_eq!(
        refused(Subscription::new().email_address("a@example.test").into()).await,
        InvalidOperation::NoConsent
    );
    let mut number_only = Subscription::new();
    number_only.phone_number = Some("+15005550006".into());
    assert_eq!(refused(number_only.into()).await, InvalidOperation::NoConsent);
    let mut sms_only = Subscription::new();
    sms_only.sms_consent = Some(SmsConsent::Marketing);
    assert_eq!(
        refused(sms_only.into()).await,
        InvalidOperation::ConsentWithoutIdentifier
    );
    let mut email_only = Subscription::new();
    email_only.email_consent = Some(EmailConsent::Marketing);
    assert_eq!(
        refused(email_only.into()).await,
        InvalidOperation::ConsentWithoutIdentifier
    );
    assert_eq!(refused(Unsubscription::new().into()).await, InvalidOperation::NoConsent);
    let mut revoked = Unsubscription::new();
    revoked.sms_consent = Some(SmsConsent::Transactional);
    assert_eq!(
        refused(revoked.into()).await,
        InvalidOperation::ConsentWithoutIdentifier
    );
    let loaded: Subscription = serde_json::from_value(json!({ "sms_consent": "Marketing" })).unwrap();
    assert_eq!(refused(loaded.into()).await, InvalidOperation::ConsentWithoutIdentifier);

    // A time Klaviyo cannot take is refused by the setter, by assignment and from a stored value,
    // so `historical_import` is never sent without `consented_at`.
    for at in [i64::MIN, 0, 631_151_999, now, i64::MAX] {
        let built = Subscription::new()
            .email("a@example.test", EmailConsent::Marketing)
            .historical(at);
        let mut assigned = Subscription::new().email("a@example.test", EmailConsent::Marketing);
        assigned.consented_at = Some(at);
        let stored: Subscription = serde_json::from_value(
            json!({ "email": "a@example.test", "email_consent": "Marketing", "consented_at": at }),
        )
        .unwrap();
        for subscription in [built, assigned, stored] {
            assert_eq!(
                refused(subscription.into()).await,
                InvalidOperation::ConsentTimeOutOfRange,
                "{at}"
            );
        }
    }
    for phone in ["16505550100", "+1 650 555 0100", "+0123", ""] {
        assert_eq!(
            refused(Subscription::new().sms(phone, SmsConsent::Marketing).into()).await,
            InvalidOperation::PhoneNotE164
        );
        assert_eq!(
            refused(Unsubscription::new().sms(phone, SmsConsent::Marketing).into()).await,
            InvalidOperation::PhoneNotE164
        );
        assert_eq!(
            refused(Profile::new().phone_number(phone).email("a@example.test").into()).await,
            InvalidOperation::PhoneNotE164
        );
        assert_eq!(
            refused(ListMembers::new("L", Member::PhoneNumber(phone.into())).into()).await,
            InvalidOperation::PhoneNotE164
        );
    }
    http.assert_nothing_sent();
}

#[laravel::test(app = create)]
async fn an_import_answer_with_or_without_a_profile_id(app: Application) {
    let klaviyo = app.resolve::<Klaviyo>().await;
    for status in [200, 201] {
        let http = client::fake()
            .with(
                "a.klaviyo.com/api/profile-import",
                client::response()
                    .status(status)
                    .json(json!({ "data": { "type": "profile", "id": "01GDDKASAP8TKDDA2GRZDSVP4H" } })),
            )
            .with("a.klaviyo.com/api/lists/*", 204)
            .prevent_stray_requests();
        let receipt = klaviyo
            .send_now(Profile::new().email("ann@example.test"))
            .await
            .unwrap();
        assert_eq!(receipt.profile_id.as_deref(), Some("01GDDKASAP8TKDDA2GRZDSVP4H"));
        let receipt = klaviyo
            .send_now(ListMembers::new("Y6nRLr", Member::Email("ann@example.test".into())))
            .await
            .unwrap();
        assert_eq!(receipt.profile_id.as_deref(), Some("01GDDKASAP8TKDDA2GRZDSVP4H"));
        http.assert_sent_count(3);
    }
    let unreadable = [
        (200, client::response().status(200)),
        (200, client::response().status(200).body("not json")),
        (
            201,
            client::response()
                .status(201)
                .json(json!({ "data": { "type": "profile" } })),
        ),
        (
            200,
            client::response()
                .status(200)
                .json(json!({ "data": { "type": "profile", "id": " " } })),
        ),
        (
            200,
            client::response()
                .status(200)
                .json(json!({ "data": { "type": "profile", "id": 17 } })),
        ),
    ];
    for (status, answer) in unreadable {
        let http = client::fake()
            .with("a.klaviyo.com/api/profile-import", answer)
            .with("a.klaviyo.com/api/lists/*", 204)
            .prevent_stray_requests();
        // A profile import needs no ID: success without one.
        let receipt = klaviyo
            .send_now(Profile::new().email("ann@example.test"))
            .await
            .unwrap();
        assert_eq!(receipt, Receipt::default());
        // A list member does: no list request, and the attempt may be repeated.
        let error = klaviyo
            .send_now(ListMembers::new("Y6nRLr", Member::Email("ann@example.test".into())))
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::Unconfirmed { status: seen } if seen == status),
            "{error:?}"
        );
        assert!(error.is_transient());
        http.assert_sent_count(2);
        http.assert_not_sent(|request| request.url().contains("/lists/"));
    }
}

#[laravel::test(app = create)]
async fn accepted_answers_and_the_ignored_phone_number(app: Application) {
    let klaviyo = app.resolve::<Klaviyo>().await;
    for status in [202, 204] {
        let http = client::fake().with("a.klaviyo.com/*", status).prevent_stray_requests();
        assert_eq!(klaviyo.send_now(event()).await.unwrap(), Receipt::default());
        let receipt = klaviyo
            .send_now(ListMembers::new("Y6nRLr", Member::ProfileId("01ID".into())))
            .await
            .unwrap();
        assert_eq!(receipt.profile_id.as_deref(), Some("01ID"));
        klaviyo
            .send_now(Subscription::new().email("ann@example.test", EmailConsent::Marketing))
            .await
            .unwrap();
        http.assert_sent_count(3);
    }
    let _http = client::fake()
        .with(
            "a.klaviyo.com/*",
            client::response()
                .status(202)
                .header("x-klaviyo-partial-failure", "phone_number"),
        )
        .prevent_stray_requests();
    // A subscription with an SMS consent: Klaviyo recorded the rest and not the SMS consent.
    for subscription in [
        Subscription::new().sms("+16505550100", SmsConsent::Marketing),
        Subscription::new()
            .email("ann@example.test", EmailConsent::Marketing)
            .sms("+16505550100", SmsConsent::Transactional),
    ] {
        let error = klaviyo.send_now(subscription).await.unwrap_err();
        assert!(
            matches!(error, Error::PhoneIgnored) && !error.is_transient(),
            "{error:?}"
        );
    }
    // A revocation of an SMS consent: the number was ignored, so the consent was not revoked.
    let error = klaviyo
        .send_now(Unsubscription::new().sms("+16505550100", SmsConsent::Marketing))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PhoneIgnored), "{error:?}");
    // Without an SMS consent the header changes nothing.
    klaviyo
        .send_now(
            Subscription::new()
                .email("ann@example.test", EmailConsent::Marketing)
                .email_address("ann@example.test"),
        )
        .await
        .unwrap();
    klaviyo
        .send_now(Profile::new().phone_number("+16505550100"))
        .await
        .unwrap();
}

#[laravel::test(app = create)]
async fn every_error_outcome_and_its_class(app: Application) {
    let klaviyo = app.resolve::<Klaviyo>().await;
    let errors = json!({ "errors": [{
        "id": "67ed6dbf", "code": "invalid", "title": "sentinel-klaviyo-text",
        "detail": "sentinel-klaviyo-text: Sentinel@Example.com +16505550100",
        "source": { "pointer": "/data/attributes/profile/data/attributes/phone_number" } }] });
    for (status, transient) in [
        (400, false),
        (401, false),
        (403, false),
        (404, false),
        (408, true),
        (409, false),
        (410, false),
        (500, true),
        (503, true),
    ] {
        let _http = client::fake()
            .with(
                "a.klaviyo.com/*",
                client::response().status(status).json(errors.clone()),
            )
            .prevent_stray_requests();
        let error = klaviyo.send_now(event()).await.unwrap_err();
        assert!(
            matches!(&error, Error::Api(api) if api.status == status && api.errors[0].detail.contains("sentinel-klaviyo-text")),
            "{error:?}"
        );
        assert_eq!(error.is_transient(), transient, "{error:?}");
        assert_eq!(
            error.to_string(),
            format!(
                "Klaviyo rejected the request: HTTP {status} [invalid at /data/attributes/profile/data/attributes/phone_number]"
            )
        );
    }
    for (status, transient) in [
        (302, false),
        (400, false),
        (500, true),
        (502, true),
        (503, true),
        (504, true),
    ] {
        let _http = client::fake().with("a.klaviyo.com/*", status).prevent_stray_requests();
        let error = klaviyo.send_now(event()).await.unwrap_err();
        assert!(
            matches!(error, Error::Http { status: seen } if seen == status),
            "{error:?}"
        );
        assert_eq!(error.is_transient(), transient, "{error:?}");
        assert_eq!(error.to_string(), format!("Klaviyo answered with HTTP {status}"));
    }
    // An empty `errors` array is no error document.
    let _http = client::fake()
        .with(
            "a.klaviyo.com/*",
            client::response().status(400).json(json!({ "errors": [] })),
        )
        .prevent_stray_requests();
    assert!(matches!(
        klaviyo.send_now(event()).await,
        Err(Error::Http { status: 400 })
    ));

    for (header, retry_after, text) in [
        (
            Some("12"),
            Some(12),
            "Klaviyo's rate limit was reached (retry after 12 seconds)",
        ),
        (Some("soon"), None, "Klaviyo's rate limit was reached"),
        (None, None, "Klaviyo's rate limit was reached"),
    ] {
        let mut answer = client::response().status(429).json(errors.clone());
        if let Some(header) = header {
            answer = answer.header("retry-after", header);
        }
        let _http = client::fake().with("a.klaviyo.com/*", answer).prevent_stray_requests();
        let error = klaviyo.send_now(event()).await.unwrap_err();
        assert!(
            matches!(error, Error::RateLimited { retry_after: seen } if seen == retry_after),
            "{error:?}"
        );
        assert!(error.is_transient());
        assert_eq!(error.to_string(), text);
    }

    let _http = client::fake()
        .with("a.klaviyo.com/*", client::failed_connection())
        .prevent_stray_requests();
    let error = klaviyo.send_now(event()).await.unwrap_err();
    assert!(
        matches!(error, Error::Transport(TransportError::Connect)) && error.is_transient(),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "the request to Klaviyo failed: could not connect");

    // A stray request under a fake: the framework's text names the URL; the package's does not.
    let _http = client::fake().prevent_stray_requests();
    let error = klaviyo.send_now(event()).await.unwrap_err();
    assert!(
        matches!(error, Error::Transport(TransportError::Other)) && !error.is_transient(),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "the request to Klaviyo failed: the request could not be sent"
    );
}

#[laravel::test(app = create)]
async fn a_list_request_that_fails_after_the_import_returns_its_error(app: Application) {
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/profile-import",
            json!({ "data": { "type": "profile", "id": "01ID" } }),
        )
        .with("a.klaviyo.com/api/lists/*", 404)
        .prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let error = klaviyo
        .send_now(ListMembers::new("Y6nRLr", Member::ExternalId("user-42".into())))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Http { status: 404 }), "{error:?}");
    http.assert_sent_count(2);
    http.assert_sent(|request| {
        request.url() == format!("{API}/profile-import")
            && request.json::<Value>().unwrap()
                == json!({ "data": { "type": "profile", "attributes": { "external_id": "user-42" } } })
    });
}

/// The text of the error a 400 with these entries gives.
async fn text_of(klaviyo: &Klaviyo, entries: Value) -> (String, Error) {
    let _http = client::fake()
        .with(
            "a.klaviyo.com/*",
            client::response().status(400).json(json!({ "errors": entries })),
        )
        .prevent_stray_requests();
    let error = klaviyo.send_now(event()).await.unwrap_err();
    let Error::Api(api) = &error else { panic!("{error:?}") };
    assert_eq!(format!("{api}"), format!("{api:?}"));
    (api.to_string(), error)
}

#[laravel::test(app = create)]
async fn an_api_error_prints_known_codes_and_pointers_only(app: Application) {
    let klaviyo = app.resolve::<Klaviyo>().await;
    for code in [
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
    ] {
        let (text, error) = text_of(&klaviyo, json!([{ "code": code, "detail": "sentinel-klaviyo-text" }])).await;
        assert_eq!(text, format!("HTTP 400 [{code}]"));
        let Error::Api(api) = error else { unreachable!() };
        assert_eq!(format!("{:?}", api.errors[0]), code);
    }
    let cases = [
        (
            json!([{ "code": "invalid", "source": { "pointer": "/data/attributes/email" } },
                   { "code": "not_found" }]),
            "HTTP 400 [invalid at /data/attributes/email] [not_found]",
        ),
        (json!([{ "code": "Sentinel@Example.com" }]), "HTTP 400 [other]"),
        (json!([{ "code": "16505550100" }]), "HTTP 400 [other]"),
        (json!([{ "code": "pk_sentinel-key" }]), "HTTP 400 [other]"),
        (json!([{}]), "HTTP 400 [other]"),
        (
            json!([{ "code": "invalid", "source": { "pointer": "/data/attributes/properties/Sentinelnote" } }]),
            "HTTP 400 [invalid at other]",
        ),
        (
            json!([{ "code": "invalid", "source": { "pointer": "/data/attributes/properties/email" } }]),
            "HTTP 400 [invalid at /data/attributes/properties/email]",
        ),
        (
            json!([{ "code": "invalid", "source": { "pointer": "/data/attributes/profiles/data/1650/attributes" } }]),
            "HTTP 400 [invalid at other]",
        ),
        (
            json!([{ "code": "invalid", "source": { "pointer": "/errors/0/Sentinel@Example.com" } }]),
            "HTTP 400 [invalid at other]",
        ),
        (
            json!([{ "code": "invalid", "source": { "pointer": "/datasentinel" } }]),
            "HTTP 400 [invalid at other]",
        ),
        (
            json!([{ "code": "invalid", "source": { "pointer": "/data/" } }]),
            "HTTP 400 [invalid at other]",
        ),
        (
            json!([{ "code": "invalid", "source": { "pointer": "/data" } }]),
            "HTTP 400 [invalid at /data]",
        ),
        (
            json!([{ "code": "invalid", "source": {
                "pointer": "/data/attributes/profiles/data/0/attributes/subscriptions/sms/marketing/consent" } }]),
            "HTTP 400 [invalid at /data/attributes/profiles/data/0/attributes/subscriptions/sms/marketing/consent]",
        ),
    ];
    for (entries, expected) in cases {
        let (text, error) = text_of(&klaviyo, entries).await;
        assert_eq!(text, expected);
        assert_eq!(error.to_string(), format!("Klaviyo rejected the request: {expected}"));
        assert_eq!(
            format!("{error:?}"),
            format!("Error(Klaviyo rejected the request: {expected})")
        );
    }

    // The raw values stay readable on the fields, and only there.
    let conflict = json!([{ "code": "duplicate_profile", "title": "sentinel-klaviyo-text",
        "detail": "sentinel-klaviyo-text", "source": { "pointer": "/data", "parameter": "sentinel-klaviyo-text" },
        "meta": { "duplicate_profile_id": "01DUPLICATE" } }]);
    let _http = client::fake()
        .with(
            "a.klaviyo.com/*",
            client::response().status(409).json(json!({ "errors": conflict })),
        )
        .prevent_stray_requests();
    let error = klaviyo
        .send_now(
            Profile::new()
                .email("Sentinel@Example.com")
                .phone_number("+16505550100"),
        )
        .await
        .unwrap_err();
    let Error::Api(api) = &error else { panic!("{error:?}") };
    let item = &api.errors[0];
    assert_eq!(item.code, "duplicate_profile");
    assert_eq!(item.title, "sentinel-klaviyo-text");
    assert_eq!(item.detail, "sentinel-klaviyo-text");
    assert_eq!(item.pointer.as_deref(), Some("/data"));
    assert_eq!(item.parameter.as_deref(), Some("sentinel-klaviyo-text"));
    assert_eq!(item.duplicate_profile_id.as_deref(), Some("01DUPLICATE"));
    assert!(!error.is_transient());
    assert_eq!(
        error.to_string(),
        "Klaviyo rejected the request: HTTP 409 [duplicate_profile at /data]"
    );
    assert_no_sentinel(&format!("{error} {error:?} {api:?} {item:?}"));
}

#[test]
fn debug_of_every_error_is_its_display_text() {
    let errors = [
        Error::Invalid(InvalidOperation::PhoneNotE164),
        Error::Disabled,
        Error::Http { status: 503 },
        Error::RateLimited { retry_after: Some(37) },
        Error::RateLimited { retry_after: None },
        Error::Transport(TransportError::Connect),
        Error::Transport(TransportError::Timeout),
        Error::Transport(TransportError::Other),
        Error::Unconfirmed { status: 201 },
        Error::PhoneIgnored,
        Error::Superseded,
        Error::Queue {
            error: laravel::abort_with(500, "Sentinel@Example.com could not be pushed"),
        },
        Error::Queue {
            error: laravel::Error::from(Error::Http { status: 400 }),
        },
    ];
    let texts = [
        "the operation is invalid: the phone number is not in E.164 form",
        "Klaviyo is disabled or has no private API key",
        "Klaviyo answered with HTTP 503",
        "Klaviyo's rate limit was reached (retry after 37 seconds)",
        "Klaviyo's rate limit was reached",
        "the request to Klaviyo failed: could not connect",
        "the request to Klaviyo failed: timed out",
        "the request to Klaviyo failed: the request could not be sent",
        "Klaviyo answered HTTP 201 without a readable profile ID",
        "Klaviyo accepted the request and ignored the phone number",
        "a newer change for the same profile was already sent",
        "the operation could not be queued",
        "the operation failed on the sync connection: Klaviyo answered with HTTP 400",
    ];
    for (error, text) in errors.iter().zip(texts) {
        assert_eq!(error.to_string(), text);
        assert_eq!(format!("{error:?}"), format!("Error({text})"));
        assert_eq!(format!("{error:#?}"), format!("Error({text})"));
    }
    // The framework error inside `Queue` keeps its text for the caller who reads it.
    let Error::Queue { error } = &errors[11] else {
        unreachable!()
    };
    assert!(format!("{error:?}").contains("Sentinel@Example.com"));
    let Error::Queue { error } = &errors[12] else {
        unreachable!()
    };
    assert!(matches!(
        error.downcast_ref::<Error>(),
        Some(Error::Http { status: 400 })
    ));
    assert!(!errors[9].is_transient() && !errors[10].is_transient() && !errors[11].is_transient());
}

#[laravel::test(app = create)]
async fn no_error_and_no_log_line_holds_the_key_customer_data_or_klaviyo_text(app: Application) {
    let capture = Capture::install();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let errors = json!({ "errors": [{ "code": "invalid", "title": "sentinel-klaviyo-text Sentinel@Example.com",
        "detail": "sentinel-klaviyo-text +16505550100 pk_sentinel-key",
        "source": { "pointer": "/data/attributes/properties/Sentinelnote", "parameter": "Sentinelname" } }] });
    let mut texts = Vec::new();
    let answers = [
        client::response().status(400).json(errors.clone()),
        client::response().status(503).json(errors.clone()),
        client::response().status(429).json(errors.clone()),
        client::response()
            .status(502)
            .body("sentinel-klaviyo-text Sentinel@Example.com"),
        client::response().status(200).body("sentinel-klaviyo-text"),
    ];
    for answer in answers {
        let _http = client::fake()
            .with("a.klaviyo.com/api/lists/*", answer)
            .with(
                "a.klaviyo.com/api/profile-import",
                json!({ "data": { "type": "profile", "id": "01ID" } }),
            )
            .with("a.klaviyo.com/*", 202)
            .prevent_stray_requests();
        // The list ID is this test's own, so the framework's line for this request is its own.
        let result = klaviyo
            .send_now(ListMembers::new(
                "LeakCheck",
                Member::Email("Sentinel@Example.com".into()),
            ))
            .await;
        texts.push(format!("{result:?}"));
        if let Err(error) = &result {
            texts.push(error.to_string());
        }
        let error = klaviyo.send_now(event()).await.err();
        texts.push(format!("{error:?}"));
    }
    for result in [
        klaviyo
            .send_now(Profile::new().email("Sentinel@Example.com").phone_number("650"))
            .await,
        klaviyo
            .send_now(Subscription::new().email(" ", EmailConsent::Marketing))
            .await,
    ] {
        texts.push(format!("{result:?}"));
    }
    let _http = client::fake()
        .with("a.klaviyo.com/*", client::failed_connection())
        .prevent_stray_requests();
    texts.push(format!("{:?}", klaviyo.send_now(event()).await));
    let _http = client::fake().prevent_stray_requests();
    texts.push(format!("{:?}", klaviyo.send_now(event()).await));

    let logged = capture.text();
    assert!(
        logged.contains("a.klaviyo.com/api/lists/LeakCheck/relationships/profiles"),
        "{logged}"
    );
    for text in texts.iter().chain([&logged]) {
        assert_no_sentinel(text);
    }
}

#[laravel::test(app = create)]
async fn consent_changes_are_one_request_each_in_any_order(app: Application) {
    let http = client::fake().with("a.klaviyo.com/*", 202).prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let grant = || Subscription::new().email("ann@example.test", EmailConsent::Marketing);
    let revoke = || Unsubscription::new().email("ann@example.test", EmailConsent::Marketing);
    let order: [Operation; 6] = [
        grant().into(),
        grant().into(),
        revoke().into(),
        revoke().into(),
        grant().into(),
        revoke().into(),
    ];
    for operation in order {
        klaviyo.send_now(operation).await.unwrap();
    }
    let paths: Vec<String> = http.sent().iter().map(|request| request.url().to_owned()).collect();
    let create = format!("{API}/profile-subscription-bulk-create-jobs");
    let delete = format!("{API}/profile-subscription-bulk-delete-jobs");
    assert_eq!(
        paths,
        [&create, &create, &delete, &delete, &create, &delete].map(String::clone)
    );
}

#[laravel::test(app = disabled)]
async fn disabled_sends_nothing_and_still_validates(app: Application) {
    let http = client::fake().prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;
    klaviyo.send(Profile::new().email("a@example.test")).await.unwrap();
    klaviyo.send(event()).await.unwrap();
    klaviyo
        .send(ListMembers::new("L", Member::Email("a@example.test".into())))
        .await
        .unwrap();
    assert!(matches!(
        klaviyo.send_now(Profile::new().email("a@example.test")).await,
        Err(Error::Disabled)
    ));
    assert!(matches!(
        klaviyo
            .send_now(Subscription::new().email("a@example.test", EmailConsent::Marketing))
            .await,
        Err(Error::Disabled)
    ));
    assert!(matches!(
        klaviyo.send(Profile::new()).await,
        Err(Error::Invalid(InvalidOperation::NoIdentifier))
    ));
    assert!(matches!(
        klaviyo.send_now(Subscription::new()).await,
        Err(Error::Invalid(InvalidOperation::NoConsent))
    ));
    assert!(!Error::Disabled.is_transient());
    http.assert_nothing_sent();
}

#[laravel::test(app = turned_off)]
async fn turned_off_with_a_key_sends_nothing(app: Application) {
    let http = client::fake().prevent_stray_requests();
    let queue = laravel::queue::fake();
    let klaviyo = app.resolve::<Klaviyo>().await;
    klaviyo.send(Profile::new().email("a@example.test")).await.unwrap();
    assert!(matches!(klaviyo.send_now(event()).await, Err(Error::Disabled)));
    http.assert_nothing_sent();
    queue.assert_nothing_pushed();
}

#[laravel::test(app = create)]
async fn the_fake_records_what_the_live_service_takes(app: Application) {
    app.freeze_time();
    let now = laravel::now().timestamp().as_second();
    let live = app.resolve::<Klaviyo>().await;
    let klaviyo = app.swap(Klaviyo::fake());
    let http = client::fake().prevent_stray_requests();
    let queue = laravel::queue::fake();

    klaviyo
        .send(Profile::new().email("a@example.test").property("plan", "gold"))
        .await
        .unwrap();
    klaviyo
        .send(Event::new("Placed Order", Profile::new().email("a@example.test")))
        .await
        .unwrap();
    klaviyo
        .send(ListMembers::new("L", Member::Email("a@example.test".into())))
        .await
        .unwrap();
    let receipts = [
        klaviyo.send_now(Profile::new().email("a@example.test")).await.unwrap(),
        klaviyo
            .send_now(Event::new("Viewed", Profile::new().email("a@example.test")).time(now - 5))
            .await
            .unwrap(),
        klaviyo
            .send_now(ListMembers::new("L", Member::ProfileId("01ID".into())))
            .await
            .unwrap(),
        klaviyo
            .send_now(Subscription::new().email("a@example.test", EmailConsent::Marketing))
            .await
            .unwrap(),
        klaviyo
            .send_now(Unsubscription::new().sms("+16505550100", SmsConsent::Marketing))
            .await
            .unwrap(),
    ];
    assert!(receipts.iter().all(|receipt| *receipt == Receipt::default()));
    let kinds: Vec<OperationKind> = klaviyo.sent().iter().map(Operation::kind).collect();
    assert_eq!(
        kinds,
        [
            OperationKind::Profile,
            OperationKind::Event,
            OperationKind::AddToList,
            OperationKind::Profile,
            OperationKind::Event,
            OperationKind::AddToList,
            OperationKind::Subscribe,
            OperationKind::Unsubscribe,
        ]
    );
    // An event's time is the time of the call, unless it was set.
    klaviyo.assert_sent(|operation| matches!(operation, Operation::Event(event) if event.metric == "Placed Order" && event.time == Some(now)));
    klaviyo.assert_sent(|operation| matches!(operation, Operation::Event(event) if event.metric == "Viewed" && event.time == Some(now - 5)));
    klaviyo.assert_sent(
        |operation| matches!(operation, Operation::Profile(profile) if profile.properties["plan"] == "gold"),
    );
    klaviyo.assert_not_sent(|operation| operation.kind() == OperationKind::Event && operation.reference().is_some());
    klaviyo.assert_sent_count(8);

    // An invalid operation records nothing and returns what the live service returns.
    let cases: [(Operation, InvalidOperation); 3] = [
        (Profile::new().first_name("Ann").into(), InvalidOperation::NoIdentifier),
        (Subscription::new().into(), InvalidOperation::NoConsent),
        (
            Event::new("X", Profile::new().email("a@example.test")).time(0).into(),
            InvalidOperation::TimeOutOfRange,
        ),
    ];
    for (operation, reason) in cases {
        let faked = klaviyo.send_now(operation.clone()).await.unwrap_err();
        let real = live.send_now(operation).await.unwrap_err();
        assert_eq!(invalid(faked), reason);
        assert_eq!(invalid(real), reason);
    }
    assert_eq!(
        invalid(klaviyo.send(Profile::new()).await.unwrap_err()),
        invalid(live.send(Profile::new()).await.unwrap_err())
    );
    klaviyo.assert_sent_count(8);
    http.assert_nothing_sent();
    queue.assert_nothing_pushed();
}

#[laravel::test(app = create)]
async fn the_fake_assertions_fail_without_printing_the_operations(app: Application) {
    let klaviyo = app.swap(Klaviyo::fake());
    klaviyo.assert_nothing_sent();
    klaviyo.assert_sent_count(0);
    klaviyo.assert_not_sent(|_| true);
    klaviyo.send(event().reference("Sentinelreference")).await.unwrap();
    klaviyo
        .send_now(Subscription::new().email("Sentinel@Example.com", EmailConsent::Marketing))
        .await
        .unwrap();
    let texts = [
        panic_text(|| klaviyo.assert_sent(|operation| operation.kind() == OperationKind::Profile)),
        panic_text(|| klaviyo.assert_not_sent(|operation| operation.kind() == OperationKind::Event)),
        panic_text(|| klaviyo.assert_sent_count(3)),
        panic_text(|| klaviyo.assert_nothing_sent()),
    ];
    for text in &texts {
        assert!(text.contains("2 were sent: [Event, Subscribe]"), "{text}");
        assert_no_sentinel(text);
        assert!(
            !text.to_lowercase().contains("sentinelreference") && !text.contains("Placed"),
            "{text}"
        );
    }
}

#[laravel::test(app = create)]
async fn sent_needs_the_fake(app: Application) {
    let klaviyo = app.resolve::<Klaviyo>().await;
    assert_eq!(
        panic_text(|| drop(klaviyo.sent())),
        "Klaviyo::sent needs Klaviyo::fake()"
    );
}

/// The README's testing example: what the application does with a receipt and with an error is
/// tested on the live service with the framework's HTTP fake.
#[laravel::test(app = create)]
async fn a_list_member_against_the_http_fake(app: Application) {
    let http = client::fake()
        .with(
            "a.klaviyo.com/api/profile-import",
            json!({ "data": { "type": "profile", "id": "01GDDKASAP8TKDDA2GRZDSVP4H" } }),
        )
        .with(
            "a.klaviyo.com/api/lists/Y6nRLr/relationships/profiles",
            client::sequence()
                .push(client::response().status(429).header("retry-after", "20"))
                .push(204),
        )
        .prevent_stray_requests();
    let klaviyo = app.resolve::<Klaviyo>().await;
    let members = || ListMembers::new("Y6nRLr", Member::Email("ann@example.test".into()));

    let error = klaviyo.send_now(members()).await.unwrap_err();
    assert!(
        matches!(error, Error::RateLimited { retry_after: Some(20) }),
        "{error:?}"
    );
    http.assert_sent(|request| {
        request.url() == format!("{API}/profile-import")
            && request.json::<Value>().unwrap()
                == json!({ "data": { "type": "profile", "attributes": { "email": "ann@example.test" } } })
    });
    http.assert_sent(|request| {
        request.url() == format!("{API}/lists/Y6nRLr/relationships/profiles")
            && request.json::<Value>().unwrap()
                == json!({ "data": [{ "type": "profile", "id": "01GDDKASAP8TKDDA2GRZDSVP4H" }] })
    });
    http.assert_sent_count(2);

    let receipt = klaviyo.send_now(members()).await.unwrap();
    assert_eq!(receipt.profile_id.as_deref(), Some("01GDDKASAP8TKDDA2GRZDSVP4H"));
    http.assert_sent_count(4);
}
