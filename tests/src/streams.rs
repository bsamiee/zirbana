use core::error::Error;

use jiff::{Span, ToSpan as _};
use nonempty_collections::nebts;
use proptest::prelude::{ProptestConfig, prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_document::{DocumentError, Request, Stream};
use zirbana_types::{Duration, Id, Key, Name, Owner, Refusal, Subject};

use crate::document::{assert_refusals, assert_refused_at, checked, golden};

fn portfolio(fields: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},{fields}}}]}}"#) }

fn stated_requests(needs: &str) -> Result<Vec<Request>, DocumentError> {
    golden(&portfolio(&format!(r#""needs":{needs}"#))).map(|document| document.apps.into_iter().flat_map(|app| app.needs.into_values()).collect())
}

fn stream(retention: Span) -> Result<Request, Refusal> { Ok(Request::Stream(Stream { retention: Duration::try_from(retention)? })) }

fn shared(variable: &str, keys: [&str; 2]) -> Result<Refusal, Refusal> {
    let owner = |key: &str| -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: Key::try_new(key)? })) };
    let [one, two] = keys;
    Ok(Refusal::Duplicate { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable.to_owned() }, by: nebts![owner(one)?, owner(two)?] })
}

// --- [GOLDEN]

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

#[rstest]
#[case::stream_at_its_default(r#"{"events":{"stream":{}}}"#, r#"{"eventsRetention":{"setting":"3d"}}"#, Some(("ZIRBANA_EVENTS_RETENTION", ["events", "eventsRetention"])))]
#[case::stream_with_its_retention(r#"{"events":{"stream":{"retention":"3d"}}}"#, r#"{"eventsRetention":"secret"}"#, Some(("ZIRBANA_EVENTS_RETENTION", ["events", "eventsRetention"])))]
#[case::stream_beside_its_name(r#"{"events":{"stream":{}}}"#, r#"{"eventsName":{"setting":"orders"}}"#, Some(("ZIRBANA_EVENTS_NAME", ["events", "eventsName"])))]
#[case::queue_with_its_retention(r#"{"events":{"queue":{"retention":"3d"}}}"#, r#"{"eventsRetention":{"setting":"3d"}}"#, None)]
#[case::kept_key_value(r#"{"events":"kv"}"#, r#"{"eventsRetention":{"setting":"3d"}}"#, None)]
fn a_streams_retention_is_a_variable_of_its_key(#[case] needs: &str, #[case] settings: &str, #[case] refused: Option<(&str, [&str; 2])>) -> Result<(), Refusal> {
    let text = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    let want = refused.map(|(variable, keys)| shared(variable, keys)).transpose()?;
    assert_refusals(&text, checked, want.as_slice(), "decisions [333] and [564]: a stream's `RETENTION`, which no queue gives");
    Ok(())
}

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

    #[test]
    fn a_retention_of_days_is_its_count_of_24_hours(days in 1..=3650_i64) {
        let decoded = |retention: String| stated_requests(&format!(r#"{{"events":{{"stream":{{"retention":"{retention}"}}}}}}"#));
        let want = || stream((24 * days).hours()).map(|request| vec![request]);
        prop_assert_eq!(decoded(format!("{days}d"))?, want()?, "{} days", days);
        prop_assert_eq!(decoded(format!("{}h", 24 * days))?, want()?, "{} hours", 24 * days);
        prop_assert_eq!(decoded(format!("P{days}D"))?, want()?, "P{}D", days);
    }
}
