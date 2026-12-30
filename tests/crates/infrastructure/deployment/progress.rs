use core::{assert_matches, error::Error, num::NonZero};
use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use uuid::Uuid;
use zirbana::reference::{Address, Producer};
use zirbana_deployment::host::progress::{Activity, Current, Exception, Phase, Progress, RunEvent, Serving, Session, Steps, Transfer};
use zirbana_deployment::{Failure, FailureClass};
use zirbana_docker::output::Stream;
use zirbana_docker::progress::{Event, Step};
use zirbana_provisioning::graph::Wait;

// --- [FIXTURES] ------------------------------------------------------------------------

const WEB: &str = "app:api/process:web";

fn failed(message: &str) -> Phase { Phase::Failed { failure: Failure::diagnostic(FailureClass::Refused, message.to_owned()) } }

const fn started() -> Phase { Phase::Started { request: Uuid::nil(), resumed: false } }

fn serving(container: &str) -> Current { Current::Serving(Serving { source: None, container: Some(container.to_owned()), ports: Vec::new(), restarts: 0, since: Timestamp::UNIX_EPOCH }) }

fn exited(output: &[&str]) -> Current { Current::Exited { source: None, status: Some(1), cause: None, output: output.iter().map(ToString::to_string).collect(), at: Timestamp::UNIX_EPOCH } }

const fn transferred(done_bytes: u64, total_bytes: u64) -> Transfer { Transfer { done_bytes, total_bytes: NonZero::new(total_bytes) } }

fn activities(reports: &[(&Step, Event)]) -> Result<Vec<Option<(String, Option<Transfer>)>>, Box<dyn Error>> {
    let mut steps = Steps::new("app:api/artifacts".parse()?);
    let advanced = reports.iter().zip(0..).map(|((step, event), second)| {
        let report = zirbana_docker::progress::Progress { step: Step::clone(step), event: event.clone() };
        Ok(steps.advance(report, Timestamp::from_second(second)?))
    });
    let shown = advanced.collect::<Result<Vec<_>, jiff::Error>>()?.into_iter().flatten().map(|event| match event {
        Progress::Activity { activity, .. } => Ok(activity.map(|Activity { step, transfer, .. }| (step, transfer))),
        other => Err(format!("expected an activity, received {other}").into()),
    });
    shown.collect()
}

struct Reader {
    session: Session,
    web: Address,
    now: Timestamp,
}

impl Reader {
    fn new() -> Result<Self, Box<dyn Error>> { Ok(Self { session: Session::default(), web: WEB.parse()?, now: Timestamp::UNIX_EPOCH }) }

    fn after(&mut self, seconds: i64, event: &Progress) -> Result<bool, Box<dyn Error>> {
        self.now = self.now.checked_add(SignedDuration::from_secs(seconds))?;
        Ok(self.session.apply(event, self.now).is_some())
    }

    fn change(&mut self, seconds: i64, phase: Phase) -> Result<bool, Box<dyn Error>> { self.after(seconds, &Progress::Change { address: self.web.clone(), phase }) }

    fn current(&mut self, current: Current) -> Result<bool, Box<dyn Error>> { self.after(0, &Progress::Current { address: self.web.clone(), current }) }

    fn activities(&self) -> Vec<(String, SignedDuration)> { self.session.activities().map(|(_, activity)| (activity.step, self.now.duration_since(activity.since))).collect() }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [COMPONENTS]

#[test]
fn a_failed_edit_leaves_the_ready_version_and_speaks_once() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let ready = [reader.change(0, started())?, reader.current(serving("one"))?, reader.change(2, Phase::Completed)?];
    let edits = [reader.change(0, failed("no such module"))?, reader.change(1, failed("no such module"))?, reader.change(1, failed("a type error"))?];
    let component = reader.session.components.get(&reader.web).ok_or("the component is gone")?;
    assert_eq!((ready, edits), ([false, true, false], [true, false, true]));
    assert_matches!((&component.current, &component.update), (Current::Serving(serving), Some(Phase::Failed { .. })) if serving.container.as_deref() == Some("one"));
    Ok(())
}

#[test]
fn a_failed_build_says_whether_a_process_of_its_app_serves_on() -> Result<(), Box<dyn Error>> {
    let line = |served: Option<&str>| {
        let mut session = Session::default();
        let running = served.map(|process| process.parse().map(|address| Progress::Current { address, current: serving("one") })).transpose()?;
        running.iter().for_each(|event| drop(session.apply(event, Timestamp::UNIX_EPOCH)));
        let build = Progress::Change { address: "app:api/artifacts".parse()?, phase: failed("a type error") };
        Ok::<_, Box<dyn Error>>(session.apply(&build, Timestamp::UNIX_EPOCH))
    };
    let (alone, own, other) = (line(None)?, line(Some(WEB))?, line(Some("app:shop/process:web"))?);
    assert!(alone.is_some() && alone != own, "{own:?}");
    assert_eq!(alone, other);
    Ok(())
}

