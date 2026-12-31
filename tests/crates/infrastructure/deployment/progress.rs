use core::{assert_matches, num::NonZero};
use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Producer, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::host::progress::{Activity, Current, Exception, Phase, Progress, RunEvent, Serving, Session, Steps, Transfer};
use zirbana_deployment::{Failure, FailureClass};
use zirbana_docker::progress::{Event, Step};
use zirbana_provisioning::graph::Wait;

// --- [FIXTURES] ------------------------------------------------------------------------

fn process(app: Name) -> Address { Address::from(Segment::App(app)).child(Segment::Process(literal!(Name, "web"))) }

fn web() -> Address { process(literal!(Name, "api")) }

const fn at(second: i64) -> Timestamp { Timestamp::constant(second, 0) }

fn change(phase: Phase) -> Progress { Progress::Change { address: web(), phase } }

fn current(current: Current) -> Progress { Progress::Current { address: web(), current } }

fn failure(message: &str) -> Failure<()> { Failure::diagnostic(FailureClass::Refused, message.to_owned()) }

fn failed(message: &str) -> Progress { change(Phase::Failed { failure: failure(message) }) }

fn started() -> Progress { change(Phase::Started { request: Uuid::nil(), resumed: false }) }

fn held() -> Progress { change(Phase::Waiting { needs: BTreeMap::new(), reason: Some("another session holds rows".to_owned()), retry_in: None }) }

fn waiting() -> Progress { change(Phase::Waiting { needs: BTreeMap::from([(Producer::Declared(Segment::Instance(literal!(Name, "primary")).into()), Wait::Success)]), reason: None, retry_in: None }) }

fn serving(container: &str, since: i64) -> Progress { current(Current::Serving(Serving { source: None, container: Some(container.to_owned()), ports: Vec::new(), restarts: 0, since: at(since) })) }

fn exited(output: &[&str]) -> Progress { current(Current::Exited { source: None, status: Some(1), cause: None, output: output.iter().map(ToString::to_string).collect(), at: at(0) }) }

fn activity(step: &str, transfer: Option<(u64, u64)>, since: i64) -> Activity {
    let transfer = transfer.map(|(done_bytes, total_bytes)| Transfer { done_bytes, total_bytes: NonZero::new(total_bytes) });
    Activity { step: step.to_owned(), transfer, since: at(since) }
}

fn filling(done_bytes: u64) -> Progress { change(Phase::Advanced { activity: activity("2 of 3: fill", Some((done_bytes, 1_000)), 0) }) }

fn altering() -> Progress { change(Phase::Advanced { activity: activity("1 of 3: alter", None, 0) }) }

fn revision(name: &str) -> Progress { Progress::Revision { revision: Some(name.to_owned()) } }

fn refused() -> Progress { Progress::Failed { failure: failure("no backend") } }

fn written() -> Progress { Progress::Written { address: web(), path: PathBuf::from("api/zirbana.ts") } }

fn raised(kind: &str, trace: &str) -> Progress {
    let exception = Exception { kind: Some(kind.to_owned()), message: None, place: None, at: at(0), trace: trace.parse().ok() };
    Progress::Exception { address: web(), exception }
}

fn after<'event>(events: impl IntoIterator<Item = &'event Progress>) -> (Session, Vec<Option<String>>) {
    let mut session = Session::default();
    let lines = events.into_iter().zip(0..).map(|(event, second)| session.apply(event, at(second))).collect();
    (session, lines)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::an_edit_that_fails(&[
    (started(), false), (serving("one", 0), true), (change(Phase::Completed), false),
    (failed("no such module"), true), (failed("no such module"), false), (failed("a type error"), true),
])]
#[case::a_crash_beside_a_failed_update(&[
    (serving("one", 0), true), (failed("a type error"), true), (serving("one", 0), false), (exited(&[]), true), (failed("a type error"), false), (exited(&[]), false),
    (current(Current::Absent), true), (change(Phase::Completed), false),
])]
#[case::a_recovery_in_the_same_container(&[
    (serving("one", 0), true), (failed("a type error"), true), (started(), false), (serving("one", 9), false), (change(Phase::Completed), true), (change(Phase::Completed), false),
])]
#[case::a_recovery_in_a_successor(&[(serving("one", 0), true), (failed("a type error"), true), (started(), false), (serving("two", 9), true), (change(Phase::Completed), false)])]
#[case::a_definition_that_recovers(&[
    (revision("one"), false), (refused(), true), (refused(), false), (Progress::Settled, false),
    (revision("two"), false), (refused(), true), (revision("three"), false), (Progress::Settled, true), (revision("four"), false), (Progress::Settled, false),
])]
#[case::a_backfill_at_each_tenth_and_every_wait(&[
    (started(), false), (altering(), true), (altering(), false), (filling(10), true), (filling(99), false), (filling(100), true),
    (held(), true), (held(), false), (filling(190), false), (held(), true), (filling(1_000), true), (change(Phase::Completed), true),
])]
#[case::a_file_written_again(&[(written(), true), (written(), false)])]
#[case::an_exception_logged_and_traced(&[
    (raised("TypeError", "http://127.0.0.1:4318/?trace=1"), true), (raised("TypeError", "http://127.0.0.1:4318/?trace=1"), false),
    (raised("TypeError", "http://127.0.0.1:4318/?trace=2"), true),
])]
fn a_session_says_what_is_new_and_says_it_once(#[case] events: &[(Progress, bool)]) {
    let (_, lines) = after(events.iter().map(|(event, _)| event));
    assert_eq!(lines.iter().map(Option::is_some).collect::<Vec<_>>(), events.iter().map(|(_, is_said)| *is_said).collect::<Vec<_>>(), "{lines:#?}");
}

