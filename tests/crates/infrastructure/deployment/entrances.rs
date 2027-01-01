use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use rstest::rstest;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Route, Target};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::routes::{self, Carrier, Entrance, Exposure, Occupancy, OpenConnections, Publication, Version, Withdrawal, WithdrawalCause};
use zirbana_kubernetes::routes::Listener;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_monitoring::contact::{Contact, Silence, StoreTime};
use zirbana_reverse_proxy::traefik::startup::EntryPoint;
use zirbana_reverse_proxy::traefik::{self, Http, RouteState, Routes};
use zirbana_state::records::Revision;

// --- [VALUES] --------------------------------------------------------------------------

const EDGE: &str = "machine:edge/ingress";
const GATEWAY: &str = "cluster:main/ingress";
const WEB: &str = "machine:web/ingress";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn carried(state: &mut Snapshot, carrier: fn(Id<{ Kind::Machine }>) -> Carrier) -> Outcome {
    let publication = Publication { former: None, ..published(&["next"], [&[&carrier(literal!(Id<Machine>, "web")).to_string()], &[]])? };
    state.publications.insert(workload().child(Segment::Ingress), publication);
    Ok(())
}

fn workload() -> Address { Address::from(Segment::App(literal!(Name, "web"))).child(Segment::Process(literal!(Name, "serve"))) }

fn split(copies: &[&str]) -> Outcome<BTreeMap<Revision, Version>> {
    let version = |(release, copy): (u128, &&str)| -> Outcome<_> {
        let hostnames = BTreeMap::from([(format!("{copy}.test").parse()?, vec![Route { target: Target::Declared(workload()), .. }])]);
        let backends = BTreeMap::from([((*copy).to_owned(), literal!(Id<Machine>, "web").into())]);
        Ok((Revision { at: Timestamp::UNIX_EPOCH, id: Uuid::from_u128(release) }, Version { weight: NonZero::<u32>::MIN, backends, routes: routes::Routes { hostnames } }))
    };
    (0..).zip(copies).map(version).collect()
}

fn published(copies: &[&str], [serving, next]: [&[&str]; 2]) -> Outcome<Publication> {
    let http = Some(Http { host: Some("next.test".to_owned()), .. });
    let routes = Routes::new([traefik::Route { entry_point: EntryPoint { name: "public", port: 80, .. }.into(), http, revisions: BTreeMap::new() }])?;
    let at_each = |carriers: &[&str]| carriers.iter().map(|carrier| Ok((carrier.parse::<Carrier>()?, routes.clone()))).collect::<Outcome<_>>();
    let routes = RouteState { serving: at_each(serving)?, next: at_each(next)?, ..RouteState::default() };
    Ok(Publication { file: "web".to_owned(), split: split(copies)?, former: Some(split(&["former"])?), routes, clusters: RouteState::default() })
}

fn entered<const COUNT: usize>(publication: Publication, entrances: [(&str, Entrance); COUNT]) -> Outcome<Snapshot> {
    let mut state = Snapshot::default();
    state.entrances = entrances.into_iter().map(|(address, entrance)| Ok((address.parse()?, entrance))).collect::<Outcome<_>>()?;
    state.publications.insert(workload().child(Segment::Ingress), publication);
    Ok(state)
}

fn attached(_: &mut Entrance, publication: &mut Publication) {
    let listener = Listener { namespace: "shop".to_owned(), gateway: "public".to_owned(), name: "https".to_owned() };
    let route = zirbana_kubernetes::routes::Route { listener, hostname: "next.test".to_owned(), path: "/".to_owned(), timeout: None, split: BTreeMap::new() };
    publication.clusters.serving.insert(literal!(Id<Cluster>, "main"), Traffic { routes: BTreeMap::from([("next".to_owned(), route)]), services: BTreeMap::new() });
}

const fn second(second: i64) -> Timestamp { Timestamp::constant(second, 0) }
const fn reached(at: i64) -> Contact<&'static str, &'static str> { Contact::Reachable { boot: None, at: StoreTime(second(at)), missed_by: BTreeSet::new() } }
const fn missed() -> Contact<&'static str, &'static str> { Contact::Silent(Silence { since: StoreTime(second(0)), observers: NonZero::<usize>::MIN, of: NonZero::<usize>::MIN }) }

