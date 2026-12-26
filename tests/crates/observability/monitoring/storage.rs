use core::{assert_matches, iter, mem, time::Duration};
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{collections::BTreeMap, io, sync::Arc};

use axum::{Router, body::Bytes, http::HeaderMap};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use proptest::sample::{select, subsequence};
use proptest::strategy::{Just, Strategy};
use proptest::{array::uniform4, collection::vec};
use proptest::{prop_oneof, property_test, test_runner::Config};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Deserializer;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tempfile::TempDir;
use tokio::task::JoinSet;
use zirbana_faults::{ran, unflushed, wire::served};
use zirbana_monitoring::alerts::{Alert, AlertIdentity, Bound, ThresholdRule};
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{self, Check, ProbeIdentity};
use zirbana_monitoring::storage::{Definition, Notification, StoreError, Webhook, WebhookError};
use zirbana_monitoring::{MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::metrics::Instrument;
use zirbana_telemetry::storage::{Sample, StoredSeries};

use crate::Failure;

// --- [FIXTURES] ------------------------------------------------------------------------

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const SHOP: Definition<'static> = Definition { name: "shop", rules: &["availability"], destinations: &["oncall"] };

fn open_store() -> io::Result<(TempDir, MonitoringStore)> {
    let folder = unflushed()?;
    let store = MonitoringStore::new(&folder.path().join("checks.sqlite"));
    Ok((folder, store))
}

fn at(second: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second) }

fn subject(name: &str) -> BTreeMap<String, String> { [("location", "external"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned())).into() }

fn alert(rule: &str, name: &str, firing: Option<bool>) -> Alert<()> { Alert { rule: rule.to_owned(), subject: subject(name), firing, evidence: () } }

fn identity(definition: &str, rule: &str, name: &str) -> AlertIdentity { AlertIdentity { definition: definition.to_owned(), rule: rule.to_owned(), subject: subject(name) } }

fn notification_summary(notification: Notification) -> (AlertIdentity, bool, [Timestamp; 2]) { (notification.alert, notification.firing, [notification.since, notification.through]) }

async fn pending_summaries(store: &MonitoringStore, destination: Option<&str>) -> Result<Vec<(AlertIdentity, bool, [Timestamp; 2])>, StoreError> {
    Ok(store.pending(destination).await?.into_iter().map(|held| notification_summary(held.item)).collect())
}

#[derive(Debug, Default)]
struct ReceiverState {
    answer: StatusCode,
    reason: String,
    keys: Vec<String>,
    notifications: Vec<Notification>,
}

#[derive(Debug, Clone, Default)]
struct Receiver(Arc<Mutex<ReceiverState>>);

impl Receiver {
    fn state(&self) -> MutexGuard<'_, ReceiverState> { self.0.lock() }

    async fn served(&self) -> Result<(Webhook, JoinSet<io::Result<()>>), Failure> {
        let receiver = self.clone();
        let answer = async move |headers: HeaderMap, body: Bytes| {
            let mut held = receiver.state();
            held.keys.extend(headers.get("idempotency-key").and_then(|key| key.to_str().ok()).map(str::to_owned));
            held.notifications.extend(Notification::deserialize(&mut Deserializer::from_slice(&body)));
            (held.answer, held.reason.clone())
        };
        let (endpoint, serving) = served(Router::new().fallback(answer)).await?;
        Ok((Webhook::new(format!("{endpoint}/alerts").parse()?, REQUEST_TIMEOUT)?, serving))
    }
}

const RECEIVERS: [&str; 2] = ["oncall", "archive"];
const ALERTS: [(&str, &str, &str); 4] = [("mail", "page", "cart"), ("shop", "page", "blog"), ("shop", "page", "cart"), ("shop", "ticket", "cart")];

