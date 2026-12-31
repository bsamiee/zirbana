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
use zirbana_kubernetes::routes::{Listener, Split};
use zirbana_kubernetes::traffic::Traffic;
use zirbana_monitoring::contact::{Contact, Silence, StoreTime};
use zirbana_reverse_proxy::traefik::startup::EntryPoint;
use zirbana_reverse_proxy::traefik::{self, Http, RouteState, Routes};
use zirbana_state::records::Revision;

// --- [FIXTURES] ------------------------------------------------------------------------

const FORMER: (&str, u128) = ("former", 1);

const NEXT: (&str, u128) = ("next", 2);

fn workload() -> Address { Address::from(Segment::App(literal!(Name, "web"))).child(Segment::Process(literal!(Name, "serve"))) }

fn routed(host: &str) -> Outcome<Routes> {
    let http = Some(Http { host: Some(host.to_owned()), .. });
    Ok(Routes::new([traefik::Route { entry_point: EntryPoint { name: "public", port: 80, .. }.into(), http, revisions: BTreeMap::new() }])?)
}

fn served(versions: &[(&str, u128)]) -> Outcome<BTreeMap<Revision, Version>> {
    let version = |&(copy, release): &(&str, u128)| -> Outcome<_> {
        let hostnames = BTreeMap::from([(format!("{copy}.test").parse()?, vec![Route { target: Target::Declared(workload()), .. }])]);
        let backends = BTreeMap::from([(copy.to_owned(), literal!(Id<Machine>, "web").into())]);
        Ok((Revision { at: Timestamp::UNIX_EPOCH, id: Uuid::from_u128(release) }, Version { weight: NonZero::<u32>::MIN, backends, routes: routes::Routes { hostnames, .. } }))
    };
    versions.iter().map(version).collect()
}

fn published(is_switching: bool, versions: &[(&str, u128)], entrances: &[&str]) -> Outcome<Publication> {
    let at_each = |routes: Routes| entrances.iter().map(|machine| (Carrier::Entrance(literal!(Id<Machine>, machine)), routes.clone())).collect::<BTreeMap<_, _>>();
    let open = RouteState { serving: at_each(routed("former.test")?), next: at_each(routed("next.test")?), ..RouteState::default() };
    let routes = if is_switching { open } else { open.completed() };
    Ok(Publication { file: "web".to_owned(), split: served(versions)?, former: Some(served(&[FORMER])?), routes, clusters: RouteState::default() })
}

