use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net};
use nonempty_collections::nebts;
use rstest::rstest;
use uuid::Uuid;
use zirbana_firewall::{Admission, Protocol};
use zirbana_mesh_networks::wireguard::{Member, Network, Peer, RangeFull, Settings, free_range};
use zirbana_mesh_networks::{Mesh, MeshError, Prerequisite};
use zirbana_reachability::networks::{self, Attachment, Host, Interface, NetworkIdentity};

// --- [FIXTURES] ------------------------------------------------------------------------

const RANGE: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(10, 77, 0, 0), 24);

const PORT: u16 = 51820;

#[derive(Debug, Clone, Copy)]
struct Site {
    office: Option<&'static str> = None,
    overlay: Option<&'static str> = None,
    public: &'static [&'static str] = &[],
    egress: Option<&'static [&'static str]> = Some(&[]),
    relays: bool = false,
}

const BEHIND_NAT: Site = Site { egress: Some(&["198.51.100.7"]), .. };

const HOSTED: Site = Site { public: &["203.0.113.1"], egress: Some(&["203.0.113.1"]), .. };

const HUB: Site = Site { relays: true, ..HOSTED };

fn known(address: &str) -> Result<Attachment, Box<dyn Error>> {
    let address = address.parse::<IpAddr>()?;
    Ok(Attachment { range: address.into(), address: Some(address) })
}

fn member(name: &str, site: Site) -> Result<Member, Box<dyn Error>> {
    let attached = |network: &str, range: &str, identity: Option<NetworkIdentity>, address: &str| {
        let range = range.parse::<IpNet>()?;
        let network = networks::Network { name: network.to_owned(), declared_by: "shop".to_owned(), identity, prefixes: [range].into(), peers: BTreeMap::new() };
        let attachment = Attachment { range, address: Some(address.parse()?) };
        Ok::<_, Box<dyn Error>>(Interface { device: None, network, attachment, masquerade: None, routes: BTreeMap::new(), forwards: false })
    };
    let overlay = site.overlay.map(|address| attached("overlay", "100.64.0.0/10", Some(NetworkIdentity::Mesh("overlay".to_owned())), address));
    let office = site.office.map(|address| attached("office", "10.0.0.0/24", None, address));
    let interfaces = overlay.into_iter().chain(office).collect::<Result<Vec<_>, _>>()?;
    let addresses = interfaces.iter().filter_map(|interface| interface.attachment.address).collect();
    let egress = site.egress.map(|addresses| addresses.iter().map(|address| address.parse::<IpAddr>().map(IpNet::from)).collect::<Result<BTreeSet<_>, _>>()).transpose()?;
    let host = Host { id: name.to_owned(), addresses, egress, interfaces };
    let public = site.public.iter().map(|address| known(address)).collect::<Result<BTreeSet<_>, _>>()?;
    Ok(Member { host, public, key: None, machine: None, relays: site.relays })
}

fn network(sites: &[(&str, Site)]) -> Result<Network, Box<dyn Error>> {
    let members = sites.iter().map(|&(name, site)| member(name, site)).collect::<Result<Vec<_>, _>>()?;
    Ok(Network::new(Settings { id: Uuid::nil(), ranges: nebts![RANGE], .. }, members, &BTreeMap::new())?)
}

async fn prerequisites(network: Network) -> Result<BTreeSet<Prerequisite>, MeshError> { Mesh::from(network).prerequisites().await }

fn unconnected(one: &str, other: &str) -> BTreeSet<Prerequisite> { [Prerequisite::Unconnected { one: one.to_owned(), other: other.to_owned() }].into() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROUTES]

#[rstest]
#[case::private_addresses_before_public_ones(Site { office: Some("10.0.0.4"), ..HOSTED }, Site { office: Some("10.0.0.5"), ..HOSTED }, [Some("10.0.0.5"), Some("10.0.0.4")])]
#[case::no_address_of_another_mesh(Site { overlay: Some("100.64.0.4"), ..HOSTED }, Site { overlay: Some("100.64.0.5"), ..BEHIND_NAT }, [None, Some("203.0.113.1")])]
#[case::public_address_of_the_one_that_has_it(HOSTED, BEHIND_NAT, [None, Some("203.0.113.1")])]
#[case::family_that_the_caller_has(Site { public: &["203.0.113.1", "2001:db8::1"], ..HOSTED }, Site { egress: Some(&["2001:db8::7"]), .. }, [None, Some("2001:db8::1")])]
#[case::none_without_a_way_to_the_internet(HOSTED, Site { .. }, [None, None])]
fn a_machine_dials_the_closest_address(#[case] web: Site, #[case] data: Site, #[case] want: [Option<&str>; 2]) -> Result<(), Box<dyn Error>> {
    let network = network(&[("web", web), ("data", data)])?;
    let dialed = [("web", "data"), ("data", "web")].map(|(from, to)| network.peers(from).remove(to).map(|peer| peer.endpoint.and_then(|endpoint| endpoint.address)));
    let want = want.try_map(|address| address.map(str::parse::<IpAddr>).transpose().map(Some))?;
    assert_eq!(dialed, want, "{web:?} to {data:?} and back");
    Ok(())
}

