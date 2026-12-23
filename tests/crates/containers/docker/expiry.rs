use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use bollard::models::ContainerSummary;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use serde_json::{Value, json};
use tiny_http::{Method, Response, Server};
use zirbana_docker::expiry::{Deadline, Sweep};
use zirbana_docker::{Docker, DockerError, Host, Label, Namespace};

// --- [VALUES] --------------------------------------------------------------------------

const RECORD: Deadline = Deadline { at: Timestamp::constant(1_795_514_400, 0), accepted: 12 };

const NOW: Timestamp = Timestamp::constant(1_795_512_600, 0);

const NAMESPACE: Namespace = Namespace::new("zirbana");

// --- [FIXTURES] ------------------------------------------------------------------------

struct Held {
    id: &'static str,
    state: &'static str,
    created: i64,
    labels: BTreeMap<String, String>,
}

fn held(id: &'static str, (state, created): (&'static str, i64), labels: &[(Label, &str)]) -> Held {
    Held { id, state, created, labels: labels.iter().map(|(key, value)| (NAMESPACE.key(*key), (*value).to_owned())).collect() }
}

fn engine(server: &Server, containers: &[Held]) -> io::Result<BTreeSet<String>> {
    let mut removed = BTreeSet::new();
    for request in server.incoming_requests() {
        let url = url::Url::parse("http://docker").and_then(|base| base.join(request.url())).map_err(io::Error::other)?;
        let filters = url
            .query_pairs()
            .find(|(key, _)| key == "filters")
            .map(|(_, text)| serde_path_to_error::deserialize::<_, BTreeMap<String, Vec<String>>>(&mut serde_json::Deserializer::from_str(&text)))
            .transpose()
            .map_err(io::Error::other)?
            .unwrap_or_default();
        let stated = |held: &&Held| {
            filters.values().flatten().all(|label| label.split_once('=').map_or_else(|| held.labels.contains_key(label), |(key, value)| held.labels.get(key).is_some_and(|held| held == value)))
        };
        let present = containers.iter().filter(|held| !removed.contains(held.id)).collect::<Vec<_>>();
        let (status, body) = match (request.method(), url.path().trim_start_matches('/').split('/').skip(2).collect::<Vec<_>>().as_slice()) {
            (Method::Get, ["json"]) => {
                let listed = present.into_iter().filter(stated).map(|Held { id, state, created, labels }| json!({"Id": id, "State": state, "Created": created, "Labels": labels}));
                (200, Value::from_iter(listed).to_string())
            }
            (Method::Get, [id, "json"]) if present.iter().any(|held| held.id == *id) => (200, json!({"Id": id}).to_string()),
            (Method::Post, [_, "stop"]) => (304, String::new()),
            (Method::Delete, [id]) => {
                removed.insert((*id).to_owned());
                (204, String::new())
            }
            _ => (404, json!({"message": "no such container"}).to_string()),
        };
        request.respond(Response::from_string(body).with_status_code(status))?;
    }
    Ok(removed)
}

fn container(labels: &[(Label, &str)]) -> ContainerSummary {
    let labels = labels.iter().map(|(key, value)| (NAMESPACE.key(*key), (*value).to_owned())).collect();
    ContainerSummary { labels: Some(labels), ..ContainerSummary::default() }
}

fn recorded(want: Option<(&str, u64)>) -> Result<Option<Deadline>, jiff::Error> { want.map(|(stated, accepted)| stated.parse().map(|at| Deadline { at, accepted })).transpose() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SWEEP]