#[test]
fn a_new_revision_clears_what_stopped_the_last_one() {
    let (session, _) = after(&[refused(), Progress::Settled, revision("next")]);
    assert_eq!((session.failure.is_none(), session.settled, session.revision.as_deref()), (true, false, Some("next")));
}

#[test]
fn a_failed_build_says_whether_a_process_of_its_app_serves_on() -> Outcome {
    let build = Progress::Change { address: "app:api/artifacts".parse()?, phase: Phase::Failed { failure: failure("a type error") } };
    let Progress::Current { current, .. } = serving("one", 0) else { return Err("a component that serves".into()) };
    let beside = |app| after(&[Progress::Current { address: process(app), current: current.clone() }, build.clone()]).1.pop().flatten();
    let (own, other, alone) = (beside(literal!(Name, "api")), beside(literal!(Name, "shop")), after([&build]).1.pop().flatten());
    assert!(alone.is_some() && alone != own, "{own:?}");
    assert_eq!(alone, other);
    Ok(())
}

#[test]
fn the_last_lines_of_a_crash_come_without_a_second_crash() -> Outcome {
    let (_, lines) = after(&[serving("one", 0), exited(&[]), exited(&["out of memory"])]);
    let [_, Some(crash), Some(output)] = lines.as_slice() else { return Err(format!("{lines:?}").into()) };
    assert!(output.contains("out of memory") && !output.contains(crash), "{crash} then {output}");
    Ok(())
}

#[test]
fn a_followed_run_reports_each_end_with_the_time_of_its_events() {
    let recorded = |sequence, second, phase| {
        let event = RunEvent { attempt: 1, sequence, at: at(second), address: web(), phase };
        Progress::RunEvent { environment: literal!(Name, "production"), id: Uuid::nil(), event }
    };
    let begun = || Phase::Started { request: Uuid::nil(), resumed: false };
    let events = [recorded(1, 10, begun()), recorded(2, 14, Phase::Failed { failure: failure("the port is taken") }), recorded(3, 20, begun()), recorded(4, 62, Phase::Completed)];
    let (session, lines) = after(&events);
    assert_matches!(lines.as_slice(), [None, Some(_), None, Some(completed)] if completed.contains("42s"), "{lines:?}");
    assert!(session.components.is_empty(), "{session:?}");
}

#[test]
fn the_time_of_work_leaves_out_the_wait_and_follows_the_step() {
    let pulling = |activity| Progress::Activity { address: web(), activity };
    let events = [
        (waiting(), 0, 0),
        (started(), 30, 0),
        (change(Phase::Submitted { object: None }), 35, 5),
        (pulling(Some(activity("pulling busybox", None, 35))), 39, 4),
        (pulling(None), 40, 10),
        (waiting(), 40, 0),
    ];
    let mut session = Session::default();
    let elapsed = events.iter().map(|(event, second, _)| {
        session.apply(event, at(*second));
        session.activities().map(|(_, activity)| at(*second).duration_since(activity.since)).collect::<Vec<_>>()
    });
    assert_eq!(elapsed.collect::<Vec<_>>(), events.iter().map(|(.., elapsed)| vec![SignedDuration::from_secs(*elapsed)]).collect::<Vec<_>>());
}

#[test]
fn a_build_shows_the_step_it_is_at_with_the_bytes_of_all_its_layers() -> Outcome {
    let build = Step::new("api");
    let (base, install) = (build.part("sha256:1", "[1/2] FROM node"), build.part("sha256:2", "[2/2] RUN npm ci"));
    let [first, second] = ["sha256:3", "sha256:4"].map(|id| base.part(id, id));
    let loading = |transfer| Some(Some(activity(&base.name, transfer, 1)));
    let reports = [
        (&build, Event::Started, Some(Some(activity("api", None, 0)))),
        (&base, Event::Started, loading(None)),
        (&first, Event::Started, None),
        (&first, Event::advanced(40, 100), loading(Some((40, 100)))),
        (&second, Event::advanced(10, 50), loading(Some((50, 150)))),
        (&install, Event::Started, None),
        (&first, Event::Completed { cached: false }, loading(Some((110, 150)))),
        (&base, Event::Completed { cached: false }, Some(Some(activity(&install.name, None, 5)))),
        (&build, Event::Failed { reason: "cancelled".to_owned() }, Some(None)),
    ];
    let mut steps = Steps::new("app:api/artifacts".parse()?);
    for ((step, event, want), second) in reports.into_iter().zip(0..) {
        let shown = steps.advance(zirbana_docker::progress::Progress { step: step.clone(), event }, at(second));
        assert_eq!(shown.map(|event| if let Progress::Activity { activity, .. } = event { activity } else { None }), want, "after {second} seconds");
    }
    Ok(())
}
