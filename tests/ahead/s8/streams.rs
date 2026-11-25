//! Stream requests (slice S8 of `docs/research/phase-06-plan.md`, gap 04.8 row 13): `stream()` written as a record holding its `retention`,
//! 7 days where unstated, and the `RETENTION` its record gives an app beside `STORE`, `URL`, and `NAME`, written before the slice's code from
//! decisions 102, 333, 470, and 541 of `DESIGN.md` section 16.
//!
//! Interface these tests are written against:
//! - `zirbana_document::Stream { pub retention: zirbana_types::Duration }`, deriving `Debug`, `PartialEq`, and `Eq`, held by
//!   `zirbana_document::Request::Stream(Stream)`, decoded from `{ "stream": { ... } }` alone, its fields denied where unknown and its
//!   `retention` 7 days where unstated, and the bare word `stream` refused at its request's path (decision 541)
//! - `zirbana_catalog::Property::Retention`, displayed `RETENTION`, a property of `interface(Category::Stream)` and of no queue's (decision 333),
//!   which the document's check forms into `ZIRBANA_<KEY>_RETENTION` as it forms every other variable
//!
//! These rows state decision 38 of `docs/BRIEF.md` as it stands, Valkey streams serving `stream()`, and a changed store of the design round on
//! a stream's store replaces the `RETENTION` rows alone, since `retention` is a field of the request whatever trims by it.
//!
//! Paths below read as this file reads them once it sits at `tests/src/streams.rs` with `mod streams;` in `tests/src/lib.rs`, and its goldens at
//! `tests/fixtures/stream-bare/document.json` and `tests/fixtures/stream-full/document.json`.

use core::error::Error;

use jiff::{Span, ToSpan as _};
use nonempty_collections::nebts;
use proptest::prelude::{ProptestConfig, prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{DocumentError, Request, Stream};
use zirbana_types::{Duration, Id, Key, Name, Owner, Refusal, Subject};

use crate::document::{assert_refusals, assert_refused_at, checked, golden};

/// A document whose one app `portfolio` is on a bare node source, with these fields after its source.
fn portfolio(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},{fields}}}]}}"#) }

/// The requests of a document whose one app states these `needs`.
fn stated_requests(needs: &str) -> Result<Vec<Request>, DocumentError> {
    golden(&portfolio(&format!(r#""needs":{needs}"#))).map(|document| document.apps.into_iter().flat_map(|app| app.needs.into_values()).collect())
}

/// A stream request of this retention.
fn stream(retention: Span) -> Result<Request, Refusal> { Ok(Request::Stream(Stream { retention: Duration::try_from(retention)? })) }

/// A key of `portfolio` as a refusal names it.
fn owner(key: &str) -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: Key::try_new(key)? })) }

/// A variable of `portfolio` that these keys of it each yield.
fn shared(variable: &str, keys: [&str; 2]) -> Result<Refusal, Refusal> {
    let [one, two] = keys;
    Ok(Refusal::Duplicate { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable.to_owned() }, by: nebts![owner(one)?, owner(two)?] })
}

// --- [GOLDEN]

/// Decisions 470 and 541: a stream stating no field keeps 7 days, and one stating `retention` keeps it, in jiff's friendly form and in ISO 8601
/// alike, each app's stream its own.
#[rstest]
#[case::bare(include_str!("../fixtures/stream-bare/document.json"), &[("portfolio", "events", 168)])]
#[case::full(include_str!("../fixtures/stream-full/document.json"), &[("portfolio", "events", 72), ("tracker", "clicks", 36)])]
fn stream_golden_decodes_with_its_retention(#[case] text: &str, #[case] want: &[(&str, &str, i64)]) -> Result<(), Box<dyn Error>> {
    let got = golden(text)?.apps.into_iter().flat_map(|app| {
        let name = app.id.name;
        app.needs.into_iter().map(move |(key, request)| (name.clone(), key, request))
    });
    let want = want.iter().map(|(app, key, hours)| Ok((Name::try_new(*app)?, Key::try_new(*key)?, stream(hours.hours())?))).collect::<Result<Vec<_>, Refusal>>()?;
    assert_eq!(got.collect::<Vec<_>>(), want, "{text}");
    Ok(())
}

// --- [ACCEPTED]

