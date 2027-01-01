use core::sync::atomic::{AtomicI64, Ordering};
use core::{assert_matches, error::Error, ops::Range, time::Duration};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, nonpoison::Mutex};

use axum::body::Body;
use axum::extract::Query;
use axum::http::header::CONTENT_TYPE;
use axum::{Json, Router, routing::get};
use bollard::models::{ContainerSummary, EventActor, EventMessage};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::chain;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::json;
use tokio::{task::yield_now, time::timeout};
use zirbana_docker::containers::events::{Action, ContainerEvent, Followed};
use zirbana_docker::containers::logs::{Line, Selection};
use zirbana_docker::containers::{Exit, ExitCause};
use zirbana_docker::{Docker, DockerError, Host, Namespace, Project};
use zirbana_terminal::console::OutputStream;

use crate::client::daemon;

// --- [VALUES] --------------------------------------------------------------------------

const ENDING: Duration = Duration::from_secs(20);

const KILLED: Exit = Exit { status: 137, cause: Some(ExitCause::OutOfMemory) };

static EVENTS: [(i32, &str, &[(&str, &str)], Option<Action>); 19] = [
    (0, "start", &[], None),
    (1, "create", &[], Some(Action::Created)),
    (2, "exec_create: true", &[], None),
    (2, "start", &[], Some(Action::Started)),
    (3, "health_status: unhealthy", &[], Some(Action::Unhealthy)),
    (4, "oom", &[], Some(Action::OutOfMemory)),
    (4, "die", &[("exitCode", "137"), ("execDuration", "0"), ("restarting", "true")], Some(Action::Exited { exit: KILLED, restarts: true })),
    (5, "start", &[("streams.project", "wiki")], None),
    (6, "start", &[], Some(Action::Started)),
    (7, "health_status: healthy", &[], Some(Action::Healthy)),
    (8, "pause", &[], Some(Action::Paused)),
    (9, "unpause", &[], Some(Action::Resumed)),
    (10, "update", &[], Some(Action::Updated)),
    (11, "kill", &[("signal", "15")], Some(Action::Signalled)),
    (12, "die", &[("exitCode", "3")], Some(Action::Exited { exit: Exit { status: 3, cause: None }, restarts: false })),
    (13, "start", &[], Some(Action::Started)),
    (14, "oom", &[], Some(Action::OutOfMemory)),
    (15, "die", &[("exitCode", "0")], Some(Action::Exited { exit: Exit { status: 0, cause: None }, restarts: false })),
    (16, "destroy", &[], Some(Action::Removed)),
];

// --- [FIXTURES] ------------------------------------------------------------------------

const fn moment(second: i64, millisecond: i32) -> Timestamp { Timestamp::constant(1_766_991_600 + second, millisecond * 1_000_000) }

fn time(asked: Option<&String>) -> Option<Timestamp> {
    let (second, nanosecond) = asked.map(|value| value.split_once('.').unwrap_or((value.as_str(), "0")))?;
    Timestamp::new(second.parse().ok()?, nanosecond.parse().ok()?).ok()
}

fn body(sent: Vec<Vec<u8>>, is_cut: bool) -> Body {
    let broken_once_sent = stream::iter(is_cut.then(yield_now)).then(async |sent| {
        sent.await;
        Err(io::Error::from(io::ErrorKind::ConnectionReset))
    });
    Body::from_stream(stream::iter(sent.into_iter().map(Ok)).chain(broken_once_sent))
}

fn printing(content_type: &'static str, printed: Vec<(Timestamp, Vec<u8>)>, before_cut: usize) -> Router {
    let cut = Arc::new(Mutex::new(Some(before_cut)));
    let logs = async move |Query(asked): Query<HashMap<String, String>>| {
        let cut = cut.lock().take();
        let since = time(asked.get("since")).unwrap_or_default();
        let until = time(asked.get("until")).filter(|&until| until > Timestamp::UNIX_EPOCH).unwrap_or(Timestamp::MAX);
        let kept = printed.iter().skip_while(|(at, _)| *at < since).take_while(|(at, _)| *at <= until).map(|(_, record)| record.clone()).collect::<Vec<_>>();
        let first = asked.get("tail").and_then(|lines| lines.parse::<usize>().ok()).map_or(0, |lines| kept.len().saturating_sub(lines));
        ([(CONTENT_TYPE, content_type)], body(kept.into_iter().skip(first).take(cut.unwrap_or(usize::MAX)).collect(), cut.is_some()))
    };
    let ended = json!({ "Id": "web", "State": { "Status": "exited", "Running": false, "ExitCode": 0 } });
    Router::new().route("/{version}/containers/web/logs", get(logs)).route("/{version}/containers/web/json", get(async move || Json(ended)))
}

fn feed(web: &ContainerSummary, before_cut: usize) -> Router {
    let labels = web.labels.clone().unwrap_or_default();
    let stranger = |label: &str| ContainerSummary { labels: Some(chain!(labels.clone(), [(format!("streams.{label}"), "wiki".to_owned())]).collect()), ..web.clone() };
    let listed = vec![web.clone(), stranger("project"), stranger("invocation")];
    let (cut, listings) = (Arc::new(Mutex::new(Some(before_cut))), Arc::new(AtomicI64::new(0)));
    let (listing, telling) = (Arc::clone(&listings), Arc::clone(&listings));
    let clock = async move || Json(json!({ "SystemTime": moment(telling.load(Ordering::Relaxed), 1).to_string() }));
    let list = async move || {
        listing.fetch_add(1, Ordering::Relaxed);
        Json(listed)
    };
    let events = async move |Query(asked): Query<HashMap<String, String>>| {
        let (cut, second, since) = (cut.lock().take(), listings.load(Ordering::Relaxed) - 1, time(asked.get("since")).unwrap_or_default());
        let sent = EVENTS.iter().take(cut.unwrap_or(EVENTS.len())).filter(|(at, ..)| moment(second, *at) >= since).map(|(at, action, attributes, _)| {
            let attributes = [("name", "web"), ("image", "shop")].iter().chain(*attributes).map(|&(key, value)| (key.to_owned(), value.to_owned()));
            let actor = EventActor { id: Some("f00d".to_owned()), attributes: Some(chain!(labels.clone(), attributes).collect()) };
            let time_nano = i64::try_from(moment(second, *at).as_nanosecond()).ok();
            let message = EventMessage { action: Some((*action).to_owned()), actor: Some(actor), time_nano, ..EventMessage::default() };
            format!("{}\n", json!(message)).into_bytes()
        });
        body(sent.collect(), cut.is_some())
    };
    Router::new().route("/{version}/events", get(events)).route("/{version}/info", get(clock)).route("/{version}/containers/json", get(list))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::whole(Selection { follow: true, .. }, 0..5)]
