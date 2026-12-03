//! Operations: setters, conversions, `kind` and `reference`, serde round trips and redacted `Debug`.

use std::collections::BTreeSet;

use laravel::time::civil::{Date, date};
use laravel_klaviyo::{
    EmailConsent, Event, ListMembers, Location, Member, Operation, OperationKind, Profile, Queued, SmsConsent,
    Subscription, Unsubscription,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const EMAIL: &str = "Sentinel@Example.com";
const PHONE: &str = "+16505550100";
const TIME: i64 = 1_796_332_326;
const CONSENTED_AT: i64 = 1_796_245_926;
const LATITUDE: f64 = 40.7128;
const LONGITUDE: f64 = -74.006;

fn date_of_birth() -> Date {
    date(1990, 2, 16)
}

/// A location with every field set to a sentinel.
fn location() -> Location {
    let mut location = Location::default();
    location.address1 = Some("Sentineladdress1".into());
    location.address2 = Some("Sentineladdress2".into());
    location.city = Some("Sentinelcity".into());
    location.region = Some("Sentinelregion".into());
    location.zip = Some("Sentinelzip".into());
    location.country = Some("Sentinelcountry".into());
    location.timezone = Some("Sentinel/Timezone".into());
    location.ip = Some("Sentinelip".into());
    location.latitude = Some(LATITUDE);
    location.longitude = Some(LONGITUDE);
    location
}

/// A profile with every field set to a sentinel, without a reference.
fn full_profile() -> Profile {
    let mut profile = Profile::new()
        .id("Sentinelid")
        .email(EMAIL)
        .phone_number(PHONE)
        .external_id("Sentinelexternal")
        .first_name("Sentinelname")
        .last_name("Sentinellast")
        .location(location())
        .property("note", "Sentinelnote");
    profile.organization = Some("Sentinelorganization".into());
    profile.locale = Some("Sentinellocale".into());
    profile.title = Some("Sentineltitle".into());
    profile.image = Some("https://sentinel.example.test/image.png".into());
    profile
}

fn full_event() -> Event {
    Event::new("Sentinelmetric", full_profile())
        .unique_id("Sentinelunique")
        .property("note", "Sentinelnote")
        .value(49.9, "Sentinelcurrency")
        .time(TIME)
        .backfill()
        .reference("Sentinelreference")
}

fn full_subscription() -> Subscription {
    Subscription::new()
        .profile_id("Sentinelid")
        .email(EMAIL, EmailConsent::Marketing)
        .sms(PHONE, SmsConsent::MarketingAndTransactional)
        .list("Sentinellist")
        .historical(CONSENTED_AT)
        .custom_source("Sentinelsource")
        .date_of_birth(date_of_birth())
}

fn full_unsubscription() -> Unsubscription {
    Unsubscription::new()
        .email(EMAIL, EmailConsent::Marketing)
        .sms(PHONE, SmsConsent::Transactional)
}

fn members(member: Member) -> ListMembers {
    ListMembers::new("Sentinellist", member).reference("Sentinelreference")
}

fn every_member() -> Vec<Member> {
    vec![
        Member::ProfileId("Sentinelid".into()),
        Member::Email(EMAIL.into()),
        Member::PhoneNumber(PHONE.into()),
        Member::ExternalId("Sentinelexternal".into()),
    ]
}

/// One of each operation, with every field set.
fn every_operation() -> Vec<Operation> {
    let mut operations = vec![
        Operation::from(full_profile().reference("Sentinelreference")),
        full_event().into(),
        full_subscription().into(),
        full_unsubscription().into(),
    ];
    operations.extend(
        every_member()
            .into_iter()
            .map(|member| Operation::from(members(member))),
    );
    operations
}

fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: &T) {
    let json = serde_json::to_value(value).unwrap();
    let loaded: T = serde_json::from_value(json).unwrap();
    assert_eq!(&loaded, value);
}