/// Decisions 102 and 470: a stream's `retention` is any time above zero holding no month or year, a day counting 24 hours and a week seven
/// days, and its default where unstated is 7 days.
#[rstest]
#[case::unstated(r#"{"stream":{}}"#, 168.hours())]
#[case::days(r#"{"stream":{"retention":"3d"}}"#, 72.hours())]
#[case::one_second(r#"{"stream":{"retention":"1s"}}"#, 1.second())]
#[case::hours_of_no_whole_day(r#"{"stream":{"retention":"36h"}}"#, 36.hours())]
#[case::friendly_of_two_units(r#"{"stream":{"retention":"1d 12h"}}"#, 36.hours())]
#[case::iso_days(r#"{"stream":{"retention":"P3D"}}"#, 72.hours())]
#[case::weeks(r#"{"stream":{"retention":"2w"}}"#, 336.hours())]
#[case::its_default_stated(r#"{"stream":{"retention":"7d"}}"#, 168.hours())]
fn stated_stream_decodes_with_its_retention(#[case] request: &str, #[case] retention: Span) -> Result<(), Box<dyn Error>> {
    assert_eq!(stated_requests(&format!(r#"{{"events":{request}}}"#))?, [stream(retention)?], "request: {request}");
    Ok(())
}

// --- [REFUSED]

/// Decisions 102 and 541: a stream is a record of options alone, so its bare word, a name, a field it does not hold, and a record of another
/// shape are refused at the request, and a retention of no time, below zero, of a month or a year, of no text jiff reads, or of a number at its
/// field, each by its path.
#[rstest]
#[case::bare_word(r#"{"events":"stream"}"#, "apps[0].needs.events")]
#[case::word_capitalized(r#"{"events":{"Stream":{}}}"#, "apps[0].needs.events")]
#[case::as_a_list(r#"{"events":{"stream":["3d"]}}"#, "apps[0].needs.events.stream")]
#[case::of_null(r#"{"events":{"stream":null}}"#, "apps[0].needs.events.stream")]
#[case::of_its_retention_alone(r#"{"events":{"stream":"3d"}}"#, "apps[0].needs.events.stream")]
#[case::with_a_name(r#"{"events":{"stream":{"name":"orders"}}}"#, "apps[0].needs.events.stream.name")]
#[case::with_a_key(r#"{"events":{"stream":{"retention":"3d","key":"order"}}}"#, "apps[0].needs.events.stream.key")]
#[case::retention_of_no_time(r#"{"events":{"stream":{"retention":"0s"}}}"#, "apps[0].needs.events.stream.retention")]
#[case::retention_below_zero(r#"{"events":{"stream":{"retention":"1d ago"}}}"#, "apps[0].needs.events.stream.retention")]
#[case::retention_in_months(r#"{"events":{"stream":{"retention":"1mo"}}}"#, "apps[0].needs.events.stream.retention")]
#[case::retention_in_years(r#"{"events":{"stream":{"retention":"P1Y"}}}"#, "apps[0].needs.events.stream.retention")]
#[case::retention_of_empty_text(r#"{"events":{"stream":{"retention":""}}}"#, "apps[0].needs.events.stream.retention")]
#[case::retention_of_no_time_jiff_reads(r#"{"events":{"stream":{"retention":"soon"}}}"#, "apps[0].needs.events.stream.retention")]
#[case::retention_of_a_number(r#"{"events":{"stream":{"retention":3}}}"#, "apps[0].needs.events.stream.retention")]
fn refused_stream_is_named_by_its_path(#[case] needs: &str, #[case] path: &str) { assert_refused_at(needs, stated_requests, path, "needs"); }

// --- [VARIABLES]

/// Decision 333: a stream gives `STORE`, `URL`, `NAME`, and `RETENTION`, so a setting beside it that yields its `RETENTION` variable is refused
/// by both keys, where a queue gives no `RETENTION` and the same setting beside it is kept.
#[rstest]
#[case::stream_at_its_default(r#"{"events":{"stream":{}}}"#, r#"{"eventsRetention":{"setting":"3d"}}"#, Some(("ZIRBANA_EVENTS_RETENTION", ["events", "eventsRetention"])))]
#[case::stream_with_its_retention(r#"{"events":{"stream":{"retention":"3d"}}}"#, r#"{"eventsRetention":"secret"}"#, Some(("ZIRBANA_EVENTS_RETENTION", ["events", "eventsRetention"])))]
#[case::stream_beside_its_name(r#"{"events":{"stream":{}}}"#, r#"{"eventsName":{"setting":"orders"}}"#, Some(("ZIRBANA_EVENTS_NAME", ["events", "eventsName"])))]
#[case::queue_with_its_retention(r#"{"events":{"queue":{"retention":"3d"}}}"#, r#"{"eventsRetention":{"setting":"3d"}}"#, None)]
#[case::kept_key_value(r#"{"events":"kv"}"#, r#"{"eventsRetention":{"setting":"3d"}}"#, None)]
fn a_streams_retention_is_a_variable_of_its_key(#[case] needs: &str, #[case] settings: &str, #[case] refused: Option<(&str, [&str; 2])>) -> Result<(), Refusal> {
    let text = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    let want = refused.map(|(variable, keys)| shared(variable, keys)).transpose()?;
    assert_refusals(&text, checked, want.as_slice(), "decision [333]: a stream's four properties and a queue's three");
    Ok(())
}

/// Decision 333 with every rule across fields reported together: two settings beside one stream, each yielding one of its variables, are each
/// refused by their own pair of keys in one check.
#[test]
fn every_variable_a_stream_shares_is_refused_together() -> Result<(), Refusal> {
    let text = portfolio(r#""needs":{"events":{"stream":{"retention":"3d"}}},"settings":{"eventsRetention":{"setting":"3d"},"eventsUrl":{"setting":"<url>"}}"#);
    let want = [shared("ZIRBANA_EVENTS_RETENTION", ["events", "eventsRetention"])?, shared("ZIRBANA_EVENTS_URL", ["events", "eventsUrl"])?];
    assert_refusals(&text, checked, &want, "two variables of one stream, in any order");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decisions 102 and 470 as a relation: a retention of `d` days, from 1 to 3650 by one, decodes to the retention of `24·d` hours in jiff's
    /// friendly form and to that of `d` days in ISO 8601.
    #[test]
    fn a_retention_of_days_is_its_count_of_24_hours(days in 1..=3650_i64) {
        let decoded = |retention: String| stated_requests(&format!(r#"{{"events":{{"stream":{{"retention":"{retention}"}}}}}}"#));
        let want = vec![stream((24 * days).hours())?];
        prop_assert_eq!(decoded(format!("{days}d"))?, want.clone(), "{} days", days);
        prop_assert_eq!(decoded(format!("{}h", 24 * days))?, want.clone(), "{} hours", 24 * days);
        prop_assert_eq!(decoded(format!("P{days}D"))?, want, "P{}D", days);
    }
}