#[case::since_a_part_of_a_second(Selection { since: Some(moment(0, 700)), follow: true, .. }, 2..5)]
#[case::until_a_part_of_a_second(Selection { until: Some(moment(0, 700)), follow: true, .. }, 0..3)]
#[case::last_lines(Selection { tail: Some(3), .. }, 2..5)]
#[tokio::test]
async fn logs_cut_after_any_record_go_on_behind_it(#[case] selection: Selection, #[case] expected: Range<usize>) -> Result<(), Box<dyn Error>> {
    const RECORDS: [(Timestamp, OutputStream, &[u8]); 5] = [
        (moment(0, 100), OutputStream::Stdout, b"ready\n"),
        (moment(0, 600), OutputStream::Stderr, b"a warning \xff\n"),
        (moment(0, 700), OutputStream::Stdout, b"later\n"),
        (moment(1, 0), OutputStream::Stderr, b"\n"),
        (moment(1, 0), OutputStream::Stdout, b"without an end"),
    ];
    let sent = RECORDS.map(|(at, stream, bytes)| {
        let record = [format!("{at:.9} ").as_bytes(), bytes].concat();
        let number = match stream {
            OutputStream::Stdout => 1,
            OutputStream::Stderr => 2,
        };
        (at, [[number, 0, 0, 0].as_slice(), &u32::try_from(record.len()).unwrap_or_default().to_be_bytes(), &record].concat())
    });
    let lines = RECORDS.map(|(at, stream, bytes)| Line { at, stream, bytes: bytes.to_vec() });
    for records in 0..=RECORDS.len() {
        let served = daemon(printing("application/vnd.docker.multiplexed-stream", sent.to_vec(), records))?;
        let read = timeout(ENDING, served.docker.logs("web", selection).try_collect::<Vec<_>>()).await??;
        assert_eq!(read, lines.get(expected.clone()).unwrap_or_default(), "{selection:?}, cut after {records} records");
    }
    Ok(())
}

#[tokio::test]
async fn a_long_line_of_a_terminal_keeps_none_of_the_times_docker_writes_into_it() -> Result<(), Box<dyn Error>> {
    let (long, next) = (moment(0, 5), moment(0, 6));
    let printed = [(long, format!("{long:.9} first half, {long:.9} second")), (long, " half\r\n".to_owned()), (next, format!("{next:.9} at {next}\r\n"))];
    let served = daemon(printing("application/vnd.docker.raw-stream", printed.map(|(at, text)| (at, text.into_bytes())).to_vec(), 1))?;
    let lines = timeout(ENDING, served.docker.logs("web", Selection { .. }).try_collect::<Vec<_>>()).await??;
    let lines = lines.into_iter().map(|line| (line.at, line.text())).collect::<Vec<_>>();
    assert_eq!(lines, [(long, "first half, second half".to_owned()), (next, format!("at {next}"))]);
    Ok(())
}

#[tokio::test]
async fn the_log_of_a_stopped_engine_is_refused_at_once() -> Result<(), Box<dyn Error>> {
    let stopped = Docker::connect(Host::socket(Path::new("/nowhere/docker.sock")))?;
    let refused = timeout(ENDING, stopped.logs("web", Selection { follow: true, .. }).try_collect::<Vec<_>>()).await?;
    assert_matches!(refused, Err(DockerError::Unreachable(_)));
    Ok(())
}

#[tokio::test]
async fn containers_are_listed_again_once_their_events_end() -> Result<(), Box<dyn Error>> {
    const CUT: usize = 4;
    let project = Project::new(Namespace::new("streams"), "shop");
    let labels = chain!(project.labels(), [("team".to_owned(), "maps".to_owned())]).collect::<HashMap<_, _>>();
    let web = ContainerSummary { id: Some("f00d".to_owned()), labels: Some(labels.clone()), ..ContainerSummary::default() };
    let served = daemon(feed(&web, CUT))?;
    let listed = || Ok(Followed::Listed(vec![web.clone()]));
    let changed = |second, events| {
        let told = EVENTS.iter().take(events).filter_map(|(at, .., action)| Some((moment(second, *at), action.clone()?)));
        told.map(|(at, action)| Ok(Followed::Changed(ContainerEvent { at, id: "f00d".to_owned(), name: "web".to_owned(), labels: labels.clone(), action }))).collect::<Vec<_>>()
    };
    let expected = chain!([listed()], changed(0, CUT), [Err(true), listed()], changed(1, EVENTS.len())).collect::<Vec<_>>();
    let followed = served.docker.follow(vec![project], Duration::ZERO).map(|told| told.map_err(|lost| lost.is_disconnected())).take(expected.len());
    assert_eq!(timeout(ENDING, followed.collect::<Vec<_>>()).await?, expected);
    Ok(())
}
