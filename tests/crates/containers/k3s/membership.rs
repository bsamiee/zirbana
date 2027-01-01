use core::assert_matches;
use core::{error::Error, iter};

use jiff::Timestamp;
use proptest::prelude::{Just, Strategy, prop, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use zirbana_k3s::configuration::Role::{self, Agent, Server};
use zirbana_k3s::configuration::{Join, NodeName, Phase};
use zirbana_k3s::members::{Activity, Expiration, Host};
use zirbana_k3s::membership::{Action, Quorum, Reason};
use zirbana_k3s::observation::{Installation, Observation, Seat, Status};
use zirbana_k3s::release::{UnsupportedStep, Version};
use zirbana_k3s_tests::{NEWER, OLDER};
use zirbana_kubernetes::nodes::Readiness;

use crate::world::Event::{Declare, Displace, Expire, Outage, PowerOff, PowerOn, Recover, Replace, Save, Stop};
use crate::world::{AUTHORITY, Cut, Declaration, Event, HOSTS, TOKENS, World, address};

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

fn grown(first: Declaration, events: impl IntoIterator<Item = Event>) -> Vec<Event> {
    let steps = iter::repeat_n(STEP, first.servers.len() + first.agents.len());
    iter::once(Declare(first)).chain(steps).chain(events).collect()
}

// --- [OBSERVATIONS]

fn host<'seen>(seen: &'seen mut Observation, node: &str) -> Option<&'seen mut Host> {
    match seen.nodes.get_mut(&NodeName::from(node))? {
        Status { installation: Installation::K3s(host), .. } => Some(host),
        Status { .. } => None,
    }
}

// --- [STRATEGIES]

fn declarations() -> impl Strategy<Value = Declaration> {
    (Just(HOSTS.to_vec()).prop_shuffle(), 1..=4_usize, 0..=2_usize, select(vec![OLDER, NEWER]), select(TOKENS.to_vec())).prop_map(|(hosts, servers, agents, release, token)| {
        let (servers, others) = hosts.split_at(servers);
        Declaration { servers: servers.into(), agents: others.iter().copied().take(agents).collect(), release, token, .. }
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

#[rstest]
#[case::the_only_entrance_of_an_agent_has_not_ended_its_start(
    grown(servers(["a"]), [Declare(with_agent("b", ["a"]))]),
    |seen: &mut Observation| host(seen, "a").into_iter().for_each(|host| host.activity = Activity::Changing),
    Err(Reason::NotReady([("a".into(), None)].into()))
)]
#[case::the_only_entrance_fails_to_start_with_outdated_settings(
    grown(servers(["a"]), [Declare(servers(["a", "b"]))]),
    |seen: &mut Observation| {
        if let Some(Host { activity, started: Some(started), failure, .. }) = host(seen, "a") {
            (*activity, started.revision, *failure) = (Activity::Changing, "former".to_owned(), Some("unknown option".to_owned()));
        }
    },
    Ok(Some(Action::Install { node: "a".into(), phase: Phase::Voting }))
)]
#[case::another_server_joins(
    grown(servers(["a"]), [Declare(servers(THREE)), STEP]),
    |seen: &mut Observation| {
        if let Some(Status { installation: Installation::K3s(host), seat, registration, .. }) = seen.nodes.get_mut(&NodeName::from("b")) {
            let phase = Phase::Joining(Join { server: address("a"), authority: AUTHORITY.to_owned() });
            (host.activity, host.phase, host.database, *seat, *registration) = (Activity::Changing, phase, None, None, None);
        }
    },
    Err(Reason::NotReady([("b".into(), None)].into()))
)]
#[case::nobody_has_led_the_controllers_since_a_restart(
    grown(servers(THREE), [Declare(upgraded())]),
    |seen: &mut Observation| seen.control_plane = Ok([("kube-controller-manager".to_owned(), Timestamp::UNIX_EPOCH)].into()),
    Err(Reason::Leaderless(["kube-controller-manager".to_owned()].into()))
)]
#[case::two_of_three_servers_have_lost_their_disks(
    grown(servers(THREE), [Declare(upgraded())]),
    |seen: &mut Observation| {
        seen.control_plane = Err(None);
        seen.nodes.extend(["b", "c"].map(|node| (NodeName::from(node), Status { declared: Some(Server), installation: Installation::None(Box::default()), .. })));
    },
    Err(Reason::NoQuorum { away: ["b", "c"].map(NodeName::from).into(), failure: None })
)]
#[case::the_only_member_is_silent_before_others_join(
    grown(servers(["a"]), [Declare(servers(THREE))]),
    |seen: &mut Observation| seen.control_plane = Err(None),
    Err(Reason::NotReady([("a".into(), None)].into()))
)]
#[case::members_that_nobody_declares_are_gone(
    grown(servers(THREE), [Declare(servers(["a"]))]),
    |seen: &mut Observation| {
        seen.control_plane = Err(None);
        seen.nodes.retain(|node, _| *node == NodeName::from("a"));
    },
    Err(Reason::NoQuorum { away: ["b", "c"].map(NodeName::from).into(), failure: None })
)]
#[case::a_recorded_cluster_has_lost_every_server(
    grown(servers(["a"]), [Declare(Declaration { is_founded: true, ..servers(THREE) })]),
    |seen: &mut Observation| {
        seen.control_plane = Err(None);
        seen.nodes.values_mut().for_each(|status| (status.installation, status.seat, status.registration) = (Installation::None(Box::default()), None, None));
    },
    Err(Reason::Stateless)
)]
#[case::a_server_answers_for_another_cluster(
    grown(servers(THREE), [Declare(upgraded())]),
    |seen: &mut Observation| seen.nodes.entry("c".into()).or_default().seat = Some(Seat::OtherCluster),
    Err(Reason::OtherCluster(["c".into()].into()))
)]
#[case::a_host_that_was_to_have_stopped_still_reports(
    grown(servers(THREE), [Replace("c"), STEP]),
    |seen: &mut Observation| {
        if let Some(Status { registration: Some(registration), .. }) = seen.nodes.get_mut(&NodeName::from("c")) {
            registration.node.readiness = Readiness::Ready;
        }
    },
    Err(Reason::Reporting("c".into()))
)]
fn a_cluster_finds_its_next_step_while(#[case] events: Vec<Event>, #[case] change: fn(&mut Observation), #[case] want: Result<Option<Action>, Reason>) -> Result<(), Box<dyn Error>> {
    let world = World::history(events)?;
    let mut observation = world.observe();
    let planned = world.plan(&observation);
    assert_matches!(planned, Ok(Some(_)), "the cluster goes on without it");
    change(&mut observation);
    assert_eq!(world.plan(&observation), want, "in place of {planned:?}");
    Ok(())
}

#[rstest]
#[case::server(servers(["a", "b"]))]
#[case::agent(with_agent("b", ["a"]))]
fn a_host_joins_once_all_it_uses_admits_it(#[case] declared: Declaration) -> Result<(), Box<dyn Error>> {
    let mut world = World::history(grown(servers(["a"]), [Declare(declared)]))?;
    let observation = world.observe();
    assert_matches!(world.plan(&observation), Ok(Some(Action::Install { node, .. })) if node == NodeName::from("b"));
    world.unadmitted.insert("b".into());
    assert_eq!(world.plan(&observation), Err(Reason::Unadmitted("b".into())));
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
