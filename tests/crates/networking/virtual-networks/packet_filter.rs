use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof};
use proptest::{property_test, sample::select};
use rstest::rstest;
use uuid::Uuid;
use zirbana_virtual_networks::resources::{Firewall, IngressRule, InternetAccess, NativeRule, Ports, Protocol, Verdict};

// --- [VALUES] --------------------------------------------------------------------------

const LAST_PORT: u16 = 9;

// --- [FIXTURES] ------------------------------------------------------------------------

const fn range(address: [u8; 4], length: u8) -> IpNet {
    let [first, second, third, fourth] = address;
    IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(first, second, third, fourth)), length)
}

fn protocols() -> impl Strategy<Value = Protocol> {
    let ports = (0..=LAST_PORT, 0..=LAST_PORT).prop_filter_map("the first port is the lower one", |(first, last)| Some(Protocol::Tcp(Ports::new(first, last)?)));
    prop_oneof![1 => Just(Protocol::Any), 1 => Just(Protocol::Icmp), 2 => ports]
}

fn native_rules() -> impl Strategy<Value = NativeRule> {
    const SOURCES: [IpNet; 5] = [range([0, 0, 0, 0], 0), range([10, 0, 0, 0], 8), range([10, 0, 0, 0], 9), range([10, 128, 0, 0], 9), range([10, 1, 0, 0], 16)];
    let traffic = (protocols(), select(SOURCES.to_vec())).prop_map(|(protocol, source)| Some(BTreeSet::from([IngressRule { protocol, source }])));
    (select(vec![Verdict::Allow, Verdict::Deny, Verdict::Next]), traffic).prop_map(|(verdict, traffic)| NativeRule { verdict, traffic, text: String::new(), .. })
}

