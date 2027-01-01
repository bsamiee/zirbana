use core::assert_matches;
use core::{error::Error, iter};
use std::collections::BTreeSet;

use jiff::Timestamp;
use k8s_openapi::api::core::v1::NodeSystemInfo;
use proptest::prelude::{Just, Strategy, prop, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use zirbana_k3s::configuration::Role::{self, Agent, Server};
use zirbana_k3s::configuration::{NodeName, Phase};
use zirbana_k3s::members::{Activity, Expiration, Host, Started};
use zirbana_k3s::membership::{Action, Quorum, Reason};
use zirbana_k3s::observation::{Installation, Observation, Status};
use zirbana_k3s::release::{UnsupportedStep, Version};
use zirbana_kubernetes::nodes::Readiness;

use crate::world::Event::{Declare, Displace, Expire, Outage, PowerOff, PowerOn, Recover, Replace, Save, Stop};
use crate::world::{Cut, Declaration, Event, HOSTS, NEWER, OLDER, TOKENS, World};

// --- [VALUES] --------------------------------------------------------------------------

const THREE: [&str; 3] = ["a", "b", "c"];
const STEP: Event = Event::Step(Cut::Never);
const ENDED: Expiration = Expiration::Passed(Timestamp::UNIX_EPOCH);

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [INPUTS]

fn servers<const COUNT: usize>(servers: [&'static str; COUNT]) -> Declaration { Declaration { servers: servers.into(), .. } }
fn with_agent<const COUNT: usize>(agent: &'static str, others: [&'static str; COUNT]) -> Declaration { Declaration { agents: vec![agent], ..servers(others) } }
fn upgraded() -> Declaration { Declaration { release: NEWER, ..servers(THREE) } }
fn rotated() -> Declaration { Declaration { token: "second", ..servers(THREE) } }
const fn release(minor: u16, patch: u16) -> Version { Version { major: 1, minor, patch, revision: 1 } }
fn outdated(host: Host) -> Host { Host { started: host.started.map(|started| Started { revision: "former".to_owned(), ..started }), failure: Some("unknown option".to_owned()), ..host } }

fn grown(first: Declaration, events: impl IntoIterator<Item = Event>) -> Vec<Event> {
    let steps = iter::repeat_n(STEP, first.servers.len() + first.agents.len());
    iter::once(Declare(first)).chain(steps).chain(events).collect()
}

// --- [STRATEGIES]

fn declarations() -> impl Strategy<Value = Declaration> {
    (Just(HOSTS.to_vec()).prop_shuffle(), 1..=4_usize, 0..=2_usize, select(vec![OLDER, NEWER]), select(TOKENS.to_vec())).prop_map(|(hosts, servers, agents, release, token)| {
        let (servers, others) = hosts.split_at(servers);
        Declaration { servers: servers.into(), agents: others.iter().copied().take(agents).collect(), release, token }
    })
}

fn events() -> impl Strategy<Value = Event> {
    let host = || select(HOSTS.to_vec());
    let expirations = vec![Expiration::Near(Timestamp::UNIX_EPOCH), ENDED];
    prop_oneof![
        30 => Just(STEP),
        20 => Just(Event::Step(Cut::BeforeStart)),
        12 => declarations().prop_map(Declare),
        4 => host().prop_map(PowerOff),
        4 => host().prop_map(PowerOn),
        4 => host().prop_map(Stop),
        4 => host().prop_map(Replace),
        4 => host().prop_map(Displace),
        8 => (host(), select(expirations)).prop_map(|(host, expiration)| Expire(host, expiration)),
        5 => Just(Outage),
        6 => Just(Save),
        6 => Just(Recover),
    ]
}

fn histories() -> impl Strategy<Value = Vec<Event>> {
    (declarations(), prop::collection::vec(events(), 0..40)).prop_map(|(first, events)| {
        let newest = |declared: &mut Version, event: Event| {
            Some(match event {
                Declare(declaration) => {
                    *declared = declaration.release.max(*declared);
                    Declare(Declaration { release: *declared, ..declaration })
                }
                event => event,
            })
        };
        iter::once(Declare(first)).chain(events).scan(OLDER, newest).collect()
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDER]

#[property_test]
fn no_step_takes_the_quorum_and_every_declaration_is_reached(#[strategy = histories()] history: Vec<Event>) {
    let ended = World::history(history).map_err(|failure| failure.to_string()).and_then(World::settle);
    prop_assert_eq!(ended, Ok(()));
}

#[rstest]
#[case::servers_that_all_give_way_to_others(servers(THREE), [Declare(servers(["d", "e"]))])]
#[case::an_agent_whose_entrance_leaves(with_agent("b", ["a"]), [Declare(with_agent("b", ["c"]))])]
#[case::a_server_that_becomes_an_agent(servers(THREE), [Declare(with_agent("c", ["a", "b"]))])]
#[case::a_lost_server_in_the_middle_of_an_upgrade(servers(THREE), [Declare(upgraded()), STEP, STEP, STEP, Replace("c")])]
#[case::another_host_under_the_name_of_one_that_replaced_a_lost_one(servers(THREE), [Replace("c"), STEP, STEP, STEP, STEP, Displace("c")])]
#[case::a_power_failure_after_the_token_changed(servers(THREE), [Declare(rotated()), STEP, Outage])]
#[case::a_token_that_was_taken_back(servers(THREE), [Declare(rotated()), STEP, Declare(servers(THREE))])]
#[case::a_token_that_changed_only_halfway(servers(THREE), [Declare(rotated()), Event::Step(Cut::BeforeStart), Outage])]
#[case::a_server_that_was_off_while_the_token_changed_twice(servers(THREE), [PowerOff("c"), Declare(rotated()), STEP, Declare(servers(THREE)), STEP, Declare(rotated()), STEP, PowerOn("c")])]
#[case::certificates_that_all_ended(servers(THREE), THREE.map(|server| Expire(server, ENDED)))]
#[case::a_return_to_a_snapshot_after_its_token_and_a_host_were_replaced(servers(THREE), [Save, Replace("c"), STEP, STEP, STEP, STEP, Declare(rotated()), STEP, STEP, Recover])]
#[case::a_return_that_is_cut_off_before_the_other_servers_lose_their_databases(servers(THREE), [Save, Recover, Event::Step(Cut::BeforeStart), Outage, STEP, PowerOff("a"), STEP, PowerOn("a")])]
#[case::certificates_that_ended_before_an_upgrade(servers(THREE), [Expire("c", ENDED), Declare(upgraded())])]
fn a_cluster_gets_to_its_declaration_after(#[case] first: Declaration, #[case] events: impl IntoIterator<Item = Event>) -> Result<(), Box<dyn Error>> {
    Ok(World::history(grown(first, events))?.settle()?)
}

#[test]
fn one_server_joins_at_a_time() -> Result<(), Box<dyn Error>> {
    let mut world = World::history([Declare(servers(["a"])), STEP, Declare(servers(THREE))])?;
    let Some(joining) = world.step(&BTreeSet::new())?? else { return Err("a server should join".into()) };
    let Action::Join { node, join } = &joining else { return Err(format!("a server should join, not: {joining}").into()) };
    world.apply(&joining, Cut::Never)?;
    let mut observation = world.observe();
    let host = observation.nodes.get(node).and_then(Status::host).cloned().ok_or("the server has no K3s")?;
    let starting = Host { activity: Activity::Changing, phase: Phase::Joining(join.clone()), token: None, database: None, ..host };
    observation.nodes.insert(node.clone(), Status { installation: Installation::K3s(starting.into()), .. });
    assert_eq!(world.plan(&observation, &BTreeSet::new()), Err(Reason::NotReady([(node.clone(), None)].into())));
    Ok(())
}

#[rstest]
#[case::another_server(servers(["a", "b"]), |host: Host| host, Err(Reason::NotReady([("a".into(), None)].into())))]
#[case::an_agent(with_agent("b", ["a"]), |host: Host| host, Err(Reason::NotReady([("a".into(), None)].into())))]
#[case::nobody_as_its_settings_are_corrected(servers(["a", "b"]), outdated, Ok(Some(Action::Update { node: "a".into(), join: None })))]
#[case::nobody_with_ended_certificates(servers(["a", "b"]), |host: Host| Host { expiration: Some(ENDED), ..host }, Ok(Some(Action::Start { node: "a".into(), expiration: Some(ENDED), token: None })))]
fn a_server_that_answers_before_its_start_is_over_lets_in(
    #[case] declaration: Declaration,
    #[case] change: impl Fn(Host) -> Host,
    #[case] want: Result<Option<Action>, Reason>,
) -> Result<(), Box<dyn Error>> {
    let world = World::history([Declare(servers(["a"])), STEP, Declare(declaration)])?;
    assert_matches!(world.step(&BTreeSet::new())?, Ok(Some(Action::Join { .. })), "its start is over");
    let mut observation = world.observe();
    let server = observation.nodes.get_mut(&NodeName::from("a")).ok_or("the server is gone")?;
    let host = server.host().cloned().ok_or("the server has no K3s")?;
    server.installation = Installation::K3s(change(Host { activity: Activity::Changing, ..host }).into());
    assert_eq!(world.plan(&observation, &BTreeSet::new()), want);
    Ok(())
}

#[test]
fn nobody_leaves_before_a_server_leads_the_controllers_after_a_restart() -> Result<(), Box<dyn Error>> {
    let world = World::history(grown(servers(THREE), [Declare(upgraded())]))?;
    let next = |renewed: i64| {
        let control_plane = Ok([("kube-controller-manager".to_owned(), Timestamp::from_second(renewed)?)].into());
        Ok::<_, Box<dyn Error>>(world.plan(&Observation { control_plane, ..world.observe() }, &BTreeSet::new()))
    };
    assert_eq!(next(0)?, Err(Reason::Leaderless(["kube-controller-manager".to_owned()].into())), "services still list pods that ended");
    assert_eq!(next(1)?, Ok(Some(Action::Drain("a".into()))));
    Ok(())
}

// --- [LOST_HOSTS]

#[test]
fn servers_that_lost_their_disks_count_against_the_quorum() -> Result<(), Box<dyn Error>> {
    let world = World::history(grown(servers(THREE), []))?;
    let (mut observation, lost) = (world.observe(), ["b", "c"].map(NodeName::from));
    observation.control_plane = Err(None);
    observation.nodes.extend(lost.clone().map(|node| (node, Status { installation: Installation::None(NodeSystemInfo::default().into()), .. })));
    assert_eq!(world.plan(&observation, &BTreeSet::new()), Err(Reason::NoQuorum { away: lost.into(), failure: None }));
    Ok(())
}

#[test]
fn only_members_that_the_database_names_count_against_the_quorum() -> Result<(), Box<dyn Error>> {
    let next = |events: Vec<Event>, away: [&str; 2]| {
        let world = World::history(events)?;
        let mut observation = world.observe();
        observation.control_plane = Err(None);
        away.iter().for_each(|node| drop(observation.nodes.remove(&NodeName::from(*node))));
        Ok::<_, Box<dyn Error>>(world.plan(&observation, &BTreeSet::new()))
    };
    let never_joined = next(grown(servers(["a"]), [Declare(servers(THREE))]), ["b", "c"])?;
    assert_eq!(never_joined, Err(Reason::NotReady([("a".into(), None)].into())));
    let undeclared = next(grown(servers(THREE), [Declare(servers(["a"]))]), ["b", "c"])?;
    assert_eq!(undeclared, Err(Reason::NoQuorum { away: ["b", "c"].map(NodeName::from).into(), failure: None }));
    Ok(())
}

#[test]
fn a_silent_host_keeps_its_node_until_it_is_proven_to_have_stopped() -> Result<(), Box<dyn Error>> {
    let mut world = World::history(grown(servers(THREE), [PowerOff("c")]))?;
    assert_eq!(world.step(&BTreeSet::new())?, Err(Reason::Unanswered(["c".into()].into())));

    world = World::history(grown(servers(THREE), [Replace("c")]))?;
    let lost = world.step(&BTreeSet::new())??.ok_or("nothing is done about the lost server")?;
    assert_matches!(&lost, Action::Expel { node, .. } if *node == NodeName::from("c"));
    world.apply(&lost, Cut::Never)?;
    assert_eq!(world.step(&BTreeSet::new())?, Err(Reason::Unfenced("c".into())));

    let (mut observation, fenced) = (world.observe(), BTreeSet::from(["c".into()]));
    assert_eq!(world.plan(&observation, &fenced), Ok(Some(Action::TakeOutOfService("c".into()))));
    let registration = observation.nodes.get_mut(&NodeName::from("c")).and_then(|status| status.registration.as_mut());
    registration.ok_or("the node is gone")?.node.readiness = Readiness::Ready;
    assert_eq!(world.plan(&observation, &fenced), Err(Reason::Reporting("c".into())), "the cluster still hears from it");
    Ok(())
}

#[rstest]
#[case::a_host_that_never_ran_k3s(Installation::None(NodeSystemInfo::default().into()), &[], Err(Reason::Unfenced("c".into())))]
#[case::a_new_host_in_the_place_of_one_that_stopped(Installation::None(NodeSystemInfo::default().into()), &["c"], Ok(Some("a".into())))]
#[case::a_silent_host(Installation::Unknown, &["c"], Err(Reason::Unanswered(["c".into()].into())))]
fn a_return_to_a_snapshot_begins_beside(#[case] installation: Installation, #[case] fenced: &[&str], #[case] want: Result<Option<NodeName>, Reason>) -> Result<(), Box<dyn Error>> {
    let world = World::history(grown(servers(THREE), [Save, Recover]))?;
    let mut observation = world.observe();
    observation.nodes.insert("c".into(), Status { installation, .. });
    let planned = world.plan(&observation, &fenced.iter().map(|&node| node.into()).collect());
    let first = planned.map(|action| if let Some(Action::Halt { first, .. }) = action { Some(first) } else { None });
    assert_eq!(first, want);
    Ok(())
}

// --- [LOSS_OF_A_DOMAIN]

#[rstest]
#[case::a_zone_with_two_of_three(&[Some(1), Some(1), Some(2)], &[1])]
#[case::a_zone_for_each(&[Some(1), Some(2), Some(3)], &[])]
#[case::two_servers_in_two_zones(&[Some(1), Some(2)], &[1, 2])]
#[case::two_of_five(&[Some(1), Some(1), Some(2), Some(2), Some(3)], &[])]
#[case::a_server_in_an_unknown_zone(&[Some(1), Some(1), None], &[1])]
fn a_zone_is_fatal_when_its_loss_takes_the_quorum(#[case] zones: &[Option<u8>], #[case] fatal: &[u8]) {
    let servers = zones.iter().zip(HOSTS).filter_map(|(zone, server)| Some(((*zone)?, server)));
    assert_eq!(Quorum { voters: zones.len() }.fatal(servers).into_keys().collect::<Vec<_>>(), fatal);
}

// --- [RELEASES]

#[rstest]
#[case::next_minor(Server, Some((36, 8)), (37, 4), &[(Server, (36, 8)), (Agent, (36, 8))], Ok(()))]
#[case::beside_one_that_went_ahead(Server, Some((36, 8)), (37, 4), &[(Server, (36, 8)), (Server, (37, 4))], Ok(()))]
#[case::two_minors(Server, Some((36, 8)), (38, 0), &[(Server, (36, 8))], Err(UnsupportedStep::SkipsMinor { from: release(36, 8), to: release(38, 0) }))]
#[case::back(Server, Some((37, 4)), (37, 3), &[(Server, (37, 4))], Err(UnsupportedStep::Downgrade { from: release(37, 4), to: release(37, 3) }))]
#[case::agents_four_minors_behind(Server, Some((37, 4)), (38, 0), &[(Server, (37, 4)), (Agent, (34, 1))], Err(UnsupportedStep::TooOld { agent: release(34, 1), server: release(38, 0) }))]
#[case::an_agent_as_new_as_the_oldest_server(Agent, None, (36, 8), &[(Server, (36, 8)), (Server, (37, 4))], Ok(()))]
#[case::an_agent_newer_than_one_server(Agent, None, (37, 4), &[(Server, (36, 8)), (Server, (37, 4))], Err(UnsupportedStep::TooNew { agent: release(37, 4), server: release(36, 8) }))]
#[case::an_agent_four_minors_behind(Agent, None, (33, 5), &[(Server, (37, 4))], Err(UnsupportedStep::TooOld { agent: release(33, 5), server: release(37, 4) }))]
#[case::an_agent_beside_one_that_is_too_old(Agent, Some((33, 5)), (37, 4), &[(Server, (37, 4)), (Agent, (33, 5))], Ok(()))]
fn a_member_moves_within_the_skew_that_kubernetes_supports(
    #[case] role: Role,
    #[case] from: Option<(u16, u16)>,
    #[case] to: (u16, u16),
    #[case] members: &[(Role, (u16, u16))],
    #[case] want: Result<(), UnsupportedStep>,
) {
    let release = |(minor, patch): (u16, u16)| release(minor, patch);
    assert_eq!(release(to).supports(role, from.map(release), members.iter().map(|&(role, version)| (role, release(version)))), want);
}
