use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana::project::{self, Document};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{Project, literal};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::drift;
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::routes::{Carrier, Entrance, Exposure, Occupancy, OpenConnections, Publication, Version, Withdrawal, WithdrawalCause};
use zirbana_monitoring::contact::{Contact, StoreTime};
use zirbana_reverse_proxy::traefik::startup::EntryPoint;
use zirbana_reverse_proxy::traefik::{Change, HttpRoute, RouteState, Routes};
use zirbana_state::records::Revision;
use zirbana_state::{Scope, StateFailure};

use crate::environments::{Checkout, holder};

// --- [FIXTURES] ------------------------------------------------------------------------

fn entrance() -> Outcome<Id<{ Kind::Machine }>> { Ok("machine:web".parse()?) }

fn routed(host: &str) -> Outcome<Routes> {
    let route = HttpRoute { entry_point: EntryPoint { name: "public", port: 80, .. }, host: Some(host), revisions: BTreeMap::new(), .. };
    Ok(Routes::new([route.into()])?)
}

fn served(copy: &str, release: u128) -> Outcome<BTreeMap<Revision, Version>> {
    let routes = json!({ "hostnames": { (format!("{copy}.test")): [{ "target": "app:web/process:serve" }] }, "edges": {} });
    let version = Version { weight: NonZero::<u32>::MIN, backends: BTreeMap::from([(copy.to_owned(), entrance()?.into())]), routes: Deserialize::deserialize(routes)? };
    Ok(BTreeMap::from([(Revision { at: Timestamp::UNIX_EPOCH, id: Uuid::from_u128(release) }, version)]))
}

fn published(stage: fn(BTreeMap<Carrier, Change>) -> RouteState<Carrier>, entrances: &[(Id<{ Kind::Machine }>, bool)]) -> Outcome<BTreeMap<Address, Publication>> {
    let changes = entrances.iter().map(|(machine, is_carried)| {
        let change = if *is_carried { Change { previous: routed("former.test")?, next: routed("next.test")? } } else { Change { previous: Routes::default(), next: Routes::default() } };
        Ok((Carrier::Entrance(machine.clone()), change))
    });
    let routes = stage(changes.collect::<Outcome<_>>()?);
    let publication = Publication { file: "web".to_owned(), split: served("next", 2)?, former: Some(served("former", 1)?), routes, clusters: RouteState::Serving(BTreeMap::new()) };
    Ok(BTreeMap::from([("app:web/process:serve".parse::<Address>()?.child(Segment::Ingress), publication)]))
}

const fn second(second: i64) -> Timestamp { Timestamp::constant(second, 0) }

const fn reached(at: i64) -> Contact<&'static str, &'static str> { Contact::Reachable { boot: None, at: StoreTime(second(at)), missed_by: BTreeSet::new() } }

const fn missed() -> Contact<&'static str, &'static str> { Contact::Silent { since: StoreTime(Timestamp::UNIX_EPOCH), observers: NonZero::<usize>::MIN, of: NonZero::<usize>::MIN } }

