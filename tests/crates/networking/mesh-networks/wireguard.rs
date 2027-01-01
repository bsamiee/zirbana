use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, nebts};
use rstest::rstest;
use uuid::Uuid;
use zirbana_mesh_networks::wireguard::{Member, Network, Peer, RangeFull, Settings, admissions, free_range};
use zirbana_mesh_networks::{Mesh, MeshError, Prerequisite};
use zirbana_reachability::networks::{self, Attachment, Host, Interface, NetworkIdentity};
use zirbana_reachability::rules::{IngressRule, Protocol};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Site {
    office: Option<&'static str> = None,
    overlay: Option<&'static str> = None,
    public: &'static [&'static str] = &[],
    egress: Option<&'static [&'static str]> = Some(&[]),
    relays: bool = false,
}

// --- [VALUES] --------------------------------------------------------------------------

const BEHIND_NAT: Site = Site { egress: Some(&["198.51.100.7"]), .. };
const HOSTED: Site = Site { public: &["203.0.113.1"], egress: Some(&["203.0.113.1"]), .. };
const HUB: Site = Site { relays: true, ..HOSTED };

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn prerequisites(network: Network) -> Result<BTreeSet<Prerequisite>, MeshError> { Mesh::from(network).prerequisites().await }

// --- [FIXTURES] ------------------------------------------------------------------------

fn member(name: &str, site: Site) -> Result<Member, Box<dyn Error>> {
    let attached = |network: &str, range: &str, identity: Option<NetworkIdentity>, address: &str| {
        let range = range.parse::<IpNet>()?;
        let network = networks::Network { name: network.to_owned(), declared_by: "shop".to_owned(), identity, prefixes: [range].into(), .. };
        Ok::<_, Box<dyn Error>>(Interface::new(network, Attachment { range, address: Some(address.parse()?) }))
    };
    let overlay = site.overlay.map(|address| attached("overlay", "100.64.0.0/10", Some(NetworkIdentity::Mesh("overlay".to_owned())), address));
    let office = site.office.map(|address| attached("office", "10.0.0.0/24", None, address));
    let interfaces = overlay.into_iter().chain(office).collect::<Result<Vec<_>, _>>()?;
    let addresses = interfaces.iter().filter_map(|interface| interface.attachment.address).collect();
    let egress = site.egress.map(|addresses| addresses.iter().map(|address| address.parse::<IpAddr>().map(IpNet::from)).collect::<Result<BTreeSet<_>, _>>()).transpose()?;
    let host = Host { id: name.to_owned(), addresses, egress, interfaces };
    let public = site.public.iter().map(|address| address.parse()).collect::<Result<_, _>>()?;
    Ok(Member { host, public, key: None, machine: None, relays: site.relays })
}

fn members(sites: &[(&str, Site)]) -> Result<Vec<Member>, Box<dyn Error>> { sites.iter().map(|&(name, site)| member(name, site)).collect() }
const fn range(network: u8, prefix: u8) -> Ipv4Net { Ipv4Net::new_assert(Ipv4Addr::new(10, network, 0, 0), prefix) }
fn network(sites: &[(&str, Site)]) -> Result<Network, Box<dyn Error>> { Ok(Network::new(Settings { id: Uuid::nil(), ranges: nebts![range(77, 24)], .. }, members(sites)?, &BTreeMap::new())?) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROUTES]

#[rstest]
#[case::private_addresses_before_public_ones(Site { office: Some("10.0.0.4"), ..HOSTED }, Site { office: Some("10.0.0.5"), ..HOSTED }, [Some("10.0.0.5"), Some("10.0.0.4")])]
#[case::no_address_of_another_mesh(Site { overlay: Some("100.64.0.4"), ..HOSTED }, Site { overlay: Some("100.64.0.5"), ..BEHIND_NAT }, [None, Some("203.0.113.1")])]
#[case::family_that_the_caller_has(Site { public: &["203.0.113.1", "2001:db8::1"], ..HOSTED }, Site { egress: Some(&["2001:db8::7"]), .. }, [None, Some("2001:db8::1")])]
#[case::none_without_a_way_to_the_internet(HOSTED, Site { .. }, [None, None])]
fn a_machine_dials_the_closest_address(#[case] web: Site, #[case] data: Site, #[case] want: [Option<&str>; 2]) -> Result<(), Box<dyn Error>> {
    let network = network(&[("web", web), ("data", data)])?;
    let dialed = [("web", "data"), ("data", "web")].map(|(from, to)| network.peers(from).remove(to).map(|peer| peer.endpoint));
    let want = want.try_map(|address| address.map(str::parse::<IpAddr>).transpose().map(Some))?;
    assert_eq!(dialed, want, "{web:?} to {data:?} and back");
    Ok(())
}

