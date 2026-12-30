use core::{assert_matches, iter, mem, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use proptest::sample::{select, subsequence};
use proptest::strategy::{Just, Strategy};
use proptest::{array::uniform4, collection::vec};
use proptest::{prop_oneof, property_test, test_runner::Config};
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::json;
use zirbana_faults::block_on;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, DeliveryState, Evaluation};
use zirbana_monitoring::objectives::Availability;
use zirbana_monitoring::probes::{CheckResult, FailureKind, ProbeIdentity};
use zirbana_monitoring::storage::StoreError;
use zirbana_monitoring::thresholds::{MetricRule, Reading};
use zirbana_monitoring::{MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::{Batch, Protocol, ServiceIdentity, Signal, TelemetryStore};

use crate::{Failure, Inbox, PROBE, SHOP, alert, at, availability, evaluation, identity, occurrences, open_store, subject};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) async fn gauge(telemetry: &TelemetryStore, deployment: i64, samples: &[(i64, f64)]) -> Result<(), Failure> {
    let points = samples.iter().map(|(second, value)| json!({ "timeUnixNano": (second * 1_000_000_000).to_string(), "asDouble": value })).collect::<Vec<_>>();
    let resource = json!({ "attributes": [{ "key": "service.name", "value": { "stringValue": "mail" } }, { "key": "deployment.id", "value": { "intValue": deployment.to_string() } }] });
    let request = json!({ "resourceMetrics": [{ "resource": resource, "scopeMetrics": [{ "metrics": [{ "name": "jobs", "unit": "{job}", "gauge": { "dataPoints": points } }] }] }] });
    let batch = Batch::decode(Signal::Metrics, Protocol::HttpJson, &serde_json::to_vec(&request)?)?;
    let received = samples.iter().map(|(second, _)| at(*second)).max().unwrap_or(Timestamp::UNIX_EPOCH);
    telemetry.record(&batch, received, None, &[]).await?;
    Ok(())
}

async fn pending(store: &MonitoringStore) -> Result<Vec<bool>, StoreError> {
    let recipients = occurrences(store, false).await?.into_iter().flat_map(|occurrence| occurrence.recipients);
    let deliveries = recipients.flat_map(|recipient| recipient.deliveries().map(|(firing, delivery)| (firing, delivery.state.clone())).collect::<Vec<_>>());
    Ok(deliveries.filter(|(_, state)| matches!(state, DeliveryState::Pending { .. })).map(|(firing, _)| firing).collect())
}

const ALERTS: [(&str, &str, &str); 4] = [("mail", "page", "cart"), ("shop", "page", "blog"), ("shop", "page", "cart"), ("shop", "ticket", "cart")];