#[derive(Debug, Clone)]
enum Step {
    Evaluate { definition: &'static str, left: Vec<&'static str>, firing: [Option<bool>; 4], destinations: Vec<&'static str>, after: i64 },
    End { definition: &'static str, name: &'static str, after: i64 },
    Deliver(&'static str, Option<u16>),
    Acknowledge(&'static str, usize),
}

#[derive(Debug, Default)]
struct Destination {
    notified_firing: BTreeMap<AlertIdentity, bool>,
    pending: Vec<(AlertIdentity, bool, [Timestamp; 2])>,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let leaving = prop_oneof![3 => Just(Vec::new()), 1 => subsequence(vec!["page", "ticket"], 1..=2)];
    let verdicts = uniform4(select(vec![Some(true), Some(false), None]));
    let (definitions, delays) = (|| select(vec!["shop", "mail"]), || select(vec![-1, 0, 1, 3 * 24 * 60 * 60]));
    let evaluate = (definitions(), leaving, verdicts, subsequence(RECEIVERS.to_vec(), 0..=2), delays());
    let evaluate = evaluate.prop_map(|(definition, left, firing, destinations, after)| Step::Evaluate { definition, left, firing, destinations, after });
    let end = (definitions(), select(vec!["blog", "cart"]), delays()).prop_map(|(definition, name, after)| Step::End { definition, name, after });
    let unsettled = select(vec![None, Some(307), Some(401), Some(404), Some(409), Some(415), Some(429), Some(500), Some(503)]);
    let answers = prop_oneof![1 => Just(Some(204)), 1 => select(vec![Some(400), Some(413), Some(422)]), 2 => unsettled];
    let deliver = (select(RECEIVERS.to_vec()), answers).prop_map(|(name, answer)| Step::Deliver(name, answer));
    let acknowledge = (select(RECEIVERS.to_vec()), 0..4_usize).prop_map(|(name, position)| Step::Acknowledge(name, position));
    vec(prop_oneof![3 => evaluate, 1 => end, 2 => deliver, 1 => acknowledge], 1..14)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config { cases: Config::default().cases / 4, ..Config::default() })]
fn a_destination_is_owed_each_change_of_what_it_was_told_until_it_answers(#[strategy = steps()] steps: Vec<Step>) {
    ran(async {
        let ((_folder, store), receiver) = (open_store()?, Receiver::default());
        let (served, _serving) = receiver.served().await?;
        let unreachable = Webhook::new("http://127.0.0.1:1/alerts".parse()?, REQUEST_TIMEOUT)?;
        let (mut now, mut states) = (at(0), BTreeMap::<AlertIdentity, (bool, [Timestamp; 2])>::new());
        let mut expected_destinations = RECEIVERS.map(|name| (name, Destination::default()));
        for step in &steps {
            match step {
                Step::Evaluate { definition, left, firing, destinations, after } => {
                    now += SignedDuration::from_secs(*after);
                    let own = iter::zip(ALERTS, *firing).filter(|((owner, ..), _)| owner == definition).map(|((_, rule, service), verdict)| (rule, service, verdict));
                    let own = own.collect::<Vec<_>>();
                    let rules = own.iter().map(|(rule, ..)| *rule).filter(|rule| !left.contains(rule)).collect::<Vec<_>>();
                    let alerts = own.iter().filter(|(rule, ..)| rules.contains(rule)).map(|(rule, service, verdict)| alert(rule, service, *verdict));
                    store.record_alerts(&Definition { name: definition, rules: &rules, destinations }, alerts, now).await?;
                    for (rule, service, verdict) in own {
                        let alert = identity(definition, rule, service);
                        let (before, is_stated) = (states.remove(&alert), rules.contains(&rule));
                        let verdict = match before {
                            Some((_, [_, through])) if now < through => None,
                            _ if is_stated => verdict,
                            _ => before.map(|_| false),
                        };
                        let since = before.filter(|(held, _)| verdict == Some(*held)).map_or(now, |(_, [since, _])| since);
                        let Some((is_firing, times)) = verdict.map(|is_firing| (is_firing, [since, now])).or(before) else { continue };
                        for (name, view) in &mut expected_destinations {
                            if view.notified_firing.get(&alert).is_some_and(|told| *told) != is_firing && (!is_firing || destinations.contains(name)) {
                                view.notified_firing.insert(alert.clone(), is_firing);
                                view.pending.push((alert.clone(), is_firing, times));
                            }
                        }
                        states.extend((is_stated || now < times[1]).then_some((alert, (is_firing, times))));
                    }
                }
                Step::End { definition, name, after } => {
                    now += SignedDuration::from_secs(*after);
                    let service = BTreeMap::from([("name".to_owned(), (*name).to_owned())]);
                    let ended = store.end_subject(definition, &service, now).await?;
                    let left = states.extract_if(.., |alert, (_, [_, through])| alert.definition == *definition && alert.subject == subject(name) && *through <= now);
                    let left = left.map(|(alert, _)| alert).collect::<Vec<_>>();
                    assert_eq!(ended, u64::try_from(left.len())?, "alerts ended at {step:?}");
                    for (_, view) in &mut expected_destinations {
                        let told = left.iter().filter(|alert| view.notified_firing.get_mut(*alert).is_some_and(mem::take));
                        view.pending.extend(told.map(|alert| (alert.clone(), false, [now; 2])));
                    }
                }
                Step::Deliver(name, answer) => {
                    receiver.state().answer = answer.map(StatusCode::from_u16).transpose()?.unwrap_or_default();
                    let deliveries = store.deliver(name, answer.map_or(&unreachable, |_| &served)).await?;
                    let arrived = mem::take(&mut receiver.state().notifications).into_iter().map(notification_summary).collect::<Vec<_>>();
                    let outcome = [usize::try_from(deliveries.accepted)?, deliveries.refused.len(), deliveries.failures.len()];
                    for (_, view) in expected_destinations.iter_mut().filter(|(held, _)| held == name) {
                        let (kind, tried) = match answer {
                            Some(204) => (0, mem::take(&mut view.pending)),
                            Some(400 | 413 | 422) => (1, mem::take(&mut view.pending)),
                            Some(409 | 500) => (2, view.pending.iter().unique_by(|held| held.0.clone()).cloned().collect()),
                            _ => (2, view.pending.iter().take(1).cloned().collect()),
                        };
                        let expected = [0, 1, 2].map(|place| if place == kind { tried.len() } else { 0 });
                        assert_eq!((outcome, &arrived), (expected, &answer.map_or_default(|_| tried)), "accepted, refused and failed, and what arrived at {step:?}");
                    }
                }
                Step::Acknowledge(name, position) => {
                    let Some(notification) = store.pending(Some(name)).await?.into_iter().nth(*position) else { continue };
                    store.acknowledge(&notification).await?;
                    for (_, view) in expected_destinations.iter_mut().filter(|(held, _)| held == name) {
                        let mut places = 0..;
                        view.pending.retain(|(alert, ..)| places.next() > Some(*position) || *alert != notification.item.alert);
                    }
                }
            }
            for (name, view) in &expected_destinations {
                assert_eq!(pending_summaries(&store, Some(name)).await?, view.pending, "{name} after {step:?}");
            }
        }
        Ok(())
    })?;
}

#[tokio::test]
async fn a_series_that_left_the_window_is_absent_until_any_release_reports_it() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let stated = Definition { name: "shop", rules: &["silent"], destinations: &["oncall"] };
    let rule = ThresholdRule { name: "silent".to_owned(), bound: Bound::Absent, held: Duration::from_hours(6) };
    let hour = |hour: i64| at(3_600 * hour);
    let series = |sampled: i64| StoredSeries {
        name: "jobs".to_owned(),
        unit: "{job}".to_owned(),
        instrument: Instrument::Gauge,
        resource: BTreeMap::from([("service.name".to_owned(), "mail".into()), ("deployment.id".to_owned(), sampled.into())]),
        attributes: BTreeMap::new(),
        samples: vec![Sample { at: hour(sampled), value: Some(3.0), rate: None }],
    };
    let judged = async |definition: &str, window: &[StoredSeries], now: i64| store.evaluate_series(definition, &rule, window, |sample| sample.value, hour(now)).await;
    assert_eq!(judged(stated.name, &[series(1)], 0).await?, [], "a series is not absent before it is first seen");
    let mut firing = Vec::new();
    for now in 0..=56 {
        let window = [0, 56].into_iter().filter(|sampled| (now - 5..=now).contains(sampled)).map(series).collect::<Vec<_>>();
        let alerts = judged(stated.name, &window, now).await?;
        assert_eq!(judged("mail", &[], now).await?, [], "another definition knows nothing of the subjects of this one");
        assert_matches!(alerts.as_slice(), [alert] if alert.subject.get("metric").is_some_and(|name| name == "jobs"), "hour {now}");
        firing.extend(alerts.iter().filter(|alert| alert.firing == Some(true)).map(|_| now));
        store.record_alerts(&stated, alerts, hour(now)).await?;
    }
    assert_eq!(firing, (6..=55).collect::<Vec<_>>());
    assert_eq!(pending_summaries(&store, None).await?.into_iter().map(|(_, is_firing, _)| is_firing).collect::<Vec<_>>(), [true, false]);

    store.record_alerts(&stated, judged(stated.name, &[], 62).await?, hour(62)).await?;
    let mail = BTreeMap::from([("service.name".to_owned(), "mail".to_owned())]);
    assert_eq!(store.end_subject(stated.name, &mail, hour(63)).await?, 1);
    assert_eq!(judged(stated.name, &[], 64).await?, [], "a subject that was ended is forgotten");
    assert_eq!(pending_summaries(&store, None).await?.into_iter().map(|(_, is_firing, _)| is_firing).collect::<Vec<_>>(), [true, false, true, false]);
    Ok(())
}

#[tokio::test]
async fn an_incident_continues_in_a_file_whose_alert_table_an_earlier_release_declared() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let path = folder.path().join("checks.sqlite");
    assert_eq!(pending_summaries(&store, None).await?, []);
    assert!(!fs_err::exists(&path)?, "reading a store that is absent creates none");
    let began = at(-24) + SignedDuration::from_nanos(5);
    store.record_alerts(&SHOP, [alert("availability", "cart", Some(true))], began).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path)).await?;
    sqlx::raw_sql("ALTER TABLE monitoring_alert ADD COLUMN note TEXT").execute(&mut file).await?;
    let reopened = MonitoringStore::new(&path);
    let cart = identity("shop", "availability", "cart");
    assert_eq!(pending_summaries(&reopened, None).await?, [(cart.clone(), true, [began; 2])], "the notification queued before is read");
    reopened.record_alerts(&SHOP, [alert("availability", "cart", Some(false))], at(25)).await?;
    assert_eq!(pending_summaries(&reopened, None).await?, [(cart.clone(), true, [began; 2]), (cart, false, [at(25); 2])]);
    Ok(())
}