#[tokio::test]
async fn a_sweep_removes_what_is_past_its_deadline_in_force_and_ended_helpers_older_than_one_interval() -> Result<(), Box<dyn core::error::Error>> {
    let home = tempfile::tempdir_in("/tmp")?;
    let helpers_before = NOW.checked_sub(SignedDuration::from_mins(15))?;
    let before = helpers_before.as_second() - 1;
    let running = ("running", before);
    let expiring = |id, deadline, lifetime| held(id, running, &[(Label::Time, "1h"), (Label::Deadline, deadline), (Label::Expiry, lifetime)]);
    let helper = |id, state, created| held(id, (state, created), &[(Label::Project, "helper")]);
    let containers = [
        expiring("past-by-a-nanosecond", "2026-11-24T09:29:59.999999999Z", "original"),
        expiring("at-now", "2026-11-24T09:30:00Z", "original"),
        expiring("record-ahead", "2026-11-24T08:00:00Z", "original"),
        expiring("record-past", "2026-11-25T09:30:00Z", "revised"),
        expiring("record-unreadable", "2026-11-24T08:00:00Z", "original"),
        expiring("label-unreadable", "soon", "revised"),
        held("another-home", running, &[(Label::Time, "1h"), (Label::Deadline, "2026-11-24T08:00:00Z"), (Label::Session, "shop"), (Label::Home, "theirs")]),
        held("stable", running, &[(Label::Deadline, "2026-11-24T08:00:00Z")]),
        helper("helper-exited", "exited", before),
        helper("helper-created", "created", before),
        helper("helper-recent", "exited", helpers_before.as_second()),
        helper("helper-running", "running", before),
    ];
    let deadlines = home.path().join("deadlines");
    fs_err::create_dir(&deadlines)?;
    for (id, at) in
        [("record-ahead", "2026-11-24T11:00:00Z"), ("record-past", "2026-11-24T09:29:59Z"), ("record-unreadable", "soon"), ("stable", "2026-11-24T11:00:00Z"), ("gone", "2026-11-24T11:00:00Z")]
    {
        fs_err::write(deadlines.join(id), json!({"at": at, "accepted": 4}).to_string())?;
    }
    let socket = home.path().join("docker.sock");
    let server = Arc::new(Server::http_unix(&socket).map_err(io::Error::other)?);
    let serving = tokio::task::spawn_blocking({
        let server = Arc::clone(&server);
        move || engine(&server, &containers)
    });
    let docker = Docker::connect(Host::socket(&socket))?;
    let swept = docker.remove_expired(Sweep { namespace: &NAMESPACE, home: "ours", deadlines: &deadlines, now: NOW, helpers_before, bound: const { NonZero::new(4).unwrap() } }).await;
    server.unblock();
    assert_eq!(serving.await??, ["helper-created", "helper-exited", "past-by-a-nanosecond", "record-past"].map(str::to_owned).into());
    let failures = Vec::from(swept.err().ok_or("the unreadable record was not reported")?);
    assert_matches!(failures.as_slice(), [DockerError::Decode { subject, .. }] if subject.ends_with("record-unreadable"));
    let kept = fs_err::read_dir(&deadlines)?.map(|entry| entry?.file_name().into_string().map_err(|name| io::Error::other(name.display().to_string()))).collect::<io::Result<BTreeSet<_>>>()?;
    assert_eq!(
        kept,
        [".expiry.original", ".expiry.revised", "record-ahead", "record-unreadable"].map(str::to_owned).into(),
        "held containers keep their record and removed ones leave their lifetime's"
    );
    assert_eq!(Deadline::read(&deadlines.join(".expiry.revised")).await?, Some(Deadline { at: "2026-11-24T09:29:59Z".parse()?, accepted: 0 }));
    Ok(())
}

// --- [TRAFFIC]

#[rstest]
#[case::no_connection_since_the_record(Some(12), None)]
#[case::count_below_the_record(Some(3), Some(("2026-11-24T10:00:00Z", 3)))]
#[case::unsampled(None, None)]
fn held_deadline_moves_once_the_container_accepted_a_connection_since_the_record(#[case] accepted: Option<u64>, #[case] want: Option<(&str, u64)>) -> Result<(), Box<dyn core::error::Error>> {
    let labelled = container(&[(Label::Time, "1h"), (Label::Deadline, "2026-11-26T10:00:00Z")]);
    assert_eq!(Deadline::renewed(Some(&RECORD), &NAMESPACE, &labelled, accepted, NOW)?, recorded(want)?, "record of 12 connections to 10:00, an hour's time at 09:30, {accepted:?} accepted");
    Ok(())
}

