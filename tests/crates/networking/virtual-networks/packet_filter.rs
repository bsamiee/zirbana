use core::assert_matches;
use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof};
use proptest::{property_test, sample::select};
use rstest::rstest;
use uuid::Uuid;
use zirbana_virtual_networks::resources::{Firewall, IngressRule, NativeRule, Ports, Protocol, Verdict};

// --- [VALUES] --------------------------------------------------------------------------

const SOURCES: [IpNet; 5] = [range([0, 0, 0, 0], 0), range([10, 0, 0, 0], 8), range([10, 0, 0, 0], 9), range([10, 128, 0, 0], 9), range([10, 1, 0, 0], 16)];

const CALLERS: [IpNet; 4] = [range([9, 9, 9, 9], 32), range([10, 0, 0, 1], 32), range([10, 1, 0, 1], 32), range([10, 200, 0, 1], 32)];

const LAST_PORT: u16 = 9;

// --- [FIXTURES] ------------------------------------------------------------------------

const fn range(address: [u8; 4], length: u8) -> IpNet {
    let [first, second, third, fourth] = address;
    IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(first, second, third, fourth)), length)
}

fn protocols() -> impl Strategy<Value = Protocol> {
    let ports = (0..=LAST_PORT, 0..=LAST_PORT).prop_filter_map("the first port is the lower one", |(first, last)| Some(Protocol::Tcp(Ports::new(first, last).ok()?)));
    prop_oneof![1 => Just(Protocol::Any), 1 => Just(Protocol::Icmp), 2 => ports]
}

fn native_rules() -> impl Strategy<Value = NativeRule> {
    let traffic = (protocols(), select(SOURCES.to_vec())).prop_map(|(protocol, source)| Some(BTreeSet::from([IngressRule { protocol, source }])));
    (select(vec![Verdict::Allow, Verdict::Deny, Verdict::Next]), traffic).prop_map(|(verdict, traffic)| NativeRule { verdict, traffic, text: String::new(), .. })
}