fn keys(value: &impl Serialize) -> BTreeSet<String> {
    match serde_json::to_value(value).unwrap() {
        Value::Object(map) => map.keys().cloned().collect(),
        other => panic!("not an object: {other}"),
    }
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Asserts that `text` holds no sentinel of either list and no other value of the caller.
fn assert_no_caller_text(text: &str) {
    let lower = text.to_lowercase();
    for needle in [
        "sentinel",
        "16505550100",
        "example",
        "note",
        "49.9",
        "40.7128",
        "74.006",
        "1990-02-16",
    ] {
        assert!(!lower.contains(needle), "{needle} in {text}");
    }
}

#[test]
fn profile_setters_set_their_fields() {
    let profile = full_profile().reference("Sentinelreference");
    assert_eq!(profile.id.as_deref(), Some("Sentinelid"));
    assert_eq!(profile.email.as_deref(), Some(EMAIL));
    assert_eq!(profile.phone_number.as_deref(), Some(PHONE));
    assert_eq!(profile.external_id.as_deref(), Some("Sentinelexternal"));
    assert_eq!(profile.first_name.as_deref(), Some("Sentinelname"));
    assert_eq!(profile.last_name.as_deref(), Some("Sentinellast"));
    assert_eq!(profile.location, Some(location()));
    assert_eq!(profile.properties.get("note"), Some(&json!("Sentinelnote")));
    assert_eq!(profile.reference.as_deref(), Some("Sentinelreference"));
    assert_eq!(Profile::new(), Profile::default());

    let profile = Profile::new().property("a", 1).property("b", json!({ "c": true }));
    assert_eq!(Value::Object(profile.properties), json!({ "a": 1, "b": { "c": true } }));
}

#[test]
fn event_new_sets_a_unique_id_and_no_time_outside_an_application() {
    let profile = Profile::new().email(EMAIL);
    let first = Event::new("Placed Order", profile.clone());
    let second = Event::new("Placed Order", profile.clone());
    assert_eq!(first.metric, "Placed Order");
    assert_eq!(first.profile, profile);
    assert_eq!(first.unique_id.len(), 36);
    assert_eq!(first.unique_id.as_bytes()[14], b'7', "a UUID v7: {}", first.unique_id);
    assert_ne!(first.unique_id, second.unique_id);
    assert_eq!(first.time, None);
    assert!(first.properties.is_empty());
    assert_eq!(first.value, None);
    assert_eq!(first.value_currency, None);
    assert!(!first.backfill);
    assert_eq!(first.reference, None);
}

#[test]
fn event_setters_set_their_fields() {
    let event = full_event();
    assert_eq!(event.metric, "Sentinelmetric");
    assert_eq!(event.profile, full_profile());
    assert_eq!(event.unique_id, "Sentinelunique");
    assert_eq!(event.properties.get("note"), Some(&json!("Sentinelnote")));
    assert_eq!(event.value, Some(49.9));
    assert_eq!(event.value_currency.as_deref(), Some("Sentinelcurrency"));
    assert_eq!(event.time, Some(TIME));
    assert!(event.backfill);
    assert_eq!(event.reference.as_deref(), Some("Sentinelreference"));
}

#[test]
fn list_member_setters_set_their_fields() {
    let members = ListMembers::new("Y6nRLr", Member::Email(EMAIL.into()));
    assert_eq!(members.list_id, "Y6nRLr");
    assert_eq!(members.member, Member::Email(EMAIL.into()));
    assert_eq!(members.reference, None);
    assert_eq!(members.reference("user-42").reference.as_deref(), Some("user-42"));
}

#[test]
fn subscription_setters_set_their_fields() {
    let subscription = full_subscription();
    assert_eq!(subscription.profile_id.as_deref(), Some("Sentinelid"));
    assert_eq!(subscription.email.as_deref(), Some(EMAIL));
    assert_eq!(subscription.email_consent, Some(EmailConsent::Marketing));
    assert_eq!(subscription.phone_number.as_deref(), Some(PHONE));
    assert_eq!(subscription.sms_consent, Some(SmsConsent::MarketingAndTransactional));
    assert_eq!(subscription.list_id.as_deref(), Some("Sentinellist"));
    assert_eq!(subscription.consented_at, Some(CONSENTED_AT));
    assert_eq!(subscription.custom_source.as_deref(), Some("Sentinelsource"));
    assert_eq!(subscription.age_gated_date_of_birth, Some(date_of_birth()));
    assert_eq!(Subscription::new(), Subscription::default());
}

#[test]
fn email_address_names_the_profile_without_an_email_consent() {
    let subscription = Subscription::new()
        .email_address(EMAIL)
        .sms(PHONE, SmsConsent::Marketing);
    assert_eq!(subscription.email.as_deref(), Some(EMAIL));
    assert_eq!(subscription.email_consent, None);
    assert_eq!(subscription.sms_consent, Some(SmsConsent::Marketing));
}

#[test]
fn a_new_consent_change_names_no_channel() {
    let subscription = Subscription::new();
    assert_eq!(subscription.email_consent, None);
    assert_eq!(subscription.sms_consent, None);
    assert_eq!(subscription.consented_at, None);
    let unsubscription = Unsubscription::new();
    assert_eq!(unsubscription.email_consent, None);
    assert_eq!(unsubscription.sms_consent, None);
}

#[test]
fn unsubscription_setters_set_their_fields() {
    let unsubscription = full_unsubscription();
    assert_eq!(unsubscription.email.as_deref(), Some(EMAIL));
    assert_eq!(unsubscription.email_consent, Some(EmailConsent::Marketing));
    assert_eq!(unsubscription.phone_number.as_deref(), Some(PHONE));
    assert_eq!(unsubscription.sms_consent, Some(SmsConsent::Transactional));
    assert_eq!(Unsubscription::new(), Unsubscription::default());
}

#[test]
fn no_type_has_a_send_time_and_consent_types_have_no_reference() {
    assert_eq!(
        keys(&Profile::new()),
        set(&[
            "id",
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
            "properties",
            "reference",
        ])
    );
    assert_eq!(
        keys(&Event::new("Placed Order", Profile::new())),
        set(&[
            "metric",
            "profile",
            "properties",
            "time",
            "value",
            "value_currency",
            "unique_id",
            "backfill",
            "reference",
        ])
    );
    assert_eq!(
        keys(&ListMembers::new("Y6nRLr", Member::ProfileId("01".into()))),
        set(&["list_id", "member", "reference"])
    );
    assert_eq!(
        keys(&Subscription::new()),
        set(&[
            "profile_id",
            "email",
            "phone_number",
            "email_consent",
            "sms_consent",
            "list_id",
            "consented_at",
            "custom_source",
            "age_gated_date_of_birth",
        ])
    );
    assert_eq!(
        keys(&Unsubscription::new()),
        set(&["email", "phone_number", "email_consent", "sms_consent"])
    );
}

#[test]
fn profiles_events_and_list_members_convert_into_queued_and_on_into_the_same_operation() {
    let profile = full_profile().reference("user-42");
    let event = full_event();
    let members = members(Member::Email(EMAIL.into()));

    assert_eq!(Queued::from(profile.clone()), Queued::Profile(profile.clone()));
    assert_eq!(Queued::from(event.clone()), Queued::Event(event.clone()));
    assert_eq!(Queued::from(members.clone()), Queued::AddToList(members.clone()));

    assert_eq!(
        Operation::from(Queued::from(profile.clone())),
        Operation::from(profile.clone())
    );
    assert_eq!(
        Operation::from(Queued::from(event.clone())),
        Operation::from(event.clone())
    );
    assert_eq!(
        Operation::from(Queued::from(members.clone())),
        Operation::from(members.clone())
    );

    assert_eq!(Operation::from(profile.clone()), Operation::Profile(profile));
    assert_eq!(Operation::from(event.clone()), Operation::Event(event));
    assert_eq!(Operation::from(members.clone()), Operation::AddToList(members));
}

#[test]
fn consent_changes_convert_into_an_operation() {
    assert_eq!(
        Operation::from(full_subscription()),
        Operation::Subscribe(full_subscription())
    );
    assert_eq!(
        Operation::from(full_unsubscription()),
        Operation::Unsubscribe(full_unsubscription())
    );
}

#[test]
fn kind_and_reference_of_every_operation() {
    let cases: Vec<(Operation, OperationKind, Option<&str>)> = vec![
        (
            Profile::new().email(EMAIL).reference("user-42").into(),
            OperationKind::Profile,
            Some("user-42"),
        ),
        (Profile::new().email(EMAIL).into(), OperationKind::Profile, None),
        (
            Event::new("Placed Order", Profile::new().email(EMAIL))
                .reference("order-17")
                .into(),
            OperationKind::Event,
            Some("order-17"),
        ),
        (
            Event::new("Placed Order", Profile::new().email(EMAIL)).into(),
            OperationKind::Event,
            None,
        ),
        (
            ListMembers::new("Y6nRLr", Member::Email(EMAIL.into()))
                .reference("user-43")
                .into(),
            OperationKind::AddToList,
            Some("user-43"),
        ),
        (
            ListMembers::new("Y6nRLr", Member::ProfileId("01".into())).into(),
            OperationKind::AddToList,
            None,
        ),
        (full_subscription().into(), OperationKind::Subscribe, None),
        (full_unsubscription().into(), OperationKind::Unsubscribe, None),
    ];
    for (operation, kind, reference) in cases {
        assert_eq!(operation.kind(), kind);
        assert_eq!(operation.reference(), reference);
    }
}

#[test]
fn every_type_round_trips_through_serde() {
    round_trip(&full_profile().reference("user-42"));
    round_trip(&Profile::new());
    round_trip(&location());
    round_trip(&Location::default());
    round_trip(&full_event());
    round_trip(&Event::new("Placed Order", Profile::new().email(EMAIL)));
    for member in every_member() {
        round_trip(&member);
        round_trip(&members(member));
    }
    round_trip(&full_subscription());
    round_trip(&Subscription::new().email(EMAIL, EmailConsent::Marketing));
    round_trip(&full_unsubscription());
    for consent in [
        SmsConsent::Marketing,
        SmsConsent::Transactional,
        SmsConsent::MarketingAndTransactional,
    ] {
        round_trip(&consent);
        round_trip(&Unsubscription::new().sms(PHONE, consent));
    }
    round_trip(&EmailConsent::Marketing);
    for operation in every_operation() {
        round_trip(&operation);
    }
    round_trip(&Queued::from(full_profile()));
    round_trip(&Queued::from(full_event()));
    round_trip(&Queued::from(members(Member::PhoneNumber(PHONE.into()))));
}

#[test]
fn a_payload_without_its_optional_fields_loads() {
    let profile: Profile = serde_json::from_value(json!({ "email": EMAIL })).unwrap();
    assert_eq!(profile, Profile::new().email(EMAIL));

    let event: Event = serde_json::from_value(json!({
        "metric": "Placed Order",
        "profile": { "email": EMAIL },
        "unique_id": "order-17",
    }))
    .unwrap();
    assert_eq!(
        event,
        Event::new("Placed Order", Profile::new().email(EMAIL)).unique_id("order-17")
    );

    let members: ListMembers =
        serde_json::from_value(json!({ "list_id": "Y6nRLr", "member": { "Email": EMAIL } })).unwrap();
    assert_eq!(members, ListMembers::new("Y6nRLr", Member::Email(EMAIL.into())));

    let subscription: Subscription =
        serde_json::from_value(json!({ "email": EMAIL, "email_consent": "Marketing" })).unwrap();
    assert_eq!(subscription, Subscription::new().email(EMAIL, EmailConsent::Marketing));

    let unsubscription: Unsubscription =
        serde_json::from_value(json!({ "phone_number": PHONE, "sms_consent": "Transactional" })).unwrap();
    assert_eq!(
        unsubscription,
        Unsubscription::new().sms(PHONE, SmsConsent::Transactional)
    );

    let location: Location = serde_json::from_value(json!({ "city": "Paris" })).unwrap();
    assert_eq!(location.city.as_deref(), Some("Paris"));
    assert_eq!(location.latitude, None);
}

#[test]
fn debug_of_every_type_holds_no_text_of_the_caller() {
    let mut texts = vec![
        format!("{:?}", full_profile().reference("Sentinelreference")),
        format!("{:?}", location()),
        format!("{:?}", full_event()),
        format!("{:?}", full_subscription()),
        format!("{:?}", full_unsubscription()),
        format!("{:?}", Queued::from(full_event())),
    ];
    for member in every_member() {
        texts.push(format!("{member:?}"));
        texts.push(format!("{:?}", members(member)));
    }
    texts.extend(every_operation().iter().map(|operation| format!("{operation:?}")));
    texts.extend(every_operation().iter().map(|operation| format!("{operation:#?}")));
    for text in &texts {
        assert_no_caller_text(text);
        assert!(text.contains("[redacted]"), "{text}");
    }
}

#[test]
fn debug_prints_names_times_backfill_and_consent_values() {
    assert_eq!(
        format!("{:?}", full_subscription()),
        "Subscription { profile_id: Some([redacted]), email: Some([redacted]), phone_number: Some([redacted]), \
         email_consent: Some(Marketing), sms_consent: Some(MarketingAndTransactional), list_id: Some([redacted]), \
         consented_at: Some(1796245926), custom_source: Some([redacted]), age_gated_date_of_birth: Some([redacted]) }"
    );
    assert_eq!(
        format!("{:?}", full_unsubscription()),
        "Unsubscription { email: Some([redacted]), phone_number: Some([redacted]), \
         email_consent: Some(Marketing), sms_consent: Some(Transactional) }"
    );
    assert_eq!(
        format!("{:?}", Unsubscription::new()),
        "Unsubscription { email: None, phone_number: None, email_consent: None, sms_consent: None }"
    );
    assert_eq!(
        format!("{:?}", members(Member::Email(EMAIL.into()))),
        "ListMembers { list_id: [redacted], member: Email([redacted]), reference: Some([redacted]) }"
    );
    assert_eq!(
        format!("{:?}", Location::default()),
        "Location { address1: None, address2: None, city: None, region: None, zip: None, country: None, \
         timezone: None, ip: None, latitude: None, longitude: None }"
    );
    assert_eq!(
        format!("{:?}", full_event()),
        "Event { metric: [redacted], profile: Profile { id: Some([redacted]), email: Some([redacted]), \
         phone_number: Some([redacted]), external_id: Some([redacted]), first_name: Some([redacted]), \
         last_name: Some([redacted]), organization: Some([redacted]), locale: Some([redacted]), \
         title: Some([redacted]), image: Some([redacted]), location: Some([redacted]), properties: 1, \
         reference: None }, properties: 1, time: Some(1796332326), value: Some([redacted]), \
         value_currency: Some([redacted]), unique_id: [redacted], backfill: true, reference: Some([redacted]) }"
    );
    assert_eq!(
        format!("{:?}", Operation::from(Profile::new())),
        "Profile(Profile { id: None, email: None, phone_number: None, external_id: None, first_name: None, \
         last_name: None, organization: None, locale: None, title: None, image: None, location: None, \
         properties: 0, reference: None })"
    );
}
