use core::{fmt::Debug, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use jiff::SignedDuration;
use proptest::collection::vec;
use proptest::sample::{Index, select};
use proptest::strategy::{Just, Strategy};
use proptest::{prelude::any, prop_oneof, property_test, test_runner::Config};
use reqwest::StatusCode;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_faults::block_on;
use zirbana_monitoring::alerts::{Alert, AlertState, Occurrence, Peers, Receiver, Recipient, Severity, Silence};
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{CheckResult, FailureKind, ProbeIdentity};
use zirbana_monitoring::{MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::storage::{BatchFilter, Query};
use zirbana_telemetry::{Batch, ServiceIdentity, Signal, TelemetryStore};

use crate::storage::gauge;
use crate::{Failure, Inbox, PROBE, SHOP, alert, at, evaluated, evaluation, folder, metric, occurrences, subject};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Site {
    folder: TempDir,
    telemetry: TelemetryStore,
}

impl Site {
    fn open() -> Result<Self, Failure> {
        let folder = folder()?;
        let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
        Ok(Self { folder, telemetry })
    }

    fn monitor(&self, name: &str) -> MonitoringStore { MonitoringStore::new(&self.folder.path().join(name)) }

    async fn exchange(&self, monitor: &MonitoringStore, host: &str, probes: &[ProbeIdentity<'_>], second: i64) -> Result<(), Failure> {
        let origin = ServiceIdentity { host: Some(host.to_owned()), ..ServiceIdentity::new(PROBE.namespace, PROBE.environment, "monitor") };
        Ok(monitor.exchange(&Peers { telemetry: &self.telemetry, origin, destinations: &[], definitions: &[SHOP], probes }, at(second)).await?)
    }

    async fn batches(&self) -> Result<Vec<Batch>, Failure> {
        let states = Query { after: Some(0), limit: Some(NonZero::<u32>::MAX), ..Query::from(BatchFilter { signal: Some(Signal::Logs), ..BatchFilter::default() }) };
        Ok(self.telemetry.read(&states, at(1)).await?.records.into_iter().map(|stored| stored.batch).collect())
    }
}

async fn observe(monitor: &MonitoringStore, state: AlertState, since: Option<i64>, second: i64, receivers: &[Receiver]) -> Result<(), Failure> {
    let began = Alert { since: since.map(at), ..alert("depth", "cart", state) };
    Ok(monitor.observe(SHOP, &evaluation("depth", [began]), at(second), receivers).await?)
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Evaluate(AlertState, Severity),
    Acknowledge,
    Deliver(StatusCode),
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let states = select(vec![AlertState::Firing, AlertState::Firing, AlertState::Undetermined, AlertState::Clear]);
    let evaluate = (states, select(vec![Severity::Warning, Severity::Critical])).prop_map(|(state, severity)| Step::Evaluate(state, severity));
    let deliver = select(vec![StatusCode::OK, StatusCode::BAD_GATEWAY, StatusCode::FORBIDDEN]).prop_map(Step::Deliver);
    vec(prop_oneof![4 => evaluate, 1 => Just(Step::Acknowledge), 3 => deliver], 1..12)
}

fn known(alerts: Vec<Occurrence>) -> impl Debug + PartialEq {
    let known = alerts.into_iter().map(|occurrence| {
        let deliveries = occurrence.recipients.values().flat_map(Recipient::deliveries).map(|delivery| (delivery.id, delivery.completed_parts, delivery.in_doubt, delivery.state));
        (occurrence.id, (occurrence.severity, occurrence.is_open(), occurrence.opened, occurrence.acknowledged, deliveries.collect::<BTreeSet<_>>()))
    });
    known.collect::<BTreeMap<_, _>>()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TAKEOVER]

#[tokio::test]
async fn a_monitor_on_another_machine_goes_on_with_the_alerts_of_a_lost_one() -> Result<(), Failure> {
    let (site, inbox) = (Site::open()?, Inbox::default());
    let (receivers, _serving) = inbox.served().await?;
    let (lost, next) = (site.monitor("lost"), site.monitor("next"));
    observe(&lost, AlertState::Firing, Some(10), 20, &receivers[..1]).await?;
    assert_eq!(lost.deliver_to(SHOP, &receivers, at(21)).await?.accepted, 1);
    let silence = Silence { definition: SHOP.to_owned(), rule: Some("depth".to_owned()), subject: subject("mail"), until: at(900), created: at(22), reason: Some("migration".to_owned()) };
    lost.silence(&silence).await?;
    site.exchange(&lost, "lost", &[], 23).await?;

    site.exchange(&next, "next", &[], 40).await?;
    assert_eq!(known(occurrences(&next, true).await?), known(occurrences(&lost, true).await?), "the open alert came along");
    assert_eq!(next.history(true, None, NonZero::<u32>::MAX, at(40)).await?.silences, [silence]);
    observe(&next, AlertState::Firing, Some(10), 50, &receivers[..1]).await?;
    assert_eq!(next.deliver_to(SHOP, &receivers, at(51)).await?.accepted, 0, "nobody hears of the same alert twice");
    observe(&next, AlertState::Clear, None, 60, &[]).await?;
    assert_eq!(next.deliver_to(SHOP, &receivers, at(61)).await?.accepted, 1, "who heard of it hears of its end");
    let told = inbox.state().notifications.iter().map(|sent| (sent.occurrence, sent.firing)).collect::<Vec<_>>();
    let [(firing, true), (ended, false)] = told[..] else { return Err("expected a firing and its end".into()) };
    assert_eq!(firing, ended);
    Ok(())
}

#[tokio::test]
async fn a_new_monitor_knows_the_series_and_the_checks_of_the_last_hour_behind_an_alert() -> Result<(), Failure> {
    let site = Site::open()?;
    let (first, next, hour) = (site.monitor("first"), site.monitor("next"), 3_600);
    let [office, home] = ["office", "home"].map(|location| ProbeIdentity { location, ..PROBE });
    let silent = metric("silent=absent:6h", "jobs")?;
    gauge(&site.telemetry, 1, &[(hour, 3)]).await?;
    first.observe(SHOP, &evaluated(&first, &silent, &site.telemetry, hour).await?, at(hour), &[]).await?;
    let timeout = FailureKind::Timeout;
    let check = async |second, is_failed: bool| first.record_checks(office, [CheckResult::probe(at(second), is_failed.then_some(timeout))]).await;
    for (second, is_failed) in [(hour, false), (hour + 60, false), (hour + 120, true)] {
        check(second, is_failed).await?;
    }
    site.exchange(&first, "first", &[office], 2 * hour).await?;
    let written = site.batches().await?.len();
    check(2 * hour + 60, false).await?;
    for second in [2 * hour + 60, 3 * hour] {
        site.exchange(&first, "first", &[office], second).await?;
        assert_eq!(site.batches().await?.len(), written, "what a later record repeats leaves the history");
    }

    site.exchange(&next, "next", &[home], 3 * hour).await?;
    assert_eq!(site.batches().await?.len(), written, "what a monitor took from a peer is no fact of its own");
    let elsewhere = TelemetryStore::new(&site.folder.path().join("elsewhere.sqlite"));
    let alerts = evaluated(&next, &silent, &elsewhere, 9 * hour).await?.alerts;
    assert_eq!(alerts.iter().map(|alert| (alert.state, alert.since)).collect::<Vec<_>>(), [(AlertState::Firing, Some(at(hour)))], "the series is known and has gone silent");
    let results = next.results(home, at(0)..at(3 * hour)).await?;
    let expected = [(at(hour), None), (at(hour + 60), None), (at(hour + 120), Some(timeout)), (at(2 * hour + 60), None)];
    assert_eq!(results.iter().map(|check| (check.started, check.failure)).collect::<Vec<_>>(), expected);
    Ok(())
}

#[tokio::test]
async fn a_monitor_takes_the_checks_it_lacks_as_they_were_and_keeps_its_own() -> Result<(), Failure> {
    let site = Site::open()?;
    let (first, back, new) = (site.monitor("first"), site.monitor("back"), site.monitor("new"));
    let [office, home, cellar] = ["office", "home", "cellar"].map(|location| ProbeIdentity { location, ..PROBE });
    let check = |minute: i64, millisecond, failure| CheckResult::probe(at(60 * minute) + SignedDuration::from_millis(millisecond), failure);
    let timeout = Some(FailureKind::Timeout);
    first.record_checks(office, [check(0, 3, None), check(1, 1, timeout), check(2, 4, timeout), check(60, 2, None)]).await?;
    back.record_checks(home, [check(0, 5, None), check(1, 2, None), check(61, 3, None)]).await?;
    site.exchange(&first, "first", &[office], 3_700).await?;
    site.exchange(&new, "new", &[cellar], 3_700).await?;
    site.exchange(&back, "back", &[home], 3_700).await?;

    let everything = at(0)..at(7_200);
    let expected = first.results(office, everything.clone()).await?.into_iter().map(|check| CheckResult { is_imported: true, ..check }).collect::<Vec<_>>();
    assert_eq!(new.results(cellar, everything).await?, expected);
    let minute = Duration::from_mins(1);
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.5".parse()?, 62 * minute, minute, [])?;
    let report = back.evaluate(home, &objective, at(62 * 60), at(62 * 60)).await?;
    assert_eq!(report.measured, Availability { available: 4, failed: 1, unobserved: 57 }, "its own check of the second minute decides");
    Ok(())
}

#[tokio::test]
async fn a_monitor_without_its_file_gets_its_own_checks_back() -> Result<(), Failure> {
    let site = Site::open()?;
    let (lost, again, next) = (site.monitor("lost"), site.monitor("again"), site.monitor("next"));
    let [office, home] = ["office", "home"].map(|location| ProbeIdentity { location, ..PROBE });
    let check = |second, requests| CheckResult { requests, ..CheckResult::probe(at(second), None) };
    lost.record_checks(office, [check(10, 5), check(20, 5)]).await?;
    site.exchange(&lost, "first", &[office], 30).await?;
    again.record_checks(office, [check(20, 9), check(40, 5)]).await?;
    site.exchange(&again, "first", &[office], 50).await?;
    site.exchange(&next, "next", &[home], 60).await?;
    let counted = async |monitor: &MonitoringStore, probe| Ok::<_, Failure>(monitor.results(probe, at(0)..at(60)).await?.iter().map(|check| (check.started, check.requests)).collect::<Vec<_>>());
    let whole = [(at(10), 5), (at(20), 9), (at(40), 5)];
    assert_eq!(counted(&again, office).await?, whole, "a count that grew is not set back");
    assert_eq!(counted(&next, home).await?, whole, "the day it writes next has the former checks in it");
    Ok(())
}

// --- [PEERS]

#[rstest]
#[case::one_that_knows_when_it_began(true, Some(10))]
#[case::each_with_a_beginning_of_its_own(true, None)]
#[case::the_first_is_lost(false, Some(10))]
#[tokio::test]
async fn of_two_monitors_one_tells_the_receiver(#[case] is_first_alive: bool, #[case] since: Option<i64>) -> Result<(), Failure> {
    let (site, inbox) = (Site::open()?, Inbox::default());
    let (receivers, _serving) = inbox.served().await?;
    let receivers = &receivers[..1];
    let (first, second) = (site.monitor("first"), site.monitor("second").with_peer_position(1, Duration::from_mins(1)));
    observe(&second, AlertState::Firing, since, 21, receivers).await?;
    if is_first_alive {
        observe(&first, AlertState::Firing, since, 20, receivers).await?;
        assert_eq!(first.deliver_to(SHOP, receivers, at(22)).await?.accepted, 1);
        site.exchange(&first, "first", &[], 23).await?;
    }
    assert_eq!(second.deliver_to(SHOP, receivers, at(30)).await?.accepted, 0, "the second one leaves the first its time");
    site.exchange(&second, "second", &[], 80).await?;
    second.deliver_to(SHOP, receivers, at(90)).await?;
    observe(&second, AlertState::Clear, None, 100, receivers).await?;
    second.deliver_to(SHOP, receivers, at(200)).await?;
    assert_eq!(inbox.told().into_iter().map(|(_, firing)| firing).collect::<Vec<_>>(), [true, false]);
    Ok(())
}

#[tokio::test]
async fn an_alert_heard_of_waits_its_time_while_this_monitor_evaluates_and_sends_its_own_at_once() -> Result<(), Failure> {
    let (site, inbox) = (Site::open()?, Inbox::default());
    let (receivers, _serving) = inbox.served().await?;
    let (first, second) = (site.monitor("first"), site.monitor("second"));
    observe(&first, AlertState::Firing, Some(10), 20, &receivers).await?;
    site.exchange(&first, "first", &[], 21).await?;
    site.exchange(&second.clone().with_peer_position(1, Duration::from_mins(1)), "second", &[], 22).await?;
    let both = ["cart", "mail"].map(|name| Alert { since: Some(at(10)), ..alert("depth", name, AlertState::Firing) });
    second.observe(SHOP, &evaluation("depth", both), at(30), &receivers).await?;
    let mut told = Vec::new();
    for now in [31, 79, 80] {
        second.deliver_to(SHOP, &receivers, at(now)).await?;
        told.push(["cart", "mail"].map(|asked| inbox.told().iter().filter(|(name, _)| name == asked).count()));
    }
    assert_eq!(told, [[0, 2], [0, 2], [2, 2]], "each time to both receivers");
    let unaccepted = async |now| Ok::<_, Failure>(first.unaccepted(&receivers, Duration::from_mins(1), at(now)).await?.len());
    assert_eq!([unaccepted(79).await?, unaccepted(80).await?], [0, 1], "the monitor that found it counts from the start");
    Ok(())
}

#[tokio::test]
async fn monitors_that_cannot_see_each_other_send_one_notification_twice() -> Result<(), Failure> {
    let (site, inbox) = (Site::open()?, Inbox::default());
    let (receivers, _serving) = inbox.served().await?;
    for (name, second) in [("first", 20), ("second", 25)] {
        let monitor = site.monitor(name);
        observe(&monitor, AlertState::Firing, Some(10), second, &receivers[..1]).await?;
        monitor.deliver_to(SHOP, &receivers, at(30)).await?;
    }
    let keys = inbox.state().keys.clone();
    let [first, second] = &*keys else { return Err("expected two requests".into()) };
    assert_eq!(first, second, "the receiver can tell that both are the same");
    Ok(())
}

// --- [ORDER]

#[tokio::test]
async fn each_state_is_told_once_also_when_a_former_one_arrives_late_or_returns() -> Result<(), Failure> {
    let site = Site::open()?;
    let (source, copy) = (site.monitor("source"), site.monitor("copy"));
    let change = async |severity, second| {
        source.observe(SHOP, &evaluation("depth", [Alert { severity, ..alert("depth", "cart", AlertState::Firing) }]), at(second), &[]).await?;
        site.exchange(&source, "source", &[], second).await
    };
    let severities = async |monitor: &MonitoringStore| Ok::<_, Failure>(occurrences(monitor, true).await?.iter().map(|occurrence| occurrence.severity).collect::<Vec<_>>());
    change(Severity::Warning, 1).await?;
    let former = site.batches().await?;
    change(Severity::Critical, 2).await?;
    for batch in &former {
        site.telemetry.record(batch, at(3), None, &[]).await?;
    }
    let told = site.batches().await?.len();
    site.exchange(&source, "source", &[], 4).await?;
    assert_eq!((site.batches().await?.len(), severities(&source).await?), (told, vec![Severity::Critical]), "the critical state is in the history already");
    change(Severity::Warning, 5).await?;
    site.exchange(&copy, "copy", &[], 6).await?;
    assert_eq!(severities(&copy).await?, [Severity::Warning], "a severity that returns is told again");
    Ok(())
}

#[property_test(config = Config { cases: Config::default().cases / 4, ..Config::default() })]
fn a_store_is_rebuilt_from_its_states_in_any_order(#[strategy = steps()] steps: Vec<Step>, #[strategy = vec(any::<Index>(), 0..8)] order: Vec<Index>) {
    block_on(async {
        let (site, elsewhere, inbox) = (Site::open()?, Site::open()?, Inbox::default());
        let (receivers, _serving) = inbox.served().await?;
        let (source, copy) = (site.monitor("source"), elsewhere.monitor("copy"));
        let mut states = Vec::new();
        for (step, second) in steps.into_iter().zip((1_000..).step_by(1_000)) {
            match step {
                Step::Evaluate(state, severity) => {
                    let evaluated = Alert { severity, ..alert("depth", "cart", state) };
                    source.observe(SHOP, &evaluation("depth", [evaluated]), at(second), &receivers).await?;
                }
                Step::Acknowledge =>
                    for alert in occurrences(&source, true).await? {
                        source.acknowledge_alert(alert.id, at(second)).await?;
                    },
                Step::Deliver(answer) => {
                    inbox.state().answer = answer;
                    source.deliver_to(SHOP, &receivers, at(second)).await?;
                }
            }
            site.exchange(&source, "source", &[], second).await?;
            states.extend(site.batches().await?);
        }
        for batch in order.iter().filter(|_| !states.is_empty()).map(|index| index.get(&states)) {
            elsewhere.telemetry.record(batch, at(20_000), None, &[]).await?;
            elsewhere.exchange(&copy, "copy", &[], 20_000).await?;
        }
        for batch in &states {
            elsewhere.telemetry.record(batch, at(20_000), None, &[]).await?;
        }
        elsewhere.exchange(&copy, "copy", &[], 20_000).await?;
        assert_eq!(known(occurrences(&copy, false).await?), known(occurrences(&source, false).await?));
        Ok(())
    })?;
}