#[test]
fn a_crash_and_a_failed_update_change_nothing_of_each_other() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let spoken = [reader.current(serving("one"))?, reader.change(0, failed("a type error"))?, reader.current(exited(&[]))?, reader.current(Current::Absent)?];
    let update = reader.session.components.get(&reader.web).and_then(|component| component.update.clone());
    assert_eq!(spoken, [true; 4]);
    assert_matches!(update, Some(Phase::Failed { .. }));
    let ended = reader.change(0, Phase::Completed)?;
    assert_eq!((ended, reader.session.components.len()), (false, 0));
    Ok(())
}

#[test]
fn the_last_lines_of_a_crash_come_without_a_second_crash() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let mut say = |current| reader.session.apply(&Progress::Current { address: reader.web.clone(), current }, reader.now);
    say(serving("one"));
    let crash = say(exited(&[])).ok_or("a crash printed nothing")?;
    let lines = say(exited(&["out of memory"])).ok_or("the last lines are missing")?;
    assert!(lines.contains("out of memory") && !lines.contains(&crash), "{crash} then {lines}");
    Ok(())
}

#[test]
fn a_recovery_that_replaces_nothing_is_still_said_once() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    reader.current(serving("one"))?;
    reader.change(0, failed("a type error"))?;
    let kept = [reader.change(1, started())?, reader.current(serving("one"))?, reader.change(1, Phase::Completed)?, reader.change(0, Phase::Completed)?];
    reader.change(0, failed("a type error"))?;
    let replaced = [reader.change(1, started())?, reader.current(serving("two"))?, reader.change(1, Phase::Completed)?];
    assert_eq!((kept, replaced), ([false, false, true, false], [false, true, false]));
    Ok(())
}

#[rstest]
#[case::the_same_container("one", false)]
#[case::a_successor("two", true)]
fn a_component_checked_again_speaks_only_of_a_successor(#[case] container: &str, #[case] expected: bool) -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    reader.current(serving("one"))?;
    let Current::Serving(checked) = serving(container) else { return Err("a serving container".into()) };
    let spoken = reader.current(Current::Serving(Serving { since: Timestamp::MAX, ..checked }))?;
    assert_eq!(spoken, expected);
    Ok(())
}

#[test]
fn an_edit_that_failed_as_a_whole_recovers_with_the_next_one_and_says_so_once() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let captured = |name: &str| Progress::Revision { revision: Some(name.to_owned()) };
    let broken = Progress::Failed { failure: Failure::diagnostic(FailureClass::Refused, "cannot find package `postgres`".to_owned()) };
    let edits = [captured("one"), broken.clone(), Progress::Settled, captured("two"), broken, captured("three"), Progress::Settled, captured("four"), Progress::Settled];
    let spoken = edits.iter().map(|event| reader.after(1, event)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(spoken, [false, true, false, false, true, false, true, false, false]);
    Ok(())
}

// --- [RUNS]

#[test]
fn a_followed_run_reports_each_end_with_the_time_of_its_events() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let recorded = |attempt, sequence, second, phase| {
        let event = RunEvent { attempt, sequence, at: Timestamp::from_second(second)?, address: WEB.parse()?, phase };
        Ok::<_, Box<dyn Error>>(Progress::RunEvent { environment: "production".parse()?, id: Uuid::nil(), event })
    };
    let events = [recorded(1, 1, 10, started())?, recorded(1, 2, 14, failed("the port is taken"))?, recorded(2, 3, 20, started())?, recorded(2, 4, 62, Phase::Completed)?];
    let lines = events.iter().map(|event| reader.session.apply(event, Timestamp::MAX)).collect::<Vec<_>>();
    assert_matches!(lines.as_slice(), [None, Some(_), None, Some(completed)] if completed.contains("42s"), "{lines:?}");
    assert!(reader.session.components.is_empty(), "{:?}", reader.session);
    Ok(())
}

#[test]
fn a_followed_run_says_which_step_it_is_at_each_tenth_of_its_bytes_and_every_wait() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let filling = |done_bytes| Phase::Advanced { activity: Activity { step: "2 of 3: fill".to_owned(), transfer: Some(transferred(done_bytes, 1_000)), since: Timestamp::UNIX_EPOCH } };
    let held = || Phase::Waiting { needs: BTreeMap::new(), reason: Some("another session holds rows".to_owned()), retry_in: None };
    let altering = Phase::Advanced { activity: Activity { step: "1 of 3: alter".to_owned(), transfer: None, since: Timestamp::UNIX_EPOCH } };
    let phases = [started(), altering.clone(), altering, filling(10), filling(99), filling(100), held(), held(), filling(190), held(), filling(1_000), Phase::Completed];
    let spoken = phases.into_iter().map(|phase| reader.change(1, phase)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(spoken, [false, true, false, true, false, true, true, false, false, true, true, true]);
    Ok(())
}

// --- [ACTIVITIES]