#[rstest]
#[case::labelled(&[(Label::Time, "1h"), (Label::Deadline, "2026-11-26T10:00:00Z")][..], Some(("2026-11-26T10:00:00Z", 99)))]
#[case::deadline_label_unreadable(&[(Label::Time, "1h"), (Label::Deadline, "soon")][..], None)]
#[case::time_label_absent(&[(Label::Deadline, "2026-11-26T10:00:00Z")][..], None)]
fn first_sweep_records_the_labels_deadline_and_renews_nothing(#[case] labels: &[(Label, &str)], #[case] want: Option<(&str, u64)>) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(Deadline::renewed(None, &NAMESPACE, &container(labels), Some(99), NOW)?, recorded(want)?, "no deadline file, 99 accepted, labels {labels:?}");
    Ok(())
}

// --- [REFUSALS]

#[test]
fn time_label_of_no_length_is_refused() {
    let labelled = container(&[(Label::Time, "soon"), (Label::Deadline, "2026-11-26T10:00:00Z")]);
    assert_matches!(Deadline::renewed(None, &NAMESPACE, &labelled, Some(13), NOW), Err(DockerError::Deadline(_)));
}

#[tokio::test]
async fn a_missing_deadline_record_differs_from_an_unreadable_existing_record() -> Result<(), Box<dyn core::error::Error>> {
    let home = tempfile::tempdir()?;
    let file = home.path().join("deadline.json");
    assert_eq!(Deadline::read(&file).await?, None);
    let text = r#"{"at":"2026-11-26T10:00:00Z","accepted":13}"#;
    fs_err::write(&file, text)?;
    assert_eq!(Deadline::read(&file).await?, recorded(Some(("2026-11-26T10:00:00Z", 13)))?);
    fs_err::write(&file, r#"{"at":"2026-11-26T10:00:00Z","accepted":"13"}"#)?;
    assert_matches!(Deadline::read(&file).await,
        Err(DockerError::Decode { subject, source }) if subject == file.display().to_string() && source.path().to_string() == "accepted");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #[test]
    fn new_connections_update_the_watermark_and_never_shorten_the_deadline(
        (second, nanosecond, nanoseconds, moved) in (
            -1_000_000_000_i64..=2_000_000_000,
            0_i32..1_000_000_000,
            prop_oneof![1_i128..=999_999, 1_000_000_i128..=2_592_000_000_000, 17_280_000_000_000_i128..=34_560_000_000_000].prop_map(|microseconds| microseconds * 1_000),
        )
            .prop_flat_map(|(second, nanosecond, time)| {
                prop_oneof![-time..=-1, Just(0), Just(1), 2..=time * 2].prop_map(move |moved| (second, nanosecond, time, moved))
            }),
    ) {
        let deadline = Timestamp::new(second, nanosecond)?;
        let span = SignedDuration::from_nanos_i128(nanoseconds);
        let later = deadline.checked_add(SignedDuration::from_nanos_i128(moved))?;
        let (now, labelled) = (later.checked_sub(span)?, container(&[(Label::Time, span.to_string().as_str())]));
        let held = Deadline { at: deadline, accepted: 0 };
        let written = Deadline { at: deadline.max(later), accepted: 1 };
        let next = Deadline::renewed(Some(&held), &NAMESPACE, &labelled, Some(1), now)?;
        prop_assert_eq!(next.as_ref(), Some(&written), "deadline {}, now {}, time {}ns", deadline, now, nanoseconds);
        prop_assert_eq!(Deadline::renewed(Some(&written), &NAMESPACE, &labelled, Some(1), now)?, None, "a second sweep at {} with {} already recorded", now, written.at);
    }
}
