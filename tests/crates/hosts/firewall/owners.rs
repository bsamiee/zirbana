use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeSet;

use rstest::rstest;
use uuid::Uuid;
use zirbana_firewall::{Change, HostPolicy, Owners, Policy};

// --- [FIXTURES] ------------------------------------------------------------------------

const SSH: NonZero<u16> = NonZero::new(22).unwrap();

const OWN: Uuid = Uuid::from_u128(1);

const NEIGHBOR: Uuid = Uuid::from_u128(2);

fn operated(range: &str) -> Result<Policy, ipnet::AddrParseError> {
    let host = HostPolicy { ssh: SSH, operators: [range.parse()?].into(), public: BTreeSet::new(), admissions: BTreeSet::new(), forwarded: BTreeSet::new() };
    Ok(Policy { host: Some(host), ..Policy::default() })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nobody_guards(|_: [&Policy; 2]| Owners::default(), "203.0.113.7", true)]
#[case::its_policy_names(|[office, _]: [&Policy; 2]| Owners::default().with(OWN, Change::Set(office)), "198.51.100.7", true)]
#[case::its_policy_leaves_out(|[office, _]: [&Policy; 2]| Owners::default().with(OWN, Change::Set(office)), "203.0.113.7", false)]
#[case::a_neighbor_names(|[office, hotel]: [&Policy; 2]| Owners::default().with(NEIGHBOR, Change::Set(hotel)).with(OWN, Change::Set(office)), "203.0.113.7", true)]
#[case::its_former_policy_still_names(|[office, hotel]: [&Policy; 2]| Owners::default().with(OWN, Change::Set(hotel)).with(OWN, Change::Open(office)), "203.0.113.7", true)]
#[case::only_its_former_policy_named(|[office, hotel]: [&Policy; 2]| Owners::default().with(OWN, Change::Set(hotel)).with(OWN, Change::Set(office)), "203.0.113.7", false)]
#[case::is_its_own(|[office, _]: [&Policy; 2]| Owners::default().with(OWN, Change::Set(office)), "127.0.0.1", true)]
fn a_host_admits_a_login_from_an_address_that(#[case] owners: fn([&Policy; 2]) -> Owners, #[case] caller: &str, #[case] want: bool) -> Result<(), Box<dyn Error>> {
    let (office, hotel) = (operated("198.51.100.0/24")?, operated("203.0.113.0/24")?);
    let owners = owners([&office, &hotel]);
    assert_eq!(owners.admits(caller.parse()?, SSH.get()), want, "{owners:?}");
    Ok(())
}

#[test]
fn an_owner_that_leaves_takes_its_policies_and_leaves_those_of_a_neighbor() -> Result<(), Box<dyn Error>> {
    let (own, neighbor) = (operated("203.0.113.0/24")?, operated("198.51.100.0/24")?);
    let left = Owners::default().with(NEIGHBOR, Change::Set(&neighbor)).with(OWN, Change::Set(&own)).with(OWN, Change::Remove);
    assert_eq!(left, Owners::default().with(NEIGHBOR, Change::Set(&neighbor)));
    assert_eq!(left.policies(OWN), None);
    Ok(())
}