#[derive(Debug, Clone)]
enum Step {
    Evaluate { definition: &'static str, left: Vec<&'static str>, states: [AlertState; 4], destinations: usize, after: i64 },
    End { definition: &'static str, name: &'static str, after: i64 },
    Deliver { definition: &'static str, destination: usize },
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let leaving = prop_oneof![3 => Just(Vec::new()), 1 => subsequence(vec!["page", "ticket"], 1..=2)];
    let (definitions, delays) = (|| select(vec!["shop", "mail"]), || select(vec![-1, 0, 1, 3 * 24 * 60 * 60]));
    let evaluate = (definitions(), leaving, uniform4(select(vec![AlertState::Firing, AlertState::Clear, AlertState::Undetermined])), 0..=2_usize, delays());
    let evaluate = evaluate.prop_map(|(definition, left, states, destinations, after)| Step::Evaluate { definition, left, states, destinations, after });
    let end = (definitions(), select(vec!["blog", "cart"]), delays()).prop_map(|(definition, name, after)| Step::End { definition, name, after });
    let deliver = (definitions(), 0..2_usize).prop_map(|(definition, destination)| Step::Deliver { definition, destination });
    vec(prop_oneof![3 => evaluate, 1 => end, 2 => deliver], 1..14)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OBSERVATIONS]

#[property_test(config = Config { cases: Config::default().cases / 4, ..Config::default() })]
fn a_destination_is_owed_each_change_of_what_it_was_told_until_it_answers(#[strategy = steps()] steps: Vec<Step>) {
    block_on(async {
        let ((_folder, store), inbox) = (open_store()?, Inbox::default());
        let (receivers, _serving) = inbox.served().await?;
        let (mut now, mut epochs) = (at(0), BTreeMap::new());
        let mut active = BTreeSet::new();
        let mut owed = Vec::new();
        for step in steps {
            match step {
                Step::Evaluate { definition, left, states, destinations, after } => {
                    now += SignedDuration::from_secs(after);
                    let own = iter::zip(ALERTS, states).filter(|((owner, ..), _)| *owner == definition).collect::<Vec<_>>();
                    let rules = own.iter().filter(|((_, rule, _), _)| !left.contains(rule)).map(|((_, rule, _), _)| (*rule).to_owned()).collect::<BTreeSet<_>>();
                    let alerts = own.iter().filter(|((_, rule, _), _)| rules.contains(*rule)).map(|((_, rule, service), state)| alert(rule, service, *state)).collect();
                    let selected = receivers.get(..destinations).ok_or("destination count")?;
                    store.observe(definition, &Evaluation { rules, alerts, coverage: Coverage::default() }, now, selected).await?;
                    if epochs.get(definition).is_some_and(|last| *last >= now) {
                        continue;
                    }
                    epochs.insert(definition, now);
                    for ((_, rule, service), state) in own {
                        let alert = identity(definition, rule, service);
                        for (index, receiver) in receivers.iter().enumerate() {
                            let key = (receiver.name(), alert.clone());
                            let changed = match state {
                                _ if left.contains(&rule) => active.remove(&key).then_some(false),
                                AlertState::Clear => active.remove(&key).then_some(false),
                                AlertState::Firing if index < destinations => active.insert(key.clone()).then_some(true),
                                AlertState::Firing | AlertState::Undetermined => None,
                            };
                            owed.extend(changed.map(|notified| (key, notified)));
                        }
                    }
                }
                Step::End { definition, name, after } => {
                    now += SignedDuration::from_secs(after);
                    let service = BTreeMap::from([("name".to_owned(), name.to_owned())]);
                    store.end_subject(definition, &service, now).await?;
                    if epochs.get(definition).is_none_or(|last| *last <= now) {
                        let left = active.extract_if(.., |(_, alert)| alert.definition == definition && alert.subject == subject(name));
                        owed.extend(left.map(|key| (key, false)));
                    }
                }
                Step::Deliver { definition, destination } => {
                    let receiver = receivers.get(destination).ok_or("destination index")?;
                    let delivered = store.deliver_to(definition, core::slice::from_ref(receiver), at(10_000_000)).await?;
                    let arrived = mem::take(&mut inbox.state().notifications)
                        .into_iter()
                        .map(|notification| (notification.alert, notification.firing))
                        .sorted_by(|left, right| left.0.cmp(&right.0))
                        .collect::<Vec<_>>();
                    let expected = owed
                        .extract_if(.., |((name, alert), _)| *name == receiver.name() && alert.definition == definition)
                        .map(|((_, alert), firing)| (alert, firing))
                        .sorted_by(|left, right| left.0.cmp(&right.0))
                        .collect::<Vec<_>>();
                    assert_eq!(usize::try_from(delivered.accepted)?, expected.len());
                    assert_eq!(arrived, expected);
                }
            }
            assert_eq!(pending(&store).await?.len(), owed.len());
        }
        Ok(())
    })?;
}

#[tokio::test]
async fn only_the_latest_complete_queue_scan_can_recover_missing_jobs() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let scan = async |jobs: core::ops::Range<u32>, coverage, second| {
        let alerts = jobs.map(|id| alert("dead", &id.to_string(), AlertState::Firing));
        store.observe(SHOP, &Evaluation { coverage, ..evaluation("dead", alerts) }, at(second), &[]).await
    };
    scan(0..100, Coverage::Continued, 1).await?;
    scan(100..102, Coverage::Continued, 1).await?;
    scan(101..102, Coverage::Continued, 2).await?;
    scan(0..0, Coverage::default(), 1).await?;
    let active = async || occurrences(&store, true).await;
    assert_eq!(active().await?.len(), 102);
    scan(0..0, Coverage::default(), 2).await?;
    scan(0..2, Coverage::Continued, 2).await?;
    scan(2..3, Coverage::Continued, 1).await?;
    let open = active().await?;
    assert_matches!(open.as_slice(), [occurrence] if occurrence.alert == identity(SHOP, "dead", "101") && occurrence.opened == at(1) && occurrence.through == at(2));
    Ok(())
}