#[tokio::test]
async fn a_refusal_is_named_with_its_reason_though_the_store_fails_after_it() -> Result<(), Failure> {
    let ((folder, store), receiver) = (open_store()?, Receiver::default());
    let (webhook, _serving) = receiver.served().await?;
    receiver.state().answer = StatusCode::BAD_REQUEST;
    receiver.state().reason = "evidence is too deep. ".repeat(1_000_000);
    store.record_alerts(&SHOP, [alert("availability", "cart", Some(true))], at(24)).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("checks.sqlite"))).await?;
    sqlx::raw_sql("CREATE TRIGGER failing BEFORE UPDATE OF settled ON delivery BEGIN SELECT RAISE(ABORT, 'disk full'); END").execute(&mut file).await?;
    let deliveries = store.deliver("oncall", &webhook).await?;
    assert_matches!(&*deliveries.refused, [(cart, WebhookError::Status { reason: Some(reason),
        .. })] if cart.rule == "availability" && reason.starts_with("evidence is too deep.") && reason.len() < 65_536);
    assert_matches!(&*deliveries.failures, [(_, WebhookError::Store(_))]);
    assert_eq!(pending_summaries(&store, None).await?.len(), 1, "the next delivery asks again");
    Ok(())
}

#[tokio::test]
async fn a_repeated_notification_carries_the_key_of_the_first() -> Result<(), Failure> {
    let ((_folder, store), receiver) = (open_store()?, Receiver::default());
    let (webhook, _serving) = receiver.served().await?;
    for (firing, second) in [(true, 24), (false, 25)] {
        store.record_alerts(&SHOP, [alert("availability", "cart", Some(firing))], at(second)).await?;
    }
    let owed = store.pending(None).await?.into_iter().map(|held| held.item.delivery).collect::<Vec<_>>();
    receiver.state().answer = StatusCode::SERVICE_UNAVAILABLE;
    store.deliver("oncall", &webhook).await?;
    receiver.state().answer = StatusCode::OK;
    let (one, other) = tokio::join!(store.deliver("oncall", &webhook), store.deliver("oncall", &webhook));
    assert!(one?.failures.is_empty() && other?.failures.is_empty());
    let ReceiverState { keys, notifications, .. } = mem::take(&mut *receiver.state());
    assert_eq!(keys, notifications.iter().map(|held| held.delivery.clone()).collect::<Vec<_>>(), "the header names the notification");
    assert_eq!((keys.first(), keys.iter().unique().collect::<Vec<_>>()), (owed.first(), owed.iter().collect()), "the one whose answer was lost comes first and again");
    assert!(notifications.last().is_some_and(|held| !held.firing) && store.pending(None).await?.is_empty(), "the end is told last");
    Ok(())
}