#[tokio::test]
async fn machines_without_an_address_for_each_other_meet_at_the_relay_or_are_named() -> Result<(), Box<dyn Error>> {
    let sites = |hub| [("hub", hub), ("left", BEHIND_NAT), ("right", BEHIND_NAT)];
    let relayed = network(&sites(HUB))?;
    let carried = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect::<BTreeSet<_>>();
    let hub = Peer { endpoint: Some(known("203.0.113.1")?), carries: carried(&["hub", "right"]) };
    let spokes = ["left", "right"].map(|name| (name, Peer { endpoint: None, carries: carried(&[name]) }));
    assert_eq!((relayed.peers("left"), relayed.peers("hub")), ([("hub", hub)].into(), spokes.into()));
    assert_eq!((relayed.callers("hub"), relayed.callers("left")), (["left", "right"].into(), BTreeSet::new()));
    assert_eq!(relayed.relayed().collect::<Vec<_>>(), [("hub", ["left", "right"])]);
    assert_eq!((prerequisites(relayed).await?, prerequisites(network(&sites(HOSTED))?).await?), (BTreeSet::new(), unconnected("left", "right")));
    Ok(())
}

#[tokio::test]
async fn a_port_admits_the_addresses_of_its_callers_and_names_a_caller_whose_address_is_unknown() -> Result<(), Box<dyn Error>> {
    let sites = [("hub", Site { office: Some("10.0.0.4"), ..HUB }), ("beside", Site { office: Some("10.0.0.5"), .. }), ("home", BEHIND_NAT), ("unknown", Site { egress: None, .. })];
    let network = network(&sites)?;
    let admitted = ["10.0.0.5/32", "198.51.100.7/32"].map(|source| source.parse().map(|source| Admission { source, protocol: Protocol::Udp, ports: PORT..=PORT }));
    assert_eq!(network.admissions("hub"), admitted.into_iter().collect::<Result<BTreeSet<_>, _>>()?);
    assert_eq!(prerequisites(network).await?, [Prerequisite::Egress("unknown".to_owned())].into());
    Ok(())
}

// --- [ADDRESSES]

#[rstest]
#[case::declared_ones_keep_theirs(29, &[("web", 2)], Ok(&[("api", 1), ("web", 2)][..]))]
#[case::one_that_left_holds_its_address(29, &[("former", 1)], Ok(&[("api", 2), ("former", 1), ("web", 3)][..]))]
#[case::one_address_recorded_twice(29, &[("api", 1), ("web", 1)], Ok(&[("api", 2), ("web", 1)][..]))]
#[case::address_of_another_range(29, &[("web", 200)], Ok(&[("api", 1), ("web", 2)][..]))]
#[case::full_range(30, &[("former", 1), ("web", 2)], Err("api"))]
fn each_machine_gets_an_address_that_nobody_holds(#[case] prefix: u8, #[case] reserved: &[(&str, u8)], #[case] want: Result<&'static [(&'static str, u8)], &str>) -> Result<(), Box<dyn Error>> {
    let numbered = |rows: &[(&str, u8)]| rows.iter().map(|&(name, number)| (name.to_owned(), nebts![Ipv4Addr::new(10, 77, 0, number)])).collect::<BTreeMap<_, _>>();
    let range = Ipv4Net::new(RANGE.addr(), prefix)?;
    let members = ["api", "web"].map(|name| member(name, HOSTED)).into_iter().collect::<Result<Vec<_>, _>>()?;
    let network = Network::new(Settings { id: Uuid::nil(), ranges: nebts![range], .. }, members, &numbered(reserved));
    let want = want.map(numbered).map_err(|member| RangeFull { range, member: member.to_owned() });
    assert_eq!(network.map(|network| network.addresses().clone()), want);
    Ok(())
}

#[test]
fn a_changed_range_adds_an_address_and_takes_the_former_one_once_it_is_no_longer_stated() -> Result<(), Box<dyn Error>> {
    let next = Ipv4Net::new(Ipv4Addr::new(10, 78, 0, 0), 24)?;
    let numbered = |ranges, reserved: &BTreeMap<_, _>| Ok::<_, Box<dyn Error>>(Network::new(Settings { id: Uuid::nil(), ranges, .. }, [member("web", HOSTED)?], reserved)?.addresses().clone());
    let former = numbered(nebts![RANGE], &BTreeMap::from([("web".to_owned(), nebts![Ipv4Addr::new(10, 77, 0, 7)])]))?;
    let moving = numbered(nebts![RANGE, next], &former)?;
    assert_eq!(moving, [("web".to_owned(), nebts![Ipv4Addr::new(10, 77, 0, 7), Ipv4Addr::new(10, 78, 0, 1)])].into());
    assert_eq!(numbered(nebts![next], &moving)?, [("web".to_owned(), nebts![Ipv4Addr::new(10, 78, 0, 1)])].into());
    Ok(())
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