#[tokio::test]
async fn machines_without_an_address_for_each_other_meet_at_the_relay_or_are_named() -> Result<(), Box<dyn Error>> {
    let sites = |hub| [("hub", hub), ("left", BEHIND_NAT), ("right", BEHIND_NAT)];
    let relayed = network(&sites(HUB))?;
    let carried = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect::<BTreeSet<_>>();
    let hub = Peer { endpoint: Some("203.0.113.1".parse()?), carries: carried(&["hub", "right"]) };
    let spokes = ["left", "right"].map(|name| (name, Peer { endpoint: None, carries: carried(&[name]) }));
    assert_eq!((relayed.peers("left"), relayed.peers("hub")), ([("hub", hub)].into(), spokes.into()));
    assert_eq!((relayed.callers("hub"), relayed.callers("left")), (["left", "right"].into(), BTreeSet::new()));
    assert_eq!(relayed.relayed().collect::<Vec<_>>(), [("hub", ["left", "right"])]);
    let unconnected = Prerequisite::Unconnected { one: "left".to_owned(), other: "right".to_owned() };
    assert_eq!((prerequisites(relayed).await?, prerequisites(network(&sites(HOSTED))?).await?), (BTreeSet::new(), [unconnected].into()));
    Ok(())
}

#[tokio::test]
async fn a_port_admits_the_addresses_of_its_callers_and_names_a_caller_whose_address_is_unknown() -> Result<(), Box<dyn Error>> {
    const PORT: NonZero<u16> = NonZero::new(51820).unwrap();
    let sites = [("hub", Site { office: Some("10.0.0.4"), ..HUB }), ("beside", Site { office: Some("10.0.0.5"), .. }), ("home", BEHIND_NAT), ("unknown", Site { egress: None, .. })];
    let admitted = ["10.0.0.5/32", "198.51.100.7/32"].map(|source| source.parse().map(|source| IngressRule { protocol: Protocol::Udp(PORT.into()), source }));
    assert_eq!(admissions(members(&sites)?, PORT).remove("hub"), Some(admitted.into_iter().collect::<Result<BTreeSet<_>, _>>()?));
    assert_eq!(prerequisites(network(&sites)?).await?, [Prerequisite::Egress("unknown".to_owned())].into());
    Ok(())
}

// --- [ADDRESSES]

#[rstest]
#[case::a_recorded_one_keeps_its_own(nebts![range(77, 29)], &[("web", 77, 2)], Ok(&[("api", 77, 1), ("web", 77, 2)][..]))]
#[case::one_that_left_holds_its_own(nebts![range(77, 29)], &[("former", 77, 1)], Ok(&[("api", 77, 2), ("former", 77, 1), ("web", 77, 3)][..]))]
#[case::one_recorded_twice(nebts![range(77, 29)], &[("api", 77, 1), ("web", 77, 1)], Ok(&[("api", 77, 2), ("web", 77, 1)][..]))]
#[case::a_range_that_is_added(nebts![range(77, 29), range(78, 29)], &[("web", 77, 5)], Ok(&[("api", 77, 1), ("api", 78, 1), ("web", 77, 5), ("web", 78, 2)][..]))]
#[case::a_range_that_goes(nebts![range(78, 29)], &[("web", 77, 5), ("web", 78, 1)], Ok(&[("api", 78, 2), ("web", 78, 1)][..]))]
#[case::a_full_range(nebts![range(77, 30)], &[("former", 77, 1), ("web", 77, 2)], Err("api"))]
fn each_machine_gets_an_address_that_nobody_holds(#[case] ranges: NEBTreeSet<Ipv4Net>, #[case] reserved: &[(&str, u8, u8)], #[case] want: Result<&'static [(&'static str, u8, u8)], &str>) {
    let numbered = |rows: &[(&str, u8, u8)]| {
        let addresses = rows.iter().map(|&(name, network, host)| (name.to_owned(), Ipv4Addr::new(10, network, 0, host))).into_grouping_map().collect::<BTreeSet<_>>();
        addresses.into_iter().filter_map(|(name, addresses)| Some((name, NEBTreeSet::try_from_set(addresses)?))).collect::<BTreeMap<_, _>>()
    };
    let assigned = Settings { id: Uuid::nil(), ranges, .. }.assign(["api", "web"], &numbered(reserved));
    assert_eq!(assigned, want.map(numbered).map_err(|member| RangeFull { range: range(77, 30), member: member.to_owned() }));
}

#[test]
fn a_free_range_overlaps_nothing_and_is_found_again() -> Result<(), Box<dyn Error>> {
    let network = Uuid::from_u128(0x00FF);
    let first = free_range(network, &BTreeSet::new()).ok_or("no range is free")?;
    let next = free_range(network, &BTreeSet::from([first.into(), "10.1.0.0/16".parse()?]));
    assert_eq!((first, next), ("10.0.255.0/24".parse()?, Some("10.2.0.0/24".parse()?)));
    assert_eq!(free_range(network, &BTreeSet::from(["10.0.0.0/8".parse()?])), None);
    Ok(())
}
