use core::{fmt::Debug, iter, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use proptest::sample::{Index, select};
use proptest::strategy::{Just, Strategy};
use proptest::{array::uniform2, collection::vec, prelude::any};
use proptest::{prop_oneof, property_test, test_runner::Config};
use rstest::rstest;
use zirbana_faults::block_on;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Alert, AlertIdentity, AlertState, DeliveryState, Evaluation, Notification, Occurrence, Peers, Receiver, Severity};
use zirbana_monitoring::probes::{CheckResult, FailureKind, ProbeIdentity};
use zirbana_monitoring::storage::StoreError;
use zirbana_telemetry::storage::{BatchFilter, Query};
use zirbana_telemetry::{Batch, Signal};

use crate::rules::{gauge, metric};
use crate::{Answer, ENDED, Event, FIRING, Failure, Monitor, PROBE, REFUSED, SHOP, Site, TAKEN, Transport, UNCONFIRMED, WEB, alert, at, evaluation, silence, subject};

// --- [TYPES] ---------------------------------------------------------------------------

type Arrivals = BTreeMap<AlertIdentity, Vec<(i64, bool, Option<usize>)>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrangement {
    Together,
    Apart { skew: i64 },
    InTurn,
    Forwarded,
}

impl Arrangement {
    const fn is_delayed(self) -> bool { matches!(self, Self::Together | Self::Apart { .. }) }
}

#[derive(Debug, Clone)]
struct History {
    arrangement: Arrangement,
    readings: Vec<[(AlertState, Severity); 2]>,
    silenced: (usize, i64),
    busy: usize,
    lost: usize,
}

impl History {
    async fn told(&self, is_alone: bool) -> Result<(Vec<(i64, Notification)>, Vec<Batch>), Failure> {
        const TURN: Duration = Duration::from_secs(59);
        let site = Site::open(Transport::Webhook).await?;
        let skew = if let Arrangement::Apart { skew } = self.arrangement { skew } else { 0 };
        let (delay, wait) = if self.arrangement.is_delayed() { (TURN, Duration::ZERO) } else { (Duration::ZERO, TURN) };
        let (first, second) = ((site.monitor("first"), site.receiver.clone(), 0), (site.monitor("second"), site.receiver.clone().with_delay(delay), skew));
        let prober = site.monitor("prober");
        let (mut told, mut states, mut published, mut since) = (Vec::new(), Vec::new(), 0, [None; 2]);
        for step in 0..self.readings.len() + 7 {
            let now = 100 + 20 * i64::try_from(step)?;
            let living = if is_alone { vec![&first] } else { iter::once(&first).filter(|_| step < self.lost).chain([&second]).collect() };
            let reading = self.readings.get(step).or_else(|| self.readings.last()).ok_or("no reading was drawn")?;
            let alerts = iter::zip(["cart", "mail"], iter::zip(reading, &mut since)).map(|(name, (&(state, severity), began))| {
                *began = (state != AlertState::Clear).then(|| began.unwrap_or(at(now)));
                Alert { severity, since: began.filter(|_| self.arrangement == Arrangement::Together), ..alert("depth", name, state) }
            });
            let evaluated = evaluation(WEB, now, "depth", alerts);
            let exchange = async |place: usize, (monitor, receiver, _): &(Monitor<'_>, Receiver, i64)| {
                let receivers = if place == 0 { slice::from_ref(receiver) } else { &[] };
                monitor.store.exchange(&Peers { receivers, wait, ..site.peers() }, at(now)).await
            };
            if self.arrangement == Arrangement::Forwarded {
                prober.store.forward(&evaluated).await?;
                prober.store.exchange(&Peers { definitions: &[], ..site.peers() }, at(now)).await?;
                for (place, monitor) in living.iter().copied().enumerate() {
                    exchange(place, monitor).await?;
                }
            } else {
                let judging = if self.arrangement == Arrangement::InTurn { 1 } else { living.len() };
                for (monitor, receiver, skew) in living.iter().take(judging) {
                    monitor.store.observe(&Evaluation { through: at(now + skew), ..evaluated.clone() }, slice::from_ref(receiver)).await?;
                }
            }
            if let Some((monitor, ..)) = living.first().filter(|_| self.silenced.0 == step && step < self.lost) {
                monitor.store.silence(&silence(now - 1, now + 20 * self.silenced.1 - 10)).await?;
            }
            site.inbox.state().answer = if (self.lost.saturating_sub(self.busy)..self.lost).contains(&step) { Answer::Later } else { Answer::Taken };
            for (monitor, receiver, _) in living.iter().rev() {
                monitor.store.deliver_to(SHOP, receiver, at(now)).await?;
            }
            told.extend(site.inbox.notifications().into_iter().map(|sent| (now, sent)));
            if let [first, second] = living[..] {
                for (place, monitor) in [(0, first), (1, second), (0, first)] {
                    exchange(place, monitor).await?;
                }
                assert_eq!(known(first.0.occurrences(false).await?), known(second.0.occurrences(false).await?), "what each monitor knows at {now}");
                let logs = Query { after: Some(published), ..Query::from(BatchFilter { signal: Some(Signal::Logs), ..BatchFilter::default() }) };
                let page = site.telemetry.read(&logs, at(now)).await?;
                published = page.after;
                states.extend(page.records.into_iter().map(|stored| stored.batch).filter(|_| self.arrangement != Arrangement::Forwarded));
            }
        }
        Ok((told, states))
    }