#[tokio::test]
async fn only_alerts_of_unread_sources_wait_for_a_later_evaluation() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let address = |address: &str| BTreeMap::from([("address".to_owned(), address.to_owned())]);
    let drift = |name: &str, state| Alert { subject: address(name).into_iter().chain(subject("agent")).collect(), ..alert("drift", name, state) };
    let unread = |unread: BTreeMap<String, String>, alerts: Vec<Alert<()>>| Evaluation { coverage: Coverage::Except([unread].into()), ..evaluation("drift", alerts) };
    let states =
        async || Ok::<_, StoreError>(occurrences(&store, false).await?.into_iter().filter_map(|alert| Some((alert.alert.subject.get("address")?.clone(), alert.state))).collect::<BTreeMap<_, _>>());
    let expected =
        |edge, web| BTreeMap::from([("machine:edge", edge), ("machine:edge/ingress", edge), ("machine:edge2", web), ("machine:web", web)].map(|(address, state)| (address.to_owned(), state)));
    let machines = ["machine:edge", "machine:edge/ingress", "machine:edge2", "machine:web"];

    store.observe(SHOP, &evaluation("drift", machines.map(|name| drift(name, AlertState::Firing))), at(1), &[]).await?;
    store.observe(SHOP, &unread(address("machine:edge"), machines.iter().take(3).map(|name| drift(name, AlertState::Clear)).collect()), at(2), &[]).await?;
    assert_eq!(states().await?, expected(AlertState::Undetermined, AlertState::Clear), "a source that nobody read decides nothing, also where a rule found it clear");
    store.observe(SHOP, &unread(BTreeMap::new(), Vec::new()), at(3), &[]).await?;
    assert_eq!(states().await?, expected(AlertState::Undetermined, AlertState::Clear), "a source without labels stands for every alert");
    store.observe(SHOP, &evaluation::<()>("drift", []), at(4), &[]).await?;
    assert_eq!(states().await?, expected(AlertState::Clear, AlertState::Clear));
    Ok(())
}

#[tokio::test]
async fn alerts_of_a_definition_nobody_keeps_recover_with_what_lies_below_it() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    for definition in ["shop/web/metrics", "shop/web/objectives/pages", "shop/website", "shop/db"] {
        store.observe(definition, &availability(AlertState::Firing), at(1), &[]).await?;
    }
    store.retain_definitions("shop/web", &["shop/web/objectives".to_owned()].into(), at(2)).await?;
    let open = occurrences(&store, true).await?.into_iter().map(|occurrence| occurrence.alert.definition).collect::<BTreeSet<_>>();
    assert_eq!(open, ["shop/db", "shop/web/objectives/pages", "shop/website"].map(str::to_owned).into());
    Ok(())
}

#[tokio::test]
async fn a_recovered_alert_leaves_with_its_age_once_its_receiver_answered() -> Result<(), Failure> {
    let ((_folder, store), inbox) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = inbox.served().await?;
    let receivers = &[oncall];
    store.retain_alerts(Duration::from_mins(1)).await?;
    for (state, second) in [(AlertState::Firing, 1), (AlertState::Clear, 2), (AlertState::Clear, 100)] {
        store.observe(SHOP, &availability(state), at(second), receivers).await?;
    }
    let owed = occurrences(&store, false).await?.len();
    let delivered = store.deliver_to(SHOP, receivers, at(100)).await?;
    store.observe(SHOP, &availability(AlertState::Clear), at(101), receivers).await?;
    assert_eq!((owed, delivered.accepted, occurrences(&store, false).await?.len()), (1, 2, 0));
    Ok(())
}

// --- [METRICS]

#[tokio::test]
async fn missing_samples_cannot_end_an_active_limit_after_a_complete_scrape() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
    gauge(&telemetry, 1, &[(1, 12.0), (11, 1.0)]).await?;
    let metric = MetricRule { rule: "depth=above:5:0s:3s".parse()?, metric: "jobs".to_owned(), .. };
    let mut states = Vec::new();
    for second in [1, 10, 11] {
        let alerts = store.evaluate_metric(SHOP, &metric, &telemetry, &ServiceIdentity::default(), at(second), at(100)).await?;
        store.observe(SHOP, &evaluation("depth", alerts), at(second), &[]).await?;
        states.extend(occurrences(&store, false).await?.into_iter().map(|occurrence| (occurrence.opened, occurrence.state, occurrence.through)));
    }
    assert_eq!(states, [(at(1), AlertState::Firing, at(1)), (at(1), AlertState::Undetermined, at(10)), (at(1), AlertState::Clear, at(11))]);
    Ok(())
}