fn entered(publication: Publication, entrances: impl IntoIterator<Item = (&'static str, Entrance)>) -> Outcome<Snapshot> {
    let mut state = Snapshot::default();
    let entrances = entrances.into_iter().map(|(place, entrance)| Ok((place.parse::<Address>()?.child(Segment::Ingress), entrance)));
    state.entrances = entrances.collect::<Outcome<_>>()?;
    state.publications.insert(workload().child(Segment::Ingress), publication);
    Ok(state)
}

pub(crate) fn carried(state: &mut Snapshot, carrier: fn(Id<{ Kind::Machine }>) -> Carrier) -> Outcome {
    let routes = RouteState { serving: BTreeMap::from([(carrier(literal!(Id<Machine>, "web")), routed("next.test")?)]), ..RouteState::default() };
    state.publications.insert(workload().child(Segment::Ingress), Publication { former: None, routes, ..published(false, &[NEXT], &[])? });
    Ok(())
}

const fn second(second: i64) -> Timestamp { Timestamp::constant(second, 0) }

const fn reached(at: i64) -> Contact<&'static str, &'static str> { Contact::Reachable { boot: None, at: StoreTime(second(at)), missed_by: BTreeSet::new() } }

const fn missed() -> Contact<&'static str, &'static str> { Contact::Silent(Silence { since: StoreTime(second(0)), observers: NonZero::<usize>::MIN, of: NonZero::<usize>::MIN }) }

const fn unreached() -> WithdrawalCause { WithdrawalCause::Unreached { evidence: String::new() } }

const fn unserving() -> WithdrawalCause { WithdrawalCause::Unserving { evidence: String::new() } }

fn withdrawn(cached_until: Option<i64>) -> Withdrawal {
    let drain = Duration::from_secs(30).try_into().ok();
    Withdrawal { cause: WithdrawalCause::Leaving, at: second(0), cached_until: cached_until.map(second), backends: BTreeSet::new(), drain, connectors: BTreeMap::new() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::of_the_former_version_while_nobody_knows_which_side_it_serves(true, &[NEXT], &["former.test"], &["former", "next"])]
#[case::of_the_next_version_once_it_serves_that(false, &[NEXT], &["next.test"], &["next"])]
#[case::of_both_versions_while_both_get_visitors(false, &[FORMER, NEXT], &["former.test", "next.test"], &["former", "next"])]
fn an_entrance_answers_at_the_names_and_leads_to_the_copies(#[case] is_switching: bool, #[case] versions: &[(&str, u128)], #[case] names: &[&str], #[case] copies: &[&str]) -> Outcome {
    let publication = published(is_switching, versions, &["web"])?;
    assert_eq!(publication.hostnames().map(AsRef::<str>::as_ref).collect::<BTreeSet<_>>(), names.iter().copied().collect());
    let state = entered(publication, [("machine:web", Entrance::default())])?;
    let withdrawal = Withdrawal::new(&state, &literal!(Id<Machine>, "web"), WithdrawalCause::Lost, second(0));
    assert_eq!(withdrawal.backends, copies.iter().map(|&copy| copy.to_owned()).collect(), "one taken out keeps every copy it can still lead to");
    Ok(())
}

#[rstest]
#[case::both_carry_the_routes(&["edge", "web"], None, false, false)]
#[case::the_other_has_no_routes_yet(&["web"], None, true, true)]
#[case::the_other_is_out_of_service(&["web"], Some(withdrawn(None)), true, false)]
#[case::nobody_has_routes_yet(&[], None, false, false)]
fn an_entrance_is_the_only_one_and_another_lacks_its_routes_while(#[case] carrying: &[&str], #[case] withdrawal: Option<Withdrawal>, #[case] is_only: bool, #[case] is_lacking: bool) -> Outcome {
    let entrances = [("machine:edge", Entrance { withdrawal, ..Entrance::default() }), ("machine:web", Entrance::default())];
    let state = entered(published(false, &[NEXT], carrying)?, entrances)?;
    let lacking = is_lacking.then(workload);
    assert_eq!((state.is_only_entrance(&literal!(Id<Machine>, "web")), state.lacking(&literal!(Id<Machine>, "edge"))), (is_only, lacking.into_iter().collect()));
    Ok(())
}

#[rstest]
#[case::it_shows_an_address(&["203.0.113.9"], &["route-next"], false)]
#[case::it_shows_no_address_yet(&[], &["route-next"], true)]
#[case::it_has_no_route_yet(&["203.0.113.9"], &[], true)]
fn an_entrance_is_the_only_one_until_a_gateway_would_answer_its_names(#[case] addresses: &[&str], #[case] routes: &[&str], #[case] want: bool) -> Outcome {
    let listener = Listener { namespace: "shop".to_owned(), gateway: "public".to_owned(), name: "https".to_owned() };
    let route = zirbana_kubernetes::routes::Route { listener, hostname: "next.test".to_owned(), path: "/".to_owned(), timeout: None, split: Split(BTreeMap::new()) };
    let traffic = Traffic { routes: routes.iter().map(|&name| (name.to_owned(), route.clone())).collect(), services: BTreeMap::new() };
    let clusters = RouteState { serving: BTreeMap::from([(literal!(Id<Cluster>, "main"), traffic)]), ..RouteState::default() };
    let gateway = Entrance { exposure: Exposure { public: addresses.iter().map(|address| address.parse()).collect::<Result<_, _>>()?, ..Exposure::default() }, ..Entrance::default() };
    let state = entered(Publication { clusters, ..published(false, &[NEXT], &["web"])? }, [("cluster:main", gateway), ("machine:web", Entrance::default())])?;
    assert_eq!(state.is_only_entrance(&literal!(Id<Machine>, "web")), want);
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
#[case::a_controller_reached_it_since(unreached(), Some(reached(1)), true)]
#[case::it_answered_last_before_it_was_taken_out(unreached(), Some(reached(0)), false)]
#[case::nobody_reaches_it(unserving(), Some(missed()), false)]
#[case::nobody_looks_and_its_host_decides(unserving(), None, true)]
#[case::nobody_looks_at_one_that_visitors_did_not_reach(unreached(), None, false)]
fn an_entrance_that_did_not_serve_comes_back_on_the_word_of_those_who_missed_it(#[case] cause: WithdrawalCause, #[case] seen: Option<Contact<&'static str, &'static str>>, #[case] want: bool) {
    assert_eq!(Withdrawal { cause, ..withdrawn(None) }.is_over(seen.as_ref()), want);
}

#[rstest]
#[case::no_route_went(&[], None, 0)]
#[case::the_longest_of_the_routes_that_went(&[20, 40], None, 25)]
#[case::the_time_of_every_route_is_over(&[10], None, 0)]
#[case::resolvers_gave_its_addresses_until_later(&[40], Some(20), 35)]
fn a_closing_proxy_has_the_time_that_its_last_routes_left(#[case] routes: &[i64], #[case] cached_until: Option<i64>, #[case] want: u64) -> Outcome {
    let entrance = Entrance { withdrawal: cached_until.map(|until| withdrawn(Some(until))), ..Entrance::default() };
    let mut state = entered(published(false, &[NEXT], &[])?, [("machine:web", entrance)])?;
    let draining = routes.iter().map(|&until| Ok((format!("container:page-{until}/ingress").parse::<Address>()?, second(until))));
    state.draining = draining.collect::<Outcome<_>>()?;
    assert_eq!(state.drain_left(&literal!(Id<Machine>, "web"), second(15)), Duration::from_secs(want));
    Ok(())
}