    fn arrivals(&self, told: Vec<(i64, Notification)>, delay: impl Fn(Timestamp, &Notification) -> i64) -> Arrivals {
        let requests = told.into_iter().fold(BTreeMap::<_, Vec<_>>::new(), |mut requests, (second, sent)| {
            let arrival = second + delay(at(second), &sent);
            requests.entry(sent.alert).or_default().push((arrival, sent.firing, sent.delivery));
            requests
        });
        let is_apart = matches!(self.arrangement, Arrangement::Apart { .. });
        let arrivals = requests.into_iter().map(|(alert, sent)| {
            let arrived = sent.iter().scan(i64::MIN, |latest, (arrival, firing, delivery)| {
                *latest = (*latest).max(*arrival);
                Some((*latest, *firing, sent.iter().position(|(.., earlier)| earlier == delivery).filter(|_| !is_apart)))
            });
            (alert, arrived.collect())
        });
        arrivals.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn known(alerts: Vec<Occurrence>) -> impl Debug + PartialEq {
    let alerts = alerts.into_iter().map(|occurrence| {
        let deliveries = occurrence.deliveries().map(|delivery| (delivery.id, (delivery.state, delivery.in_doubt, delivery.withheld.is_some())));
        let ended = (!occurrence.is_open()).then_some(occurrence.through);
        (occurrence.id, (occurrence.severity, occurrence.opened, ended, occurrence.acknowledged, deliveries.collect::<BTreeMap<_, _>>()))
    });
    alerts.collect::<BTreeMap<_, _>>()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn histories() -> impl Strategy<Value = History> {
    let state = prop_oneof![3 => Just(AlertState::Clear), 1 => Just(AlertState::Undetermined), 4 => Just(AlertState::Firing)];
    let readings = vec(uniform2((state, select(vec![Severity::Warning, Severity::Critical]))), 4..=8);
    readings.prop_flat_map(|readings| {
        let arrangements = [Arrangement::Together, Arrangement::Apart { skew: 1 }, Arrangement::Apart { skew: -1 }, Arrangement::InTurn, Arrangement::Forwarded];
        let steps = readings.len();
        let drawn = (select(arrangements.to_vec()), Just(readings), (0..steps, 0..=3_i64), 0..=2_usize, 0..=steps);
        drawn.prop_map(|(arrangement, readings, silenced, busy, lost)| History { arrangement, readings, silenced, busy, lost })
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ALERTS]

#[property_test(config = Config { cases: Config::default().cases / 4, ..Config::default() })]
fn two_monitors_tell_what_one_alone_would_have_told_and_know_the_same_in_any_order(#[strategy = histories()] history: History, #[strategy = vec(any::<Index>(), 0..6)] order: Vec<Index>) {
    block_on(async {
        let (alone, _) = Box::pin(history.told(true)).await?;
        let (told, states) = Box::pin(history.told(false)).await?;
        let lost = at(100 + 20 * i64::try_from(history.lost)?);
        let turn = |second: Timestamp, sent: &Notification| if second >= lost && (history.arrangement.is_delayed() || sent.through < lost) { 60 } else { 0 };
        let changes = |place: usize| history.readings.iter().map(move |reading| reading[place].0).filter(|state| *state != AlertState::Undetermined).map(|state| state == AlertState::Firing).dedup();
        let heard = |name| alone.iter().filter(move |(_, sent)| sent.alert.subject == subject(name)).map(|(_, sent)| (sent.delivery, sent.firing)).dedup().map(|(_, firing)| firing);
        for (place, name) in [(0, "cart"), (1, "mail")].into_iter().filter(|_| history.silenced.1 == 0) {
            assert_eq!(heard(name).collect::<Vec<_>>(), changes(place).skip_while(|firing| !firing).collect::<Vec<_>>(), "what one monitor tells of {name} without a silence");
        }
        assert_eq!(history.arrivals(told, |_, _| 0), history.arrivals(alone, turn), "each request, whose delivery it repeats, and when its sender's turn came");

        let (one, all) = (Site::open(Transport::Webhook).await?, Site::open(Transport::Webhook).await?);
        let (rebuilt, whole) = (one.monitor("rebuilt"), all.monitor("whole"));
        for batch in order.iter().filter(|_| !states.is_empty()).map(|index| index.get(&states)) {
            one.telemetry.record(batch, at(20_000), None).await?;
            rebuilt.store.exchange(&one.peers(), at(20_000)).await?;
        }
        for (site, monitor) in [(&one, &rebuilt), (&all, &whole)] {
            for batch in &states {
                site.telemetry.record(batch, at(20_000), None).await?;
            }
            monitor.store.exchange(&site.peers(), at(20_000)).await?;
        }
        assert_eq!(known(rebuilt.occurrences(false).await?), known(whole.occurrences(false).await?), "the order of what was published makes no difference");
        Ok(())
    })?;
}

#[rstest]
#[case::an_end_is_final(&[(30, ENDED)], &[(40, FIRING)], (Some(30), None, DeliveryState::Pending, false))]
#[case::the_first_end(&[(40, ENDED)], &[(30, ENDED)], (Some(30), None, DeliveryState::Pending, false))]
#[case::the_first_acknowledgement(&[(40, Event::Acknowledgement)], &[(30, Event::Acknowledgement)], (None, Some(30), DeliveryState::Pending, false))]
#[case::a_receipt_over_later_attempts(&[(10, TAKEN)], &[(10, UNCONFIRMED), (20, UNCONFIRMED)], (None, None, DeliveryState::Accepted, false))]
#[case::a_doubt_over_later_attempts(&[(10, UNCONFIRMED)], &[(10, Event::Delivery(Answer::Later)), (70, REFUSED)], (None, None, DeliveryState::Refused, true))]
#[tokio::test]
async fn monitors_that_lost_each_other_agree_on_what_counts(
    #[case] one: &[(i64, Event)],
    #[case] other: &[(i64, Event)],
    #[case] agreed: (Option<i64>, Option<i64>, DeliveryState, bool),
) -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let monitors = [site.monitor("one"), site.monitor("other")];
    let exchange = async |second| {
        for Monitor { store, .. } in monitors.iter().chain(&monitors) {
            store.exchange(&site.peers(), at(second)).await?;
        }
        Ok::<_, StoreError>(())
    };
    monitors[0].play(&[(1, FIRING)]).await?;
    exchange(2).await?;
    for (monitor, events) in iter::zip(&monitors, [one, other]) {
        monitor.play(events).await?;
    }
    exchange(80).await?;
    for monitor in &monitors {
        let occurrence = monitor.occurrences(false).await?.into_iter().exactly_one().map_err(|_| "expected one alert")?;
        let ended = (!occurrence.is_open()).then_some(occurrence.through);
        let delivery = occurrence.deliveries().next().ok_or("nobody is told")?;
        assert_eq!((ended, occurrence.acknowledged, delivery.state, delivery.in_doubt), (agreed.0.map(at), agreed.1.map(at), agreed.2, agreed.3));
    }
    Ok(())
}

// --- [SERIES]

#[tokio::test]
async fn a_monitor_that_takes_over_knows_which_series_fell_silent() -> Result<(), Failure> {
    let (site, elsewhere, hour) = (Site::open(Transport::Webhook).await?, Site::open(Transport::Webhook).await?, 3_600);
    let (lost, next, silent) = (site.monitor("lost"), site.monitor("next"), [metric("silent=absent:6h", "jobs")?]);
    gauge(&site.telemetry, 1, &[(hour, 3)]).await?;
    let (seen, _) = lost.store.evaluate_metrics(WEB, &silent, &site.telemetry, BTreeSet::new(), at(hour)).await?;
    lost.store.observe(&seen, &[]).await?;
    for monitor in [&lost, &next] {
        monitor.store.exchange(&site.peers(), at(2 * hour)).await?;
    }
    let (missing, _) = next.store.evaluate_metrics(WEB, &silent, &elsewhere.telemetry, BTreeSet::new(), at(9 * hour)).await?;
    assert_eq!(missing.alerts.iter().map(|alert| (alert.state, alert.since)).collect::<Vec<_>>(), [(AlertState::Firing, Some(at(hour)))]);
    Ok(())
}

// --- [CHECKS]

#[property_test(config = Config { cases: Config::default().cases / 4, ..Config::default() })]
fn each_location_has_the_checks_of_all_and_prefers_its_own_also_after_it_lost_its_file(#[strategy = vec((0..2_usize, 1..4_u64, 0..2_u64, any::<bool>()), 1..12)] steps: Vec<(usize, u64, u64, bool)>) {
    block_on(async {
        const HOUR: i64 = 3_600;
        let site = Site::open(Transport::Webhook).await?;
        let locations = ["office", "home", "cellar"].map(|location| ProbeIdentity { location, ..PROBE });
        let mut stores = ["office", "home", "cellar"].map(|name| site.monitor(name).store);
        let exchange = async |store: &MonitoringStore, probe: ProbeIdentity<'static>, second| store.exchange(&Peers { probes: &[probe], ..site.peers() }, at(second)).await;
        let (end, mut recorded) = (9 * HOUR * i64::try_from(steps.len())?, Vec::new());
        for (index, (place, requests, failed, is_lost)) in (0..).zip(steps) {
            let started = 9 * HOUR * (index / 2);
            if is_lost {
                stores[place] = site.monitor(&format!("{place} from step {index}")).store;
            }
            let check = CheckResult { requests, failed, ..CheckResult::probe(at(started), (failed > 0).then_some(FailureKind::Timeout)) };
            stores[place].record_checks(locations[place], [check]).await?;
            exchange(&stores[place], locations[place], started + HOUR + 2 * HOUR * i64::from(index & 1 == 1)).await?;
            recorded.push((place, check));
        }
        for (place, (store, probe)) in iter::zip(&stores, locations).enumerate() {
            exchange(store, probe, end).await?;
            let checks = recorded.iter().map(|(measured, check)| (check.started, (*measured == place, check.requests, check.failed, *check)));
            let expected = checks.into_grouping_map().max_by_key(|_, (is_own, requests, failed, _)| (*is_own, *requests, *failed)).into_iter().sorted_by_key(|(started, _)| *started);
            let expected = expected.map(|(_, (is_own, .., check))| CheckResult { is_imported: !is_own, ..check }).collect::<Vec<_>>();
            let latest = expected.last().map(|check| check.started);
            assert_eq!((store.latest_check(probe).await?, store.results(probe, at(0)..at(end)).await?), (latest, expected), "at {}", probe.location);
        }
        let days = recorded.iter().map(|(place, check)| (place, check.started.as_second().div_euclid(24 * HOUR))).unique().count();
        let logs = Query::from(BatchFilter { signal: Some(Signal::Logs), ..BatchFilter::default() });
        assert_eq!(site.telemetry.read(&Query { after: Some(0), ..logs }, at(end)).await?.records.len(), days, "one record for each day of a location, with its own checks alone");
        Ok(())
    })?;
}