#[tokio::test]
async fn a_series_that_left_the_window_is_absent_until_any_release_reports_it() -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
    let ([oncall, _], _serving) = Inbox::default().served().await?;
    let receivers = &[oncall];
    let metric = MetricRule { rule: "silent=absent:6h".parse()?, metric: "jobs".to_owned(), .. };
    let hour = |hour: i64| 3_600 * hour;
    let evaluate = async |now: i64| store.evaluate_metric(SHOP, &metric, &telemetry, &ServiceIdentity::default(), at(hour(now)), at(hour(now))).await;
    assert_matches!(evaluate(1).await?.as_slice(), [], "a series is not absent before it is first seen");
    for (deployment, sampled) in [(1, 1), (2, 57)] {
        gauge(&telemetry, deployment, &[(hour(sampled), 3.0)]).await?;
    }
    let mut firing = Vec::new();
    for now in 1..=57 {
        let alerts = evaluate(now).await?;
        assert_matches!(alerts.as_slice(), [alert] if alert.subject.get("metric").is_some_and(|name| name == "jobs"), "hour {now}");
        firing.extend(alerts.iter().filter(|alert| alert.state == AlertState::Firing).map(|_| now));
        store.observe(SHOP, &evaluation("silent", alerts), at(hour(now)), receivers).await?;
    }
    assert_eq!((firing, pending(&store).await?), ((7..=56).collect::<Vec<_>>(), vec![true, false]));

    store.observe(SHOP, &evaluation("silent", evaluate(63).await?), at(hour(63)), receivers).await?;
    let mail = BTreeMap::from([("service.name".to_owned(), "mail".to_owned())]);
    store.end_subject(SHOP, &mail, at(hour(64))).await?;
    assert_matches!(evaluate(65).await?.as_slice(), [], "a subject that was ended is forgotten");
    assert_eq!(pending(&store).await?, [true, false, true, false]);
    Ok(())
}

#[rstest]
#[case::spread(&[(1, 5.0), (4, 6.0), (7, 7.0), (10, 8.0)], AlertState::Firing)]
#[case::restarted_counter(&[(1, 5.0), (4, 1.0), (7, 2.0), (10, 3.0)], AlertState::Firing)]
#[case::within_the_limit(&[(1, 5.0), (4, 5.0), (7, 6.0), (10, 7.0)], AlertState::Clear)]
#[case::first_seen_in_the_window(&[(4, 5.0), (7, 6.0), (10, 7.0)], AlertState::Undetermined)]
#[case::gap(&[(1, 5.0), (4, 5.0), (10, 6.0)], AlertState::Undetermined)]
#[case::gap_after_the_limit(&[(1, 5.0), (3, 8.0), (10, 8.0)], AlertState::Firing)]
#[tokio::test]
async fn an_increase_is_decided_once_no_missing_sample_can_change_it(#[case] samples: &[(i64, f64)], #[case] state: AlertState) -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
    gauge(&telemetry, 1, samples).await?;
    let metric = MetricRule { rule: "restarts=above:2:9s:3s".parse()?, metric: "jobs".to_owned(), reading: Reading::Increase, .. };
    let alerts = store.evaluate_metric(SHOP, &metric, &telemetry, &ServiceIdentity::default(), at(10), at(10)).await?;
    assert_eq!(alerts.iter().map(|alert| (alert.state, alert.evidence.threshold)).collect::<Vec<_>>(), [(state, metric.rule.condition)], "the time of the rule is the one it rose in");
    Ok(())
}

