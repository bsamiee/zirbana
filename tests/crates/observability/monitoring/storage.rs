use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, Evaluation};
use zirbana_monitoring::probes::{CheckResult, ProbeIdentity};
use zirbana_monitoring::storage::RetentionSubject;

use crate::{ENDED, Event, Failure, PROBE, SHOP, Site, Transport, WEB, alert, at, evaluation};

// --- [VALUES] --------------------------------------------------------------------------

const CLEAR: AlertState = AlertState::Clear;
const FIRING: AlertState = AlertState::Firing;

// --- [FIXTURES] ------------------------------------------------------------------------

fn address(address: &str) -> BTreeMap<String, String> { BTreeMap::from([("address".to_owned(), address.to_owned())]) }

fn drift<const COUNT: usize>(machines: [&str; COUNT], state: AlertState, coverage: Coverage) -> Evaluation<()> {
    let alerts = machines.map(|machine| Alert { subject: address(machine), ..alert("drift", "", state) });
    Evaluation { coverage, ..evaluation("drift", alerts) }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [EVALUATIONS]

#[rstest]
#[case::it_leaves_out(&[(drift([], CLEAR, Coverage::default()), 2)], [CLEAR; 4])]
#[case::beside_a_source_nobody_read(
    &[(drift(["machine:edge", "machine:edge/ingress", "machine:edge2"], CLEAR, Coverage::Except([address("machine:edge")].into())), 2)],
    [AlertState::Undetermined, AlertState::Undetermined, CLEAR, CLEAR]
)]
#[case::beside_a_source_without_labels(&[(drift([], CLEAR, Coverage::Except([BTreeMap::new()].into())), 2)], [AlertState::Undetermined; 4])]
#[case::whose_rule_it_lacks(&[(Evaluation { coverage: Coverage::Except([BTreeMap::new()].into()), ..Evaluation::default() }, 2)], [CLEAR; 4])]
#[case::with_the_labels_it_states(&[(drift([], CLEAR, Coverage::Only(address("machine:edge"))), 2)], [CLEAR, FIRING, FIRING, FIRING])]
#[case::none_while_pages_follow(&[(drift([], CLEAR, Coverage::Continued), 2)], [FIRING; 4])]
#[case::that_no_page_of_it_named(&[(drift(["machine:web"], FIRING, Coverage::Continued), 2), (drift([], CLEAR, Coverage::default()), 2)], [CLEAR, CLEAR, CLEAR, FIRING])]
#[case::for_good_before_a_late_page(&[(drift([], CLEAR, Coverage::default()), 2), (drift(["machine:web"], FIRING, Coverage::Continued), 2)], [CLEAR; 4])]
#[case::none_before_the_latest(&[(drift([], CLEAR, Coverage::default()), 0)], [FIRING; 4])]
#[tokio::test]
async fn an_evaluation_ends_the_alerts(#[case] evaluations: &[(Evaluation<()>, i64)], #[case] states: [AlertState; 4]) -> Result<(), Failure> {
    let machines = ["machine:edge", "machine:edge/ingress", "machine:edge2", "machine:web"];
    let site = Site::open(Transport::Webhook).await?;
    let monitor = site.monitor("only");
    monitor.store.observe(SHOP, &drift(machines, FIRING, Coverage::default()), at(1), &[]).await?;
    for (evaluated, second) in evaluations {
        monitor.store.observe(SHOP, evaluated, at(*second), &[]).await?;
    }
    let alerts = monitor.occurrences(false).await?.into_iter().map(|occurrence| (occurrence.alert.subject, occurrence.state));
    assert_eq!(alerts.collect::<BTreeMap<_, _>>(), iter::zip(machines.map(address), states).collect::<BTreeMap<_, _>>());
    Ok(())
}

#[tokio::test]
async fn alerts_of_a_definition_nobody_keeps_recover_with_what_lies_below_it() -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let monitor = site.monitor("only");
    for definition in ["shop/web/metrics", "shop/web/objectives/pages", "shop/website", "shop/db"] {
        monitor.store.observe(definition, &evaluation("availability", [alert("availability", "cart", FIRING)]), at(1), &[]).await?;
    }
    monitor.store.retain_definitions(WEB, &["shop/web/objectives".to_owned()].into(), at(2)).await?;
    let open = monitor.occurrences(true).await?.into_iter().map(|occurrence| occurrence.alert.definition).collect::<BTreeSet<_>>();
    assert_eq!(open, ["shop/db", "shop/web/objectives/pages", "shop/website"].map(str::to_owned).into());
    Ok(())
}

// --- [RETENTION]

#[tokio::test]
async fn a_recovered_alert_leaves_with_its_age_once_its_receiver_answered() -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let monitor = site.monitor("only");
    monitor.store.retain([(RetentionSubject::Alerts, Duration::from_mins(1))], at(0)).await?;
    monitor.play(&[(1, Event::Reading(FIRING)), (2, ENDED), (100, ENDED)]).await?;
    let owed = monitor.occurrences(false).await?.len();
    let delivered = monitor.deliver(100).await?.accepted;
    monitor.play(&[(101, ENDED)]).await?;
    assert_eq!((owed, delivered, monitor.occurrences(false).await?.len()), (1, 2, 0));
    Ok(())
}

#[tokio::test]
async fn checks_leave_with_their_age_unless_a_firing_alert_covers_them() -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let store = site.monitor("only").store;
    store.retain([(RetentionSubject::Checks, Duration::from_mins(1))], at(0)).await?;
    let [cart, mail, ship] = ["cart", "mail", "ship"].map(|name| ProbeIdentity { name, ..PROBE });
    let record = async |probe, seconds: &[i64]| store.record_checks(probe, seconds.iter().map(|second| CheckResult::probe(at(*second), None))).await;
    for (probe, second) in [(cart, 10), (cart, 20), (mail, 20)] {
        record(probe, &[second]).await?;
    }
    store.observe(SHOP, &evaluation("availability", [Alert { subject: BTreeMap::from(cart), ..alert("availability", "", FIRING) }]), at(15), &[]).await?;
    record(ship, &[100, 10, 50]).await?;
    let recorded = async |probe| Ok::<_, Failure>(store.results(probe, at(0)..at(200)).await?.iter().map(|check| check.started.as_second()).collect::<Vec<_>>());
    assert_eq!((recorded(cart).await?, recorded(mail).await?, recorded(ship).await?), (vec![20], vec![], vec![50, 100]), "checks recorded together leave by the latest of them");
    record(mail, &[110]).await?;
    assert_eq!((recorded(cart).await?, recorded(mail).await?), (vec![20], vec![110]), "a probe that returns starts over");
    Ok(())
}