#[test]
fn the_time_of_work_leaves_out_the_wait_and_follows_the_step() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let needs = BTreeMap::from([(Producer::Declared("instance:primary".parse()?), Wait::Success)]);
    reader.change(0, Phase::Waiting { needs: needs.clone(), reason: None, retry_in: None })?;
    reader.change(30, started())?;
    reader.change(5, Phase::Submitted { object: None })?;
    let submitted = reader.activities();
    let transfer = Some(Transfer { done_bytes: 1, total_bytes: None });
    let since = reader.now;
    reader.after(4, &Progress::Activity { address: reader.web.clone(), activity: Some(Activity { step: "pulling busybox".to_owned(), transfer, since }) })?;
    let pulling = reader.activities();
    reader.after(1, &Progress::Activity { address: reader.web.clone(), activity: None })?;
    let resumed = reader.activities();
    reader.change(0, Phase::Waiting { needs, reason: None, retry_in: None })?;
    let waiting = reader.activities();
    let elapsed = [submitted, pulling, resumed, waiting].map(|activities| activities.iter().map(|(_, elapsed)| elapsed.as_secs()).collect::<Vec<_>>());
    assert_eq!(elapsed, [[5], [4], [10], [0]]);
    Ok(())
}

#[test]
fn a_build_shows_the_step_it_is_at_with_the_bytes_of_that_step() -> Result<(), Box<dyn Error>> {
    let build = Step::new("api");
    let (base, install) = (build.part("sha256:1", "[1/2] FROM node"), build.part("sha256:2", "[2/2] RUN npm ci"));
    let layer = base.part("sha256:3", "sha256:3");
    let shown = activities(&[
        (&build, Event::Started),
        (&base, Event::Started),
        (&layer, Event::Started),
        (&layer, Event::advanced(40, 100)),
        (&install, Event::Started),
        (&layer, Event::Completed { cached: false }),
        (&base, Event::Completed { cached: false }),
        (&install, Event::Output { stream: Stream::Stdout, text: "added 512 packages".to_owned() }),
        (&build, Event::Failed { reason: "cancelled".to_owned() }),
    ])?;
    let loading = |transfer| Some((base.name.clone(), transfer));
    assert_eq!(shown, [Some((build.name, None)), loading(None), loading(Some(transferred(40, 100))), loading(Some(transferred(100, 100))), Some((install.name, None)), None]);
    Ok(())
}

#[test]
fn a_pull_keeps_its_name_with_the_bytes_of_all_layers() -> Result<(), Box<dyn Error>> {
    let image = Step::new("pulling busybox");
    let [first, second, extraction] = ["a1", "b2", "extracting a1"].map(|id| image.part(id, id));
    let shown = activities(&[
        (&image, Event::Started),
        (&first, Event::Started),
        (&first, Event::advanced(40, 100)),
        (&second, Event::advanced(10, 50)),
        (&first, Event::Completed { cached: false }),
        (&extraction, Event::Started),
        (&image, Event::Completed { cached: false }),
    ])?;
    let pulling = |transfer| Some((image.name.clone(), transfer));
    assert_eq!(shown, [pulling(None), pulling(Some(transferred(40, 100))), pulling(Some(transferred(50, 150))), pulling(Some(transferred(110, 150))), None]);
    Ok(())
}

// --- [SESSION]

#[test]
fn a_new_revision_clears_what_stopped_the_last_one() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let refused = || Progress::Failed { failure: Failure::diagnostic(FailureClass::Refused, "no backend".to_owned()) };
    let written = Progress::Written { address: "app:api".parse()?, path: PathBuf::from("api/zirbana.ts") };
    let spoken = [reader.after(0, &refused())?, reader.after(0, &refused())?, reader.after(0, &written)?, reader.after(0, &written)?];
    let stopped = reader.session.failure.is_some();
    reader.after(0, &Progress::Settled)?;
    let settled = reader.session.settled;
    reader.after(0, &Progress::Revision { revision: Some("next".to_owned()) })?;
    assert_eq!((spoken, stopped, settled), ([true, false, true, false], true, true));
    assert_eq!((reader.session.failure.is_none(), reader.session.settled, reader.session.revision.as_deref()), (true, false, Some("next")));
    Ok(())
}

#[test]
fn an_exception_logged_and_traced_is_one_line() -> Result<(), Box<dyn Error>> {
    let mut reader = Reader::new()?;
    let trace = Some("http://127.0.0.1:4318/?trace=1".parse()?);
    let logged = Exception { kind: Some("TypeError".to_owned()), message: None, place: None, at: Timestamp::UNIX_EPOCH, trace };
    let events = [logged.clone(), logged.clone(), Exception { trace: Some("http://127.0.0.1:4318/?trace=2".parse()?), ..logged }];
    let spoken = events.map(|exception| reader.after(0, &Progress::Exception { address: reader.web.clone(), exception }));
    let spoken = spoken.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(spoken, [true, false, true]);
    Ok(())
}