fn withdrawn(cached_until: Option<i64>) -> Withdrawal {
    let drain = Duration::from_secs(30).try_into().ok();
    Withdrawal { cause: WithdrawalCause::Leaving, at: second(0), cached_until: cached_until.map(second), backends: BTreeSet::new(), drain, connectors: BTreeMap::new() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::of_the_former_version_while_nobody_knows_which_side_it_serves(&["next"], &[WEB], &["former.test"], &["former", "next"])]
#[case::of_the_next_version_once_it_serves_that(&["next"], &[], &["next.test"], &["next"])]
#[case::of_both_versions_while_both_get_visitors(&["former", "next"], &[], &["former.test", "next.test"], &["former", "next"])]
fn an_entrance_answers_at_the_names_and_leads_to_the_copies(#[case] versions: &[&str], #[case] next: &[&str], #[case] names: &[&str], #[case] copies: &[&str]) -> Outcome {
    let publication = published(versions, [&[WEB], next])?;
    assert_eq!(publication.hostnames().map(AsRef::<str>::as_ref).collect::<Vec<_>>(), names);
    let state = entered(publication, [(WEB, Entrance::default())])?;
    let withdrawal = Withdrawal::new(&state, &literal!(Id<Machine>, "web"), WithdrawalCause::Lost, second(0));
    assert_eq!(withdrawal.backends.iter().collect::<Vec<_>>(), copies, "one taken out keeps every copy it can still lead to");
    Ok(())
}

#[rstest]
#[case::another_carries_the_routes_too(EDGE, &[EDGE, WEB], |_: &mut Entrance, _: &mut Publication| (), &[], &[])]
#[case::another_has_no_routes_yet(EDGE, &[WEB], |_: &mut Entrance, _: &mut Publication| (), &["web"], &["edge"])]
#[case::another_is_out_of_service(EDGE, &[WEB], |edge: &mut Entrance, _: &mut Publication| edge.withdrawal = Some(withdrawn(None)), &["web"], &[])]
#[case::programs_alone_call_the_process(EDGE, &["machine:edge/services"], |_: &mut Entrance, publication: &mut Publication| publication.split.clear(), &[], &[])]
#[case::a_gateway_answers_the_names(GATEWAY, &[WEB], attached, &[], &[])]
#[case::a_gateway_shows_no_address_yet(GATEWAY, &[WEB], |gateway: &mut Entrance, publication: &mut Publication| {
    gateway.exposure = Exposure::default();
    attached(gateway, publication);
}, &["web"], &[])]
#[case::a_gateway_has_no_route_yet(GATEWAY, &[WEB], |_: &mut Entrance, _: &mut Publication| (), &["web"], &[])]
fn visitors_have_one_entrance_alone_and_another_lacks_its_routes_while(
    #[case] neighbor: &str,
    #[case] carriers: &[&str],
    #[case] change: fn(&mut Entrance, &mut Publication),
    #[case] only: &[&str],
    #[case] lacking: &[&str],
) -> Outcome {
    let shown = Entrance { exposure: Exposure { public: BTreeSet::from(["203.0.113.9".parse()?]), ..Exposure::default() }, ..Entrance::default() };
    let (mut beside, mut publication) = (shown.clone(), published(&["next"], [carriers, &[]])?);
    change(&mut beside, &mut publication);
    let state = entered(publication, [(neighbor, beside), (WEB, shown)])?;
    let among = |is_named: &dyn Fn(&Id<{ Kind::Machine }>) -> bool| ["edge", "web"].into_iter().filter(|machine| is_named(&literal!(Id<Machine>, *machine))).collect::<Vec<_>>();
    assert_eq!([among(&|machine| state.is_only_entrance(machine)), among(&|machine| !state.lacking(machine).is_empty())], [only, lacking]);
    Ok(())
}

#[rstest]
#[case::names_still_lead_there(None, None, 0, Some(Occupancy::Published))]
#[case::resolvers_hold_its_addresses(Some(60), Some((0, 59)), 59, Some(Occupancy::Cached { until: second(60) }))]
#[case::nobody_counted_since_they_forgot(Some(60), Some((0, 59)), 60, Some(Occupancy::Connected { until: second(90) }))]
#[case::a_visitor_is_still_connected(Some(60), Some((1, 61)), 89, Some(Occupancy::Connected { until: second(90) }))]
#[case::the_last_visitor_left(Some(60), Some((0, 60)), 60, None)]
#[case::its_longest_drain_passed(Some(60), Some((1, 89)), 90, None)]
fn an_entrance_is_empty_once_resolvers_forgot_it_and_its_visitors_left(#[case] cached_until: Option<i64>, #[case] counted: Option<(u64, i64)>, #[case] now: i64, #[case] want: Option<Occupancy>) {
    let connections = counted.map(|(count, at)| OpenConnections { count, at: second(at) });
    assert_eq!(Entrance { connections, withdrawal: Some(withdrawn(cached_until)), ..Entrance::default() }.occupancy(second(now)), want);
}

#[rstest]
#[case::once_a_controller_reached_it_since(Some(reached(1)), [true, true])]
#[case::not_when_it_answered_last_before_that(Some(reached(0)), [false, false])]
#[case::not_while_nobody_reaches_it(Some(missed()), [false, false])]
#[case::where_nobody_looks_if_its_host_decides(None, [false, true])]
fn an_entrance_that_did_not_serve_comes_back_on_the_word_of_those_who_missed_it(#[case] seen: Option<Contact<&'static str, &'static str>>, #[case] returns: [bool; 2]) {
    let causes = [WithdrawalCause::Unreached { evidence: String::new() }, WithdrawalCause::Unserving { evidence: String::new() }];
    assert_eq!(causes.map(|cause| Withdrawal { cause, ..withdrawn(None) }.is_over(seen.as_ref())), returns, "one that visitors did not reach, and one whose proxy did not serve");
}

#[rstest]
#[case::no_route_went(&[], None, 0)]
#[case::the_longest_of_the_routes_that_went(&[20, 40], None, 25)]
#[case::the_time_of_every_route_is_over(&[10], None, 0)]
#[case::resolvers_gave_its_addresses_until_later(&[40], Some(20), 35)]
fn a_closing_proxy_has_the_time_that_its_last_routes_left(#[case] routes: &[i64], #[case] cached_until: Option<i64>, #[case] want: u64) -> Outcome {
    let withdrawal = cached_until.map(|until| withdrawn(Some(until)));
    let mut state = entered(published(&["next"], [&[]; 2])?, [(WEB, Entrance { withdrawal, ..Entrance::default() })])?;
    state.draining = routes.iter().map(|&until| Ok((format!("container:page-{until}/ingress").parse()?, second(until)))).collect::<Outcome<_>>()?;
    assert_eq!(state.drain_left(&literal!(Id<Machine>, "web"), second(15)), Duration::from_secs(want));
    Ok(())
}