fn tcp((ports, source): (&str, &str)) -> Result<IngressRule, Box<dyn Error>> { Ok(IngressRule { protocol: Protocol::Tcp(ports.parse()?), source: source.parse()? }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ACCESS]

#[rstest]
#[case::before_it(("22", "203.0.113.7/32"), &[(99, "*", "0.0.0.0/0")], false)]
#[case::beside_it(("22", "203.0.113.7/32"), &[(100, "*", "0.0.0.0/0")], false)]
#[case::after_it(("22", "203.0.113.7/32"), &[(101, "*", "0.0.0.0/0")], true)]
#[case::halves_of_its_source(("443", "0.0.0.0/0"), &[(99, "443", "0.0.0.0/1"), (99, "443", "128.0.0.0/1")], false)]
#[case::adjoining_ports(("8000-8100", "0.0.0.0/0"), &[(99, "8000-8050", "0.0.0.0/0"), (99, "8051-8100", "0.0.0.0/0")], false)]
#[case::all_but_its_last_port(("8000-8101", "0.0.0.0/0"), &[(99, "8000-8050", "0.0.0.0/0"), (99, "8051-8100", "0.0.0.0/0")], true)]
fn denials_close_a_rule_that_they_cover_together_before_it(#[case] rule: (&str, &str), #[case] denials: &[(i32, &str, &str)], #[case] is_admitted: bool) -> Result<(), Box<dyn Error>> {
    let (owner, rule) = (Uuid::from_u128(4), tcp(rule)?);
    let own = NativeRule { mark: Some(owner), precedence: 100, traffic: Some(BTreeSet::from([rule])), text: "ours".to_owned(), .. };
    let denials = denials.iter().map(|&(precedence, ports, source)| {
        let traffic = Some(BTreeSet::from([tcp((ports, source))?]));
        Ok(NativeRule { precedence, verdict: Verdict::Deny, traffic, text: "by-hand".to_owned(), .. })
    });
    let rules = iter::once(Ok(own)).chain(denials).collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let firewall = Firewall::read(Some(owner), rules, &BTreeSet::from([rule]), |_| None);
    assert_eq!((firewall.admits(&rule), firewall.blocked.is_empty()), (is_admitted, is_admitted));
    Ok(())
}

#[rstest]
#[case::through_a_rule_that_closes("203.0.113.7", None, true)]
#[case::through_a_rule_that_stays("198.51.100.4", None, false)]
#[case::through_no_rule("192.0.2.1", None, false)]
#[case::through_the_rule_of_another_owner("203.0.113.7", Some(Verdict::Allow), false)]
#[case::behind_the_denial_of_another_owner("203.0.113.7", Some(Verdict::Deny), false)]
fn a_change_shuts_out_a_caller_who_enters_before_it_and_not_after(#[case] caller: IpAddr, #[case] by_hand: Option<Verdict>, #[case] is_shut_out: bool) -> Result<(), Box<dyn Error>> {
    let (owner, [kept, closing, office]) = (Uuid::from_u128(4), [tcp(("22", "198.51.100.0/24"))?, tcp(("22", "203.0.113.0/28"))?, tcp(("22", "203.0.113.0/24"))?]);
    let own = NativeRule { mark: Some(owner), precedence: 200, traffic: Some(BTreeSet::from([kept, closing])), text: "ours".to_owned(), .. };
    let other = by_hand.map(|verdict| NativeRule { verdict, precedence: 100, traffic: Some(BTreeSet::from([office])), text: "by-hand".to_owned(), .. });
    let desired = BTreeSet::from([kept]);
    let observed = Firewall::read(Some(owner), iter::once(own).chain(other), &desired, |_| None);
    let access = InternetAccess { operators: desired.clone(), desired, ready: true, observed };
    assert_eq!(access.shuts_out(caller, NonZero::new(22).ok_or("no port")?), is_shut_out);
    Ok(())
}

#[test]
fn a_network_admits_what_every_part_of_it_admits() -> Result<(), Box<dyn Error>> {
    let [ssh, web, metrics] = [tcp(("22", "0.0.0.0/0"))?, tcp(("443", "0.0.0.0/0"))?, tcp(("9100", "0.0.0.0/0"))?];
    let own = Firewall { ingress: BTreeSet::from([metrics]), ..Firewall::default() };
    let parts = [Firewall { unmanaged: BTreeSet::from([ssh, web]), ..own.clone() }, Firewall { unmanaged: BTreeSet::from([web]), blocked: BTreeMap::from([(metrics, "by-hand".to_owned())]), ..own }];
    let whole = Firewall::across(parts);
    assert_eq!([ssh, web, metrics].map(|rule| whole.admits(&rule)), [false, true, false]);
    Ok(())
}

// --- [ORDER]

#[property_test]
fn traffic_goes_as_the_first_rule_decides_that_meets_it(#[strategy = vec(vec(native_rules(), 0..5), 1..4)] lists: Vec<Vec<NativeRule>>) {
    const CALLERS: [IpNet; 4] = [range([9, 9, 9, 9], 32), range([10, 0, 0, 1], 32), range([10, 1, 0, 1], 32), range([10, 200, 0, 1], 32)];
    let evaluated = NativeRule::evaluated(lists.clone()).collect::<Vec<_>>();
    let packets = (0..=LAST_PORT).map(|port| Protocol::Tcp(port.into())).chain([Protocol::Icmp]).flat_map(|protocol| CALLERS.map(|source| IngressRule { protocol, source }));
    for packet in packets {
        let meets = |rule: &&NativeRule| rule.traffic.iter().flatten().any(|part| part.covers(&packet));
        let first = lists.iter().find_map(|list| list.iter().find(meets).map(|rule| rule.verdict).filter(|verdict| *verdict != Verdict::Next));
        let decided = evaluated.iter().filter(meets).map(|rule| rule.verdict).collect::<Vec<_>>();
        prop_assert_eq!(decided, Vec::from_iter(first), "{}", packet);
    }
}

#[rstest]
#[case::skipped_for_some_machines(Verdict::Next, None, "open")]
#[case::inspected_on_its_way(Verdict::Inspect, Some(("22", "0.0.0.0/0")), "earlier")]
fn traffic_that_an_earlier_rule_may_stop_counts_as_closed(#[case] verdict: Verdict, #[case] traffic: Option<(&str, &str)>, #[case] told: &str) -> Result<(), Box<dyn Error>> {
    let ssh = tcp(("22", "203.0.113.7/32"))?;
    let earlier = NativeRule { verdict, traffic: traffic.map(tcp).transpose()?.map(|rule| BTreeSet::from([rule])), text: "earlier".to_owned(), .. };
    let open = NativeRule { traffic: Some(BTreeSet::from([ssh])), text: "open".to_owned(), .. };
    let firewall = Firewall::read(None, NativeRule::evaluated([[earlier, open]]), &BTreeSet::new(), |_| None);
    assert_eq!((firewall.admits(&ssh), firewall.undecoded), (false, BTreeSet::from([told.to_owned()])));
    Ok(())
}

// --- [TEXT]

#[rstest]
#[case::every_protocol_at_one_port("*", &["22"], "10.0.0.0/8", Some("tcp 22 from 10.0.0.0/8, udp 22 from 10.0.0.0/8"))]
#[case::a_protocol_by_its_number("17", &["53"], "198.51.100.4", Some("udp 53 from 198.51.100.4/32"))]
#[case::everywhere("icmp", &[], "*", Some("icmp from 0.0.0.0/0, icmp from ::/0"))]
#[case::a_protocol_without_ports("esp", &[], "*", None)]
#[case::a_named_source("tcp", &[], "VirtualNetwork", None)]
fn a_native_rule_reads_as_the_traffic_it_admits(#[case] protocol: &str, #[case] ports: &[&str], #[case] source: &str, #[case] want: Option<&str>) {
    let traffic = IngressRule::read(protocol, ports.iter().copied(), [source]).map(|rules| rules.iter().join(", "));
    assert_eq!(traffic.as_deref(), want);
}
