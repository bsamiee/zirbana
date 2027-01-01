use core::error::Error;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use rstest::rstest;
use uuid::Uuid;
use zirbana_firewall::{Change, HostPolicy, IngressRule, Owners, Policy, Protocol, Source};

// --- [VALUES] --------------------------------------------------------------------------

const OWN: Uuid = Uuid::from_u128(1);
const NEIGHBOR: Uuid = Uuid::from_u128(2);

// --- [FIXTURES] ------------------------------------------------------------------------

fn operated(range: &str) -> Result<Policy, ipnet::AddrParseError> {
    let ssh = const { NonZero::new(22).unwrap() };
    let host = HostPolicy { ssh: [ssh].into(), admissions: [IngressRule { protocol: Protocol::Tcp(ssh.into()), source: range.parse()? }].into(), ..HostPolicy::default() };
    Ok(Policy { host: Some(host), ..Policy::NONE })
}

fn published(sources: &[&str]) -> Result<Policy, ipnet::AddrParseError> {
    let sources = sources.iter().map(|range| Ok(Source { range: range.parse()?, interface: None })).collect::<Result<BTreeSet<_>, _>>()?;
    Ok(Policy { published: [(SocketAddr::from(([10, 0, 0, 2], 5432)), sources)].into(), ..Policy::NONE })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nobody_guards(|_: [&Policy; 2]| Owners::default(), "203.0.113.7", true)]
#[case::its_policy_names(|[office, _]: [&Policy; 2]| Owners::default().with(OWN, Change::Set, office), "198.51.100.7", true)]
#[case::its_policy_leaves_out(|[office, _]: [&Policy; 2]| Owners::default().with(OWN, Change::Set, office), "203.0.113.7", false)]
#[case::a_neighbor_names(|[office, hotel]: [&Policy; 2]| Owners::default().with(NEIGHBOR, Change::Set, hotel).with(OWN, Change::Set, office), "203.0.113.7", true)]
#[case::its_former_policy_still_names(|[office, hotel]: [&Policy; 2]| Owners::default().with(OWN, Change::Set, hotel).with(OWN, Change::Open, office), "203.0.113.7", true)]
#[case::only_its_former_policy_named(|[office, hotel]: [&Policy; 2]| Owners::default().with(OWN, Change::Set, hotel).with(OWN, Change::Set, office), "203.0.113.7", false)]
#[case::is_its_own(|[office, _]: [&Policy; 2]| Owners::default().with(OWN, Change::Set, office), "127.0.0.1", true)]
#[case::its_policy_names_for_another_port(|[office, _]: [&Policy; 2]| Owners::default().with(OWN, Change::Set, office), "198.51.100.7", false, 2222)]
fn a_host_admits_a_login_from_an_address_that(#[case] owners: fn([&Policy; 2]) -> Owners, #[case] caller: &str, #[case] want: bool, #[case(default(22))] port: u16) -> Result<(), Box<dyn Error>> {
    let (office, hotel) = (operated("198.51.100.0/24")?, operated("203.0.113.0/24")?);
    let owners = owners([&office, &hotel]);
    assert_eq!(owners.admits(caller.parse()?, port), want, "{owners:?}");
    Ok(())
}

#[test]
fn a_port_that_opens_admits_the_callers_of_both_policies() -> Result<(), Box<dyn Error>> {
    let (closed, one, other, both) = (published(&[])?, published(&["10.0.0.0/24"])?, published(&["10.1.0.0/24"])?, published(&["10.0.0.0/24", "10.1.0.0/24"])?);
    let openings = |policy: &Policy| policy.published.iter().flat_map(|(socket, sources)| sources.iter().map(|source| (*socket, source.clone()))).collect::<Vec<_>>();
    assert_eq!([Policy::publishing(closed.published.keys().copied(), []), Policy::publishing([], openings(&both))], [closed.clone(), both.clone()]);
    assert_eq!(Change::Open.apply(&one, &other), both);
    assert_eq!(Change::Open.apply(&one, &closed), one);
    assert_eq!(Change::Open.apply(&Policy::NONE, &closed), closed, "a port that admits nobody has a rule too");
    Ok(())
}