fn tcp((ports, source): (&str, &str)) -> Result<IngressRule, Box<dyn Error>> { Ok(IngressRule { protocol: Protocol::Tcp(ports.parse()?), source: source.parse()? }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RULES]

#[rstest]
#[case::halves_of_its_source(("443", "0.0.0.0/0"), &[("443", "0.0.0.0/1"), ("443", "128.0.0.0/1")], &[])]
#[case::adjoining_ports(("8000-8100", "0.0.0.0/0"), &[("8000-8050", "0.0.0.0/0"), ("8051-8100", "0.0.0.0/0")], &[])]
#[case::all_but_its_last_port(("8000-8101", "0.0.0.0/0"), &[("8000-8100", "0.0.0.0/0")], &[("8101", "0.0.0.0/0")])]
#[case::a_port_in_its_middle(("80-90", "10.0.0.0/8"), &[("85", "0.0.0.0/0")], &[("80-84", "10.0.0.0/8"), ("86-90", "10.0.0.0/8")])]
#[case::one_address_of_four(("22", "198.51.100.0/30"), &[("22", "198.51.100.1/32")], &[("22", "198.51.100.0/32"), ("22", "198.51.100.2/31")])]
#[case::another_port(("22", "203.0.113.7/32"), &[("443", "0.0.0.0/0")], &[("22", "203.0.113.7/32")])]
fn what_other_rules_take_from_a_rule_leaves_the_rest(#[case] rule: (&str, &str), #[case] taken: &[(&str, &str)], #[case] rest: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let taken = taken.iter().copied().map(tcp).collect::<Result<Vec<_>, _>>()?;
    let rest = rest.iter().copied().map(tcp).collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(tcp(rule)?.without(&taken).collect::<BTreeSet<_>>(), rest);
    Ok(())
}

#[rstest]
#[case::before_it(99, false)]
#[case::beside_it(100, false)]
#[case::after_it(101, true)]
fn a_denial_closes_a_rule_unless_it_stands_after_it(#[case] place: i32, #[case] is_admitted: bool) -> Result<(), Box<dyn Error>> {
    let (owner, ssh) = (Uuid::from_u128(4), tcp(("22", "203.0.113.7/32"))?);
    let everything = IngressRule { protocol: Protocol::Any, source: "0.0.0.0/0".parse()? };
    let own = NativeRule { mark: Some(owner), precedence: 100, traffic: Some(BTreeSet::from([ssh])), text: "ours".to_owned(), .. };
    let denial = NativeRule { precedence: place, verdict: Verdict::Deny, traffic: Some(BTreeSet::from([everything])), text: "by-hand".to_owned(), .. };
    let declared = BTreeSet::from([ssh]);
    let firewall = Firewall::read(Some(owner), [own, denial], &declared, |_| None);
    assert_eq!((firewall.admits(&ssh), firewall.obstacle(&declared).is_none()), (is_admitted, is_admitted));
    Ok(())
}

#[property_test]
fn traffic_goes_as_the_first_rule_decides_that_meets_it(#[strategy = vec(vec(native_rules(), 0..5), 1..4)] lists: Vec<Vec<NativeRule>>) {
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

#[test]
fn a_network_admits_what_every_part_of_it_admits() -> Result<(), Box<dyn Error>> {
    let [ssh, web, metrics] = [tcp(("22", "0.0.0.0/0"))?, tcp(("443", "0.0.0.0/0"))?, tcp(("9100", "0.0.0.0/0"))?];
    let own = Firewall { ingress: BTreeSet::from([metrics]), ..Firewall::default() };
    let parts = [Firewall { unmanaged: BTreeSet::from([ssh, web]), ..own.clone() }, Firewall { unmanaged: BTreeSet::from([web]), blocked: BTreeMap::from([(metrics, "by-hand".to_owned())]), ..own }];
    let whole = Firewall::across(parts);
    assert_eq!([ssh, web, metrics].map(|rule| whole.admits(&rule)), [false, true, false]);
    Ok(())
}

// --- [TEXT]

#[rstest]
#[case::backwards("443-22")]
#[case::a_service("https")]
fn text_that_names_no_ports_is_refused(#[case] text: &str) {
    assert_matches!(text.parse::<Ports>(), Err(_));
}

#[rstest]
#[case::every_protocol_at_one_port("*", &["22"], &["10.0.0.0/8"], &[(Protocol::Tcp(Ports::from(22)), "10.0.0.0/8"), (Protocol::Udp(Ports::from(22)), "10.0.0.0/8")])]
#[case::a_protocol_by_its_number("17", &["53"], &["198.51.100.4"], &[(Protocol::Udp(Ports::from(53)), "198.51.100.4/32")])]
#[case::everywhere("icmp", &[], &["*"], &[(Protocol::Icmp, "0.0.0.0/0"), (Protocol::Icmp, "::/0")])]
fn a_native_rule_reads_as_the_traffic_it_admits(#[case] protocol: &str, #[case] ports: &[&str], #[case] sources: &[&str], #[case] traffic: &[(Protocol, &str)]) -> Result<(), Box<dyn Error>> {
    let traffic = traffic.iter().map(|(protocol, source)| Ok::<_, Box<dyn Error>>(IngressRule { protocol: *protocol, source: source.parse()? })).collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(IngressRule::read(protocol, ports.iter().copied(), sources.iter().copied()), Some(traffic));
    Ok(())
}

#[rstest]
#[case::a_protocol_without_ports("esp", "*")]
#[case::a_named_source("tcp", "VirtualNetwork")]
fn a_native_rule_beyond_ports_and_ranges_reads_as_nothing(#[case] protocol: &str, #[case] source: &str) {
    assert_eq!(IngressRule::read(protocol, [], [source]), None);
}
