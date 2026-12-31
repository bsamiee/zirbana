use core::assert_matches;
use core::{error::Error, iter};
use std::collections::BTreeSet;

use jiff::Timestamp;
use proptest::prelude::{Just, Strategy, prop, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use zirbana_k3s::configuration::Role::{self, Agent, Server};
use zirbana_k3s::configuration::{NodeName, Phase};
use zirbana_k3s::members::{Activity, Database, Expiration, Host, Started};
use zirbana_k3s::membership::{Action, Exposure, Installation, Reason, Step, System};
use zirbana_k3s::release::{UnsupportedStep, Version};
use zirbana_kubernetes::nodes::Readiness;

use crate::world::Event::{Declare, Displace, Expire, Outage, PowerOff, PowerOn, Replace, Stop};
use crate::world::{Cut, Declaration, Event, HOSTS, NEWER, OLDER, TOKENS, World};

// --- [VALUES] --------------------------------------------------------------------------

const THREE: [&str; 3] = ["a", "b", "c"];

const STEP: Event = Event::Step(Cut::Never);

const ENDED: Expiration = Expiration::Passed(Timestamp::UNIX_EPOCH);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn servers<const COUNT: usize>(servers: [&'static str; COUNT]) -> Declaration { Declaration { servers: servers.into(), .. } }

fn with_agent<const COUNT: usize>(agent: &'static str, others: [&'static str; COUNT]) -> Declaration { Declaration { agents: vec![agent], ..servers(others) } }

fn upgraded() -> Declaration { Declaration { release: NEWER, ..servers(THREE) } }

fn rotated() -> Declaration { Declaration { token: "second", ..servers(THREE) } }

fn grown(first: Declaration, events: impl IntoIterator<Item = Event>) -> Vec<Event> {
    let steps = iter::repeat_n(STEP, first.servers.len() + first.agents.len());
    iter::once(Declare(first)).chain(steps).chain(events).collect()
}

const fn release(minor: u16, patch: u16) -> Version { Version { major: 1, minor, patch, revision: 1 } }

fn outdated(host: Host) -> Host { Host { started: host.started.map(|started| Started { revision: "former".to_owned(), ..started }), failure: Some("unknown option".to_owned()), ..host } }

fn action(step: Step) -> Result<Action, Step> {
    match step {
        Step::Run(command) => Ok(command.action().clone()),
        step => Err(step),
    }
}

// --- [HISTORIES]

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
        15 => Just(Event::Step(Cut::BeforeStart)),
        15 => Just(Event::Step(Cut::BeforeConfirmation)),
        12 => declarations().prop_map(Declare),
        4 => host().prop_map(PowerOff),
        4 => host().prop_map(PowerOn),
        4 => host().prop_map(Stop),
        4 => host().prop_map(Replace),
        4 => host().prop_map(Displace),
        8 => (host(), select(expirations)).prop_map(|(host, expiration)| Expire(host, expiration)),
        5 => Just(Outage),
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
#[case::certificates_that_ended_before_an_upgrade(servers(THREE), [Expire("c", ENDED), Declare(upgraded())])]
fn a_cluster_gets_to_its_declaration_after(#[case] first: Declaration, #[case] events: impl IntoIterator<Item = Event>) -> Result<(), Box<dyn Error>> {
    Ok(World::history(grown(first, events))?.settle()?)
}

#[test]
fn a_founder_that_was_interrupted_starts_once_more_so_that_it_never_founds_a_second_cluster() -> Result<(), Box<dyn Error>> {
    let world = World::history([Declare(servers(["a"])), Event::Step(Cut::BeforeConfirmation)])?;
    assert_eq!(action(world.step(&BTreeSet::new())?), Ok(Action::Update { node: "a".into(), join: None }));
    Ok(world.settle()?)
}

#[test]
fn one_server_joins_at_a_time() -> Result<(), Box<dyn Error>> {
    let mut world = World::history([Declare(servers(["a"])), STEP, Declare(servers(THREE))])?;
    let joining = action(world.step(&BTreeSet::new())?).map_err(|step| step.to_string())?;
    let Action::Join { node, join, .. } = &joining else { return Err(format!("a server should join, not: {joining}").into()) };
    world.apply(&joining, Cut::Never)?;
    let mut observation = world.observe();
    let control_plane = observation.control_plane.as_mut().map_err(|failure| format!("{failure:?}"))?;
    control_plane.voters.remove(node);
    control_plane.nodes.remove(node);
    let host = observation.hosts.get(node).and_then(Installation::host).cloned().ok_or("the server has no K3s")?;
    let starting = Host { activity: Activity::Starting, phase: Phase::Joining(join.clone()), token: None, database: Database::None, ..host };
    observation.hosts.insert(node.clone(), Installation::K3s(starting.into()));
    assert_eq!(world.topology.next(&observation, &BTreeSet::new()), Step::Wait(Reason::NotReady([(node.clone(), None)].into())));
    Ok(())
}

#[rstest]
#[case::another_server(servers(["a", "b"]), |host: Host| host, Err(Step::Wait(Reason::NotReady([("a".into(), None)].into()))))]
#[case::an_agent(with_agent("b", ["a"]), |host: Host| host, Err(Step::Wait(Reason::NotReady([("a".into(), None)].into()))))]
#[case::nobody_as_its_settings_are_corrected(servers(["a", "b"]), outdated, Ok(Action::Update { node: "a".into(), join: None }))]
#[case::nobody_with_ended_certificates(servers(["a", "b"]), |host: Host| Host { expiration: Some(ENDED), ..host }, Ok(Action::Start { nodes: ["a".into()].into(), role: Server, cause: Some(ENDED) }))]
fn a_server_that_answers_before_its_start_is_over_lets_in(#[case] declaration: Declaration, #[case] change: impl Fn(Host) -> Host, #[case] want: Result<Action, Step>) -> Result<(), Box<dyn Error>> {
    let world = World::history([Declare(servers(["a"])), STEP, Declare(declaration)])?;
    assert_matches!(action(world.step(&BTreeSet::new())?), Ok(Action::Join { .. }), "its start is over");
    let mut observation = world.observe();
    let host = observation.hosts.get(&NodeName::from("a")).and_then(Installation::host).cloned().ok_or("the server has no K3s")?;
    observation.hosts.insert("a".into(), Installation::K3s(change(Host { activity: Activity::Starting, ..host }).into()));
    assert_eq!(action(world.topology.next(&observation, &BTreeSet::new())), want);
    Ok(())
}

#[test]
fn nobody_leaves_before_a_server_leads_the_controllers_after_a_restart() -> Result<(), Box<dyn Error>> {
    let world = World::history(grown(servers(THREE), [Declare(upgraded())]))?;
    let next = |renewed: i64| {
        let mut observation = world.observe();
        let control_plane = observation.control_plane.as_mut().map_err(|failure| format!("{failure:?}"))?;
        control_plane.renewals = [("kube-controller-manager".to_owned(), Timestamp::from_second(renewed)?)].into();
        Ok::<_, Box<dyn Error>>(action(world.topology.next(&observation, &BTreeSet::new())))
    };
    assert_eq!(next(0)?, Err(Step::Wait(Reason::Leaderless(["kube-controller-manager".to_owned()].into()))), "services still list pods that ended");
    assert_eq!(next(1)?, Ok(Action::Drain("a".into())));
    Ok(())
}

// --- [LOST_HOSTS]

#[test]
fn servers_that_lost_their_disks_count_against_the_quorum() -> Result<(), Box<dyn Error>> {
    let world = World::history(grown(servers(THREE), []))?;
    let (mut observation, lost) = (world.observe(), ["b", "c"].map(NodeName::from));
    observation.control_plane = Err(None);
    observation.hosts.extend(lost.clone().map(|node| (node, Installation::None(System { machine_id: None, boot_id: None, uuid: None }))));
    assert_eq!(world.topology.next(&observation, &BTreeSet::new()), Step::Wait(Reason::NoQuorum { away: lost.into(), failure: None }));
    Ok(())
}

#[test]
fn only_members_that_the_database_names_count_against_the_quorum() -> Result<(), Box<dyn Error>> {
    let next = |events: Vec<Event>, away: [&str; 2]| {
        let world = World::history(events)?;
        let mut observation = world.observe();
        observation.control_plane = Err(None);
        away.iter().for_each(|node| drop(observation.hosts.remove(&NodeName::from(*node))));
        Ok::<_, Box<dyn Error>>(world.topology.next(&observation, &BTreeSet::new()))
    };
    let never_joined = next(grown(servers(["a"]), [Declare(servers(THREE))]), ["b", "c"])?;
    assert_eq!(never_joined, Step::Wait(Reason::NotReady([("a".into(), None)].into())));
    let undeclared = next(grown(servers(THREE), [Declare(servers(["a"]))]), ["b", "c"])?;
    assert_eq!(undeclared, Step::Wait(Reason::NoQuorum { away: ["b", "c"].map(NodeName::from).into(), failure: None }));
    Ok(())
}

#[test]
fn a_silent_host_keeps_its_node_until_it_is_proven_to_have_stopped() -> Result<(), Box<dyn Error>> {
    let mut world = World::history(grown(servers(THREE), [PowerOff("c")]))?;
    assert_eq!(action(world.step(&BTreeSet::new())?), Err(Step::Wait(Reason::Unanswered(["c".into()].into()))));

    world = World::history(grown(servers(THREE), [Replace("c")]))?;
    let lost = action(world.step(&BTreeSet::new())?).map_err(|step| step.to_string())?;
    assert_matches!(&lost, Action::Expel { node, .. } if *node == NodeName::from("c"));
    world.apply(&lost, Cut::Never)?;
    assert_eq!(action(world.step(&BTreeSet::new())?), Err(Step::Wait(Reason::Unfenced("c".into()))));

    let (mut observation, fenced) = (world.observe(), BTreeSet::from(["c".into()]));
    assert_eq!(action(world.topology.next(&observation, &fenced)), Ok(Action::TakeOutOfService("c".into())));
    let nodes = observation.control_plane.as_mut().map_err(|failure| format!("{failure:?}"))?;
    nodes.nodes.get_mut(&NodeName::from("c")).ok_or("the node is gone")?.node.readiness = Readiness::Ready;
    assert_eq!(action(world.topology.next(&observation, &fenced)), Err(Step::Wait(Reason::Reporting("c".into()))), "the cluster still hears from it");
    Ok(())
}

// --- [LOSS_OF_A_DOMAIN]

#[rstest]
#[case::a_zone_with_two_of_three([Some(1), Some(1), Some(2)], &[1], 0)]
#[case::a_zone_for_each([Some(1), Some(2), Some(3)], &[], 0)]
#[case::two_servers_in_two_zones([Some(1), Some(2)], &[1, 2], 0)]
#[case::two_of_five([Some(1), Some(1), Some(2), Some(2), Some(3)], &[], 0)]
#[case::a_server_in_an_unknown_zone([Some(1), Some(1), None], &[1], 1)]
fn a_zone_is_fatal_when_its_loss_takes_the_quorum(#[case] zones: impl IntoIterator<Item = Option<u8>>, #[case] fatal: &[u8], #[case] unknown: usize) {
    let exposure = Exposure::new(HOSTS.into_iter().map(NodeName::from).zip(zones));
    assert_eq!((exposure.fatal.keys().copied().collect::<Vec<_>>(), exposure.unknown.len()), (fatal.to_vec(), unknown));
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
