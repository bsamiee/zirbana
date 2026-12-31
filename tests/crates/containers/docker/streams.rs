use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, error::Error, num::NonZero, ops::Range, time::Duration};
use std::{collections::HashMap, io, sync::Arc};

use axum::body::Body;
use axum::http::{Uri, header::CONTENT_TYPE};
use axum::{Json, Router, routing::get};
use futures::{Stream, StreamExt, TryStreamExt, stream};
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::{task::yield_now, time::timeout};
use zirbana_docker::containers::events::Action;
use zirbana_docker::containers::logs::Selection;
use zirbana_docker::containers::{Exit, ExitCause};
use zirbana_docker::output;
use zirbana_docker::{DockerError, Namespace, Project};

use crate::transport::daemon;

// --- [VALUES] --------------------------------------------------------------------------

const ENDING: Duration = Duration::from_secs(20);
const SECOND: i64 = 1_766_991_600;
const AHEAD: i64 = 2_000_000_000;

const RECORDS: [(i64, i32, u8, &[u8]); 8] = [
    (0, 100, 1, b"ready\n"),
    (0, 500, 1, b"first half, "),
    (0, 600, 2, b"a warning \xff\n"),
    (0, 500, 1, b"second half\n"),
    (0, 600, 1, b"at the time of the warning\n"),
    (0, 700, 1, b"later\n"),
    (1, 0, 2, b"\n"),
    (1, 0, 1, b"without an end"),
];

const LINES: [(output::Stream, &[u8]); 7] = [
    (output::Stream::Stdout, b"ready\n"),
    (output::Stream::Stderr, b"a warning \xff\n"),
    (output::Stream::Stdout, b"first half, second half\n"),
    (output::Stream::Stdout, b"at the time of the warning\n"),
    (output::Stream::Stdout, b"later\n"),
    (output::Stream::Stderr, b"\n"),
    (output::Stream::Stdout, b"without an end"),
];

// --- [FIXTURES] ------------------------------------------------------------------------

fn query(uri: &Uri) -> HashMap<String, String> { url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).into_owned().collect() }

fn nanoseconds(text: &str) -> i64 {
    let (seconds, fraction) = text.split_once('.').unwrap_or((text, "0"));
    seconds.parse::<i64>().unwrap_or_default() * 1_000_000_000 + format!("{fraction:0<9}").parse::<i64>().unwrap_or_default()
}

fn cut<T: Into<Vec<u8>>>(sent: impl IntoIterator<Item = T>, connection: usize, at: usize) -> Body {
    let parts = sent.into_iter().map(|part| Ok(part.into())).collect::<Vec<io::Result<Vec<u8>>>>();
    let kept = if connection == 0 { at } else { parts.len() };
    let broken_once_sent = stream::iter((connection == 0).then(yield_now)).then(async |sent| {
        sent.await;
        Err(io::Error::from(io::ErrorKind::ConnectionReset))
    });
    Body::from_stream(stream::iter(parts.into_iter().take(kept)).chain(broken_once_sent))
}

async fn collected<T>(items: impl Stream<Item = Result<T, DockerError>>) -> Result<Vec<T>, Box<dyn Error>> { Ok(timeout(ENDING, items.try_collect()).await??) }

const fn moment(second: i64, millisecond: i32) -> Timestamp { Timestamp::constant(SECOND + second, millisecond * 1_000_000) }

fn printing(content_type: &'static str, sent: Vec<(i64, Vec<u8>)>, at: usize) -> Router {
    let connections = Arc::new(AtomicUsize::new(0));
    let logs = async move |uri: Uri| {
        let asked = query(&uri);
        let number = |key: &str| asked.get(key).and_then(|value| value.parse::<i64>().ok());
        let (since, until) = (number("since").unwrap_or_default(), number("until").filter(|&until| until > 0).unwrap_or(i64::MAX));
        let kept = sent.iter().skip_while(|(second, _)| *second < since).take_while(|(second, _)| *second <= until).map(|(_, record)| record.clone()).collect::<Vec<_>>();
        let first = number("tail").and_then(|lines| usize::try_from(lines).ok()).map_or(0, |lines| kept.len().saturating_sub(lines));
        ([(CONTENT_TYPE, content_type)], cut(kept.into_iter().skip(first), connections.fetch_add(1, Ordering::Relaxed), at))
    };
    let ended = json!({ "Id": "web", "State": { "Status": "exited", "Running": false, "ExitCode": 0 } });
    Router::new().route("/{version}/containers/web/logs", get(logs)).route("/{version}/containers/web/json", get(async move || Json(ended)))
}

fn happened(action: &str, at: i64, attributes: &Value) -> Value {
    let named = [json!({ "name": "web", "image": "shop" }), attributes.clone()].into_iter().filter_map(|part| part.as_object().cloned()).flatten().collect::<Value>();
    json!({ "Type": "container", "Action": action, "Actor": { "ID": "f00d", "Attributes": named }, "timeNano": at })
}