#[rstest]
#[case::other_metric("queues", None, "")]
#[case::other_service("jobs", Some("web"), "")]
#[case::excepted_label("jobs", None, "service.name")]
#[tokio::test]
async fn an_alert_ends_once_its_rule_covers_the_series_no_longer(#[case] changed: &str, #[case] service: Option<&str>, #[case] except: &str) -> Result<(), Failure> {
    let (folder, store) = open_store()?;
    let telemetry = TelemetryStore::new(&folder.path().join("telemetry.sqlite"));
    gauge(&telemetry, 1, &[(1, 12.0), (2, 12.0)]).await?;
    let rule = |metric: &str, label: &str| Ok::<_, Failure>(MetricRule { rule: "depth=above:5:0s:3s".parse()?, metric: metric.to_owned(), except: [(label.to_owned(), "mail".to_owned())].into(), .. });
    let evaluations = [(rule("jobs", "")?, None, 1), (rule(changed, except)?, service, 2)];
    let mut states = Vec::new();
    for (evaluated, name, second) in evaluations {
        let origin = ServiceIdentity { name: name.map(str::to_owned), ..ServiceIdentity::default() };
        let alerts = store.evaluate_metric(SHOP, &evaluated, &telemetry, &origin, at(second), at(100)).await?;
        store.observe(SHOP, &evaluation("depth", alerts), at(second), &[]).await?;
        states.extend(occurrences(&store, false).await?.into_iter().map(|occurrence| occurrence.state));
    }
    assert_eq!(states, [AlertState::Firing, AlertState::Clear]);
    Ok(())
}

// --- [PROBES]

#[tokio::test]
async fn checks_leave_with_their_age_unless_a_firing_alert_covers_them() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    store.retain_checks(Duration::from_secs(60)).await?;
    let [cart, mail, ship] = ["cart", "mail", "ship"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let record = async |probe, second| store.record_checks(probe, &[CheckResult::probe(at(second), None)]).await;
    for (probe, second) in [(cart, 10), (cart, 20), (mail, 20)] {
        record(probe, second).await?;
    }
    store.observe(SHOP, &evaluation("availability", [Alert { subject: BTreeMap::from(cart), ..alert("availability", "cart", AlertState::Firing) }]), at(15), &[]).await?;
    record(ship, 100).await?;
    let everything = Timestamp::UNIX_EPOCH..at(200);
    let recorded = async |probe| Ok::<_, Failure>(store.results(probe, everything.clone()).await?.iter().map(|check| check.started.as_second()).collect::<Vec<_>>());
    assert_eq!((recorded(cart).await?, recorded(mail).await?, recorded(ship).await?), (vec![20], vec![], vec![100]));
    record(mail, 110).await?;
    assert_eq!((recorded(cart).await?, recorded(mail).await?), (vec![20], vec![110]), "a probe that returns starts over");
    Ok(())
}

#[tokio::test]
async fn checks_recorded_together_leave_by_the_latest_of_them() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let minute = Duration::from_mins(1);
    store.retain_checks(minute).await?;
    store.record_checks(PROBE, &[100, 10, 50].map(|second| CheckResult::probe(at(second), None))).await?;
    store.record_checks(PROBE, &[]).await?;
    let recorded = store.results(PROBE, at(0)..at(200)).await?.iter().map(|check| check.started).collect::<Vec<_>>();
    assert_eq!((recorded, store.retention().await?.get("checks")), (vec![at(50), at(100)], Some(&minute)));
    Ok(())
}

#[tokio::test]
async fn an_objective_over_stored_checks_reads_the_checks_of_its_probe_alone() -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let [cart, mail] = ["cart", "mail"].map(|name| ProbeIdentity { namespace: "shop", environment: "production", name, location: "external" });
    let minute = Duration::from_mins(1);
    let end = at(600);
    for (probe, second, failure) in [(cart, 480, None), (cart, 481, Some(StatusCode::SERVICE_UNAVAILABLE)), (cart, 540, None), (mail, 420, None), (cart, 600, Some(StatusCode::BAD_GATEWAY))] {
        store.record_checks(probe, &[CheckResult::probe(at(second), failure.map(FailureKind::Status))]).await?;
    }
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.5".parse()?, 3 * minute, minute, [])?;
    let report = store.evaluate(cart, &objective, end, end).await?;
    assert_eq!((report.measured, report.state), (Availability { available: 1, failed: 1, unobserved: 1 }, AlertState::Undetermined));

    store.retain_checks(2 * minute).await?;
    assert_matches!(store.evaluate(cart, &objective, end, end).await, Err(StoreError::Query(_)), "the window reaches past what the store keeps");
    assert_matches!(store.evaluate(cart, &objective, at(601), end).await, Err(StoreError::Query(_)), "the end lies ahead");
    Ok(())
}