fn withdrawn(cached_until: Option<i64>) -> Withdrawal {
    Withdrawal {
        cause: WithdrawalCause::Leaving,
        at: Timestamp::UNIX_EPOCH,
        cached_until: cached_until.map(second),
        backends: BTreeSet::new(),
        drain: Duration::from_secs(30).try_into().ok(),
        connectors: BTreeMap::new(),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::while_nobody_knows_which_side_it_serves(RouteState::Switching, &["former", "next"])]
#[case::once_it_serves_the_next_version(RouteState::Switched, &["next"])]
fn an_entrance_taken_out_still_leads_to_every_copy_it_can_serve(#[case] stage: fn(BTreeMap<Carrier, Change>) -> RouteState<Carrier>, #[case] copies: &[&str]) -> Outcome {
    let mut state = Snapshot::default();
    state.publications = published(stage, &[(entrance()?, true)])?;
    let withdrawal = Withdrawal::new(&state, &entrance()?, WithdrawalCause::Lost, Timestamp::UNIX_EPOCH);
    assert_eq!(withdrawal.backends, copies.iter().map(|&copy| copy.to_owned()).collect::<BTreeSet<_>>());
    Ok(())
}

#[rstest]
#[case::another_one_carries_its_routes(Entrance::default(), true, false)]
#[case::another_one_has_no_routes_yet(Entrance::default(), false, true)]
#[case::another_one_is_withdrawn(Entrance { withdrawal: Some(withdrawn(None)), ..Entrance::default() }, true, true)]
fn an_entrance_is_the_only_one_while_no_other_would_answer_its_names(#[case] other: Entrance, #[case] is_carried: bool, #[case] expected: bool) -> Outcome {
    let (own, spare) = (entrance()?, "machine:spare".parse::<Id<{ Kind::Machine }>>()?);
    let entrances = [(&own, Entrance::default()), (&spare, other)].map(|(machine, entrance)| (Address::from(machine).child(Segment::Ingress), entrance));
    let mut state = Snapshot::default();
    (state.entrances, state.publications) = (entrances.into(), published(RouteState::Switched, &[(own.clone(), true), (spare, is_carried)])?);
    assert_eq!(state.is_only_entrance(&own), expected);
    Ok(())
}

#[rstest]
#[case::it_shows_an_address(&["203.0.113.9"], true, false)]
#[case::it_shows_no_address_yet(&[], true, true)]
#[case::it_has_no_route_yet(&["203.0.113.9"], false, true)]
fn an_entrance_is_the_only_one_until_a_gateway_would_answer_its_names(#[case] addresses: &[&str], #[case] is_routed: bool, #[case] expected: bool) -> Outcome {
    let (own, cluster) = (entrance()?, "cluster:main".parse::<Id<{ Kind::Cluster }>>()?);
    let listener = json!({ "namespace": "shop", "gateway": "public", "name": "https" });
    let route = json!({ "listener": listener, "hostname": "next.test", "path": "/", "timeout": null, "split": {} });
    let traffic = json!({ "routes": if is_routed { json!({ "route-next": route }) } else { json!({}) }, "services": {} });
    let public = addresses.iter().map(|address| address.parse()).collect::<Result<_, _>>()?;
    let gateway = Entrance { exposure: Exposure { public, ..Exposure::default() }, ..Entrance::default() };
    let clusters = RouteState::Serving(BTreeMap::from([(cluster.clone(), Deserialize::deserialize(traffic)?)]));
    let mut state = Snapshot::default();
    state.entrances = [(Address::from(&own), Entrance::default()), (Address::from(&cluster), gateway)].map(|(place, entrance)| (place.child(Segment::Ingress), entrance)).into();
    let published = published(RouteState::Switched, &[(own.clone(), true)])?.into_iter();
    state.publications = published.map(|(address, publication)| (address, Publication { clusters: clusters.clone(), ..publication })).collect();
    assert_eq!(state.is_only_entrance(&own), expected);
    Ok(())
}

#[test]
fn what_leads_into_a_cluster_is_recorded_for_the_process_that_answers() -> Outcome {
    let (main, other) = ("cluster:main".parse::<Id<{ Kind::Cluster }>>()?, "cluster:other".parse()?);
    let service = json!({ "origin": { "created": { "port": 8080 } }, "backend": { "external": { "sockets": ["192.0.2.1:8080"], "protocol": "http1" } } });
    let traffic = json!({ "routes": {}, "services": { "web--serve": service } });
    let clusters = RouteState::Serving(BTreeMap::from([(main.clone(), Deserialize::deserialize(traffic)?)]));
    let published = published(RouteState::Switched, &[(entrance()?, true)])?.into_iter();
    let mut state = Snapshot::default();
    state.publications = published.map(|(address, publication)| (address, Publication { clusters: clusters.clone(), ..publication })).collect();
    let led = |cluster: &Id<{ Kind::Cluster }>| state.led_into(cluster).map(|(workload, _)| workload).collect::<Vec<_>>();
    assert_eq!([led(&main), led(&other)], [vec!["app:web/process:serve".parse::<Address>()?], Vec::new()]);
    Ok(())
}

#[rstest]
#[case::another_one_carries_them(true, None, true)]
#[case::nobody_carries_them_yet(false, None, false)]
#[case::it_is_out_of_service(true, Some(withdrawn(None)), false)]
fn an_entrance_lacks_the_routes_that_visitors_get_at_another_one(#[case] is_carried: bool, #[case] withdrawal: Option<Withdrawal>, #[case] expected: bool) -> Outcome {
    let [web, edge] = [entrance()?, "machine:edge".parse()?];
    let mut state = Snapshot::default();
    let entrances = [(&web, Entrance { withdrawal, ..Entrance::default() }), (&edge, Entrance::default())];
    state.entrances = entrances.map(|(machine, entrance)| (Address::from(machine).child(Segment::Ingress), entrance)).into();
    state.publications = published(RouteState::Switched, &[(web.clone(), false), (edge.clone(), is_carried)])?;
    let lacking = if expected { BTreeSet::from(["app:web/process:serve".parse::<Address>()?]) } else { BTreeSet::new() };
    assert_eq!([state.lacking(&web), state.lacking(&edge)], [lacking, BTreeSet::new()]);
    Ok(())
}

#[rstest]
#[case::while_a_change_is_open(|publication| publication)]
#[case::once_it_is_settled(|publication: Publication| Publication { former: None, routes: publication.routes.settled(), ..publication })]
fn an_entrance_that_joins_gets_both_sides_of_an_open_change_and_leaves_the_way_back_of_the_others(#[case] stage: fn(Publication) -> Publication) -> Outcome {
    let [web, edge] = [entrance()?, "machine:edge".parse()?];
    let present = |entrances: &[_]| Ok::<_, Box<dyn Error>>(published(RouteState::Switched, entrances)?.into_values().map(stage).collect::<Vec<_>>());
    let joining = [(Carrier::Entrance(web.clone()), Change { previous: routed("former.test")?, next: routed("next.test")? })];
    let joined = present(&[(edge.clone(), true)])?.into_iter().map(|publication| publication.joined(joining.clone())).collect::<Vec<_>>();
    assert_eq!(joined, present(&[(web, true), (edge, true)])?);
    Ok(())
}

#[rstest]
#[case::while_nobody_knows_which_side_they_serve(RouteState::Switching, &[("next", 2)], &["former.test"])]
#[case::once_all_visitors_get_the_next_version(RouteState::Switched, &[("next", 2)], &["next.test"])]
#[case::while_both_versions_get_visitors(RouteState::Switched, &[("former", 1), ("next", 2)], &["former.test", "next.test"])]
fn the_entrances_answer_at_the_hostnames_of_the_versions_they_serve(
    #[case] stage: fn(BTreeMap<Carrier, Change>) -> RouteState<Carrier>,
    #[case] versions: &[(&str, u128)],
    #[case] expected: &[&str],
) -> Outcome {
    let split = versions.iter().map(|&(copy, release)| served(copy, release)).collect::<Outcome<Vec<_>>>()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
    let publications = published(stage, &[(entrance()?, true)])?.into_values().map(|publication| Publication { split: split.clone(), ..publication }).collect::<Vec<_>>();
    assert_eq!(publications.iter().flat_map(Publication::hostnames).map(AsRef::<str>::as_ref).collect::<BTreeSet<_>>(), expected.iter().copied().collect::<BTreeSet<_>>());
    Ok(())
}

#[rstest]
#[case::names_still_lead_there(None, None, 0, Some(Occupancy::Published))]
#[case::resolvers_hold_its_addresses(Some(60), Some((0, 59)), 59, Some(Occupancy::Cached { until: second(60) }))]
#[case::nobody_counted_since_they_forgot(Some(60), Some((0, 59)), 60, Some(Occupancy::Connected { until: second(90) }))]
#[case::a_visitor_is_still_connected(Some(60), Some((1, 61)), 89, Some(Occupancy::Connected { until: second(90) }))]
#[case::the_last_visitor_left(Some(60), Some((0, 60)), 60, None)]
#[case::its_longest_drain_passed(Some(60), Some((1, 89)), 90, None)]
fn an_entrance_is_empty_once_resolvers_forgot_it_and_its_visitors_left(#[case] cached_until: Option<i64>, #[case] counted: Option<(u64, i64)>, #[case] now: i64, #[case] expected: Option<Occupancy>) {
    let connections = counted.map(|(count, at)| OpenConnections { count, at: second(at) });
    let entrance = Entrance { connections, withdrawal: Some(withdrawn(cached_until)), ..Entrance::default() };
    assert_eq!(entrance.occupancy(second(now)), expected);
}

#[rstest]
#[case::a_controller_reached_it_since(WithdrawalCause::Unreached { evidence: String::new() }, Some(reached(1)), true)]
#[case::it_answered_last_before_it_was_taken_out(WithdrawalCause::Unreached { evidence: String::new() }, Some(reached(0)), false)]
#[case::nobody_reaches_it(WithdrawalCause::Unserving { evidence: String::new() }, Some(missed()), false)]
#[case::nobody_looks_and_its_host_decides(WithdrawalCause::Unserving { evidence: String::new() }, None, true)]
#[case::nobody_looks_at_one_that_visitors_did_not_reach(WithdrawalCause::Unreached { evidence: String::new() }, None, false)]
fn an_entrance_that_did_not_serve_comes_back_on_the_word_of_those_who_missed_it(#[case] cause: WithdrawalCause, #[case] seen: Option<Contact<&'static str, &'static str>>, #[case] expected: bool) {
    assert_eq!(Withdrawal { cause, ..withdrawn(None) }.is_over(seen.as_ref()), expected);
}

#[rstest]
#[case::no_route_went(&[], None, 0)]
#[case::the_longest_of_the_routes_that_went(&[20, 40], None, 25)]
#[case::the_time_of_every_route_is_over(&[10], None, 0)]
#[case::resolvers_gave_its_addresses_until_later(&[40], Some(20), 35)]
fn a_closing_proxy_has_the_time_that_its_last_routes_left(#[case] routes: &[i64], #[case] cached_until: Option<i64>, #[case] expected: u64) -> Outcome {
    let mut state = Snapshot::default();
    let draining = routes.iter().map(|&until| Ok((format!("container:page-{until}/ingress").parse::<Address>()?, second(until))));
    state.draining = draining.collect::<Outcome<_>>()?;
    let withdrawal = cached_until.map(|until| withdrawn(Some(until)));
    state.entrances = BTreeMap::from([(Address::from(&entrance()?).child(Segment::Ingress), Entrance { withdrawal, ..Entrance::default() })]);
    assert_eq!(state.drain_left(&entrance()?, second(15)), Duration::from_secs(expected));
    Ok(())
}

#[rstest]
#[case::for_visitors(Carrier::Entrance, "machine:web/ingress")]
#[case::between_programs(Carrier::ServiceProxy, "machine:web/services")]
#[tokio::test]
async fn a_drift_review_names_each_proxy_whose_routes_it_could_not_read(#[case] carrier: fn(Id<{ Kind::Machine }>) -> Carrier, #[case] proxy: &str) -> Outcome {
    let web = json!({ "id": entrance()?, "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } });
    let document = json!({ "schema": project::Version::VERSION, "backend": "shop", "environments": [{ "id": "environment:production", "machines": [web] }] });
    let trial = Checkout::of(Project::from_json(document.to_string().as_bytes())?.into_document())?;
    let routes = RouteState::Serving(BTreeMap::from([(carrier(entrance()?), routed("next.test")?)]));
    let publications = published(RouteState::Switched, &[(entrance()?, true)])?.into_iter();
    let publications = publications.map(|(address, publication)| (address, Publication { former: None, routes: routes.clone(), ..publication })).collect();
    trial.update(|state| state.publications = publications).await?;

    let run = Run::new("drift", trial.host.started);
    let report = Box::pin(drift::observe(&run, &trial.document, &trial.environment, &trial.host)).await?;
    let unread = report.unread.iter().filter_map(|unread| unread.address.as_ref()).filter(|address| matches!(address.kind(), Kind::Ingress | Kind::Services));
    assert_eq!(unread.collect::<BTreeSet<_>>(), BTreeSet::from([&proxy.parse::<Address>()?]), "{report}");
    Ok(())
}

#[tokio::test]
async fn a_step_records_the_routes_it_switched_beside_the_deployment_it_belongs_to() -> Outcome {
    let (trial, publications) = (Checkout::of(Document::new(literal!(Name, "shop")))?, published(RouteState::Switched, &[(entrance()?, true)])?);
    let deployment = trial.store.open(&trial.environment, Scope::everything().except([Segment::Operation]), &holder()).await?;
    let step = trial.store.open(&trial.environment, Scope::write(publications.keys().map(Address::operation)), &holder()).await?;
    let switching = step.update(|state| {
        state.publications.clone_from(&publications);
        Ok::<_, StateFailure>(())
    });
    switching.await?;
    step.release().await?;
    let host = entrance()?;
    deployment.update(|state| Ok::<_, StateFailure>(state.hosts.insert(host.clone(), "ssh-ed25519 key".to_owned()))).await?;
    deployment.release().await?;
    let state = trial.state().await?;
    assert_eq!((state.publications, state.hosts.contains_key(&host)), (publications, true));
    Ok(())
}