fn feed(events: Vec<Value>, at: usize, restarted: bool) -> Router {
    let connections = Arc::new(AtomicUsize::new(0));
    let answer = async move |uri: Uri| {
        let asked = query(&uri);
        let since = asked.get("since").map_or(0, |since| nanoseconds(since));
        let until = asked.get("until").map_or(i64::MAX, |until| nanoseconds(until));
        let is_history = asked.contains_key("until");
        let time = |event: &Value| event.get("timeNano").and_then(Value::as_i64).unwrap_or_default();
        let connection = if is_history { usize::MAX } else { connections.fetch_add(1, Ordering::Relaxed) };
        let kept = if restarted && (is_history || connection > 0) { Vec::new() } else { events.clone() };
        let first = kept.iter().rposition(|event| time(event) < since).map_or(0, |last| last + 1);
        cut(kept.into_iter().skip(first).filter(|event| time(event) <= until).map(|event| format!("{event}\n")), connection, at)
    };
    let clock = async || Json(json!({ "SystemTime": Timestamp::constant(AHEAD + 60, 0).to_string() }));
    Router::new().route("/{version}/events", get(answer)).route("/{version}/info", get(clock))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::whole(Selection { follow: true, .. }, 0..7)]
#[case::since_a_part_of_a_second(Selection { since: Some(moment(0, 700)), follow: true, .. }, 4..7)]
#[case::until_a_part_of_a_second(Selection { until: Some(moment(0, 700)), follow: true, .. }, 0..5)]
#[case::last_lines(Selection { tail: Some(3), .. }, 4..7)]
#[tokio::test]
async fn logs_cut_after_any_record_go_on_behind_it(#[case] selection: Selection, #[case] expected: Range<usize>) -> Result<(), Box<dyn Error>> {
    let sent = RECORDS.map(|(second, millisecond, stream, bytes)| {
        let record = [format!("{:.9} ", moment(second, millisecond)).as_bytes(), bytes].concat();
        (SECOND + second, [&[stream, 0, 0, 0], u32::try_from(record.len()).unwrap_or_default().to_be_bytes().as_slice(), &record].concat())
    });
    for at in 0..=RECORDS.len() {
        let served = daemon(printing("application/vnd.docker.multiplexed-stream", sent.to_vec(), at))?;
        let lines = collected(served.docker.logs("web", selection)).await?;
        let lines = lines.iter().map(|line| (line.stream, line.bytes.as_slice())).collect::<Vec<_>>();
        assert_eq!(lines, LINES.get(expected.clone()).unwrap_or_default(), "{selection:?}, cut after {at} records");
    }
    Ok(())
}

#[tokio::test]
async fn a_long_line_of_a_terminal_keeps_none_of_the_times_docker_writes_into_it() -> Result<(), Box<dyn Error>> {
    let (long, next) = (moment(0, 5), moment(0, 6));
    let sent = vec![(SECOND, format!("{long:.9} first half, {long:.9} second half\r\n").into_bytes()), (SECOND, format!("{next:.9} at {next}\r\n").into_bytes())];
    let served = daemon(printing("application/vnd.docker.raw-stream", sent, 1))?;
    let lines = collected(served.docker.logs("web", Selection { .. })).await?;
    let lines = lines.into_iter().map(|line| (line.at, output::text(&line.bytes))).collect::<Vec<_>>();
    assert_eq!(lines, [(long, "first half, second half".to_owned()), (next, format!("at {next}"))]);
    Ok(())
}

#[tokio::test]
async fn events_cut_after_any_of_them_go_on_without_a_repetition() -> Result<(), Box<dyn Error>> {
    let start = AHEAD * 1_000_000_000;
    let events = vec![
        happened("create", start + 5, &json!({ "team": "maps" })),
        happened("start", start + 4, &json!({})),
        happened("oom", start + 9, &json!({})),
        happened("die", start + 9, &json!({ "exitCode": "137", "execDuration": "0", "restarting": "true" })),
        happened("start", start + 2_000_000_000, &json!({})),
        happened("health_status: healthy", start + 2_000_000_001, &json!({})),
        happened("kill", start + 2_000_000_002, &json!({ "signal": "15" })),
        happened("die", start + 2_000_000_003, &json!({ "exitCode": "3" })),
    ];
    let killed = Exit { status: 137, cause: Some(ExitCause::OutOfMemory) };
    let expected = [Action::Created, Action::Started, Action::OutOfMemory, Action::Exited { exit: killed, restarts: true }, Action::Started, Action::Healthy, Action::Signalled, Action::Exited {
        exit: Exit { status: 3, cause: None },
        restarts: false,
    }];
    let project = Project::new(Namespace::new("streams"), "shop");
    for at in 1..=events.len() {
        let served = daemon(feed(events.clone(), at, false))?;
        let followed = served.docker.project(&project, NonZero::<usize>::MIN).events(Timestamp::from_second(AHEAD)?).take(expected.len());
        let followed = collected(followed).await?;
        assert_eq!(followed.iter().map(|event| event.action.clone()).collect::<Vec<_>>(), expected, "cut after {at} events");
        assert_matches!(followed.first(), Some(first) if first.name == "web" && first.labels == HashMap::from([("team".to_owned(), "maps".to_owned())]));
    }
    Ok(())
}

#[tokio::test]
async fn events_a_restarted_engine_no_longer_has_are_reported_as_lost() -> Result<(), Box<dyn Error>> {
    let start = AHEAD * 1_000_000_000;
    let served = daemon(feed(vec![happened("create", start + 1, &json!({})), happened("start", start + 2, &json!({}))], 1, true))?;
    let project = Project::new(Namespace::new("streams"), "shop");
    let followed = timeout(ENDING, served.docker.project(&project, NonZero::<usize>::MIN).events(Timestamp::from_second(AHEAD)?).collect::<Vec<_>>()).await?;
    assert_matches!(followed.as_slice(), [Ok(created), Err(DockerError::EventsLost { since })] if created.action == Action::Created && created.at == *since);
    Ok(())
}