#[tokio::test]
async fn checks_leave_with_their_age_unless_a_firing_alert_covers_them() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    store.retain(Duration::from_secs(60)).await?;
    let [cart, mail, ship] = ["cart", "mail", "ship"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let record = async |probe, second| store.record_check(&Check { probe, endpoint: String::new(), started: at(second), .. }).await;
    for (probe, second) in [(cart, 10), (cart, 20), (mail, 20)] {
        record(probe, second).await?;
    }
    store.record_alerts(&SHOP, [Alert { rule: "availability".to_owned(), subject: cart.into(), firing: Some(true), evidence: () }], at(15)).await?;
    record(ship, 100).await?;
    let everything = Timestamp::UNIX_EPOCH..at(200);
    let held = async |probe| Ok::<_, Failure>(store.results(probe, everything.clone()).await?.iter().map(|check| check.started.as_second()).collect::<Vec<_>>());
    assert_eq!((held(cart).await?, held(mail).await?, held(ship).await?), (vec![20], vec![], vec![100]));
    record(mail, 110).await?;
    assert_eq!((held(cart).await?, held(mail).await?), (vec![20], vec![110]), "a probe that returns starts over");
    Ok(())
}

#[tokio::test]
async fn an_objective_over_stored_checks_reads_the_checks_of_its_probe_alone() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let [cart, mail] = ["cart", "mail"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let minute = Duration::from_mins(1);
    let end = at(600);
    for (probe, second, failure) in [(cart, 480, None), (cart, 481, Some("503")), (cart, 540, None), (mail, 420, None), (cart, 600, Some("late"))] {
        let failure = failure.map(|kind: &str| probes::Failure { kind: kind.to_owned(), message: String::new() });
        store.record_check(&Check { probe, endpoint: String::new(), started: at(second), failure, .. }).await?;
    }
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.5".parse()?, 3 * minute, minute, [])?;
    let report = store.evaluate(cart, &objective, end, end).await?;
    assert_eq!((report.measured, report.met), (Availability { available: 1, failed: 1, unobserved: 1 }, None));

    store.retain(2 * minute).await?;
    assert_matches!(store.evaluate(cart, &objective, end, end).await, Err(StoreError::Query(_)), "the window reaches past what the store keeps");
    assert_matches!(store.evaluate(cart, &objective, at(601), end).await, Err(StoreError::Query(_)), "the end lies ahead");
    Ok(())
}
