#![feature(default_field_values)]

use core::error::Error;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::task::{Context, Poll, Waker};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use nonempty_collections::{NEBTreeMap, NEBTreeSet, NEVec};
use proptest::collection::{btree_set, vec};
use proptest::prelude::{Strategy, TestCaseError, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use zirbana_reachability::networks::{Attachment, Carrier, Host, Interface, Network, NetworkIdentity, Opening, Peer, Topology};
use zirbana_reachability::paths::{Admission, Binding, Caller, Encryption, Listener, Namespace, Path, Port, Server, Transport, Trust, Unanswered, select};

// --- [VALUES] --------------------------------------------------------------------------

const SERVER: &str = "10.20.1.4";

const CLIENT: &str = "10.20.1.9";

const PORT: NonZero<u16> = NonZero::new(32_768).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Declared {
    by: &'static str = "studio/production",
    name: &'static str = "office",
    identity: Option<&'static str> = None,
    prefix: &'static str = "10.20.0.0/16",
    peer: Option<(&'static str, Option<&'static str>)> = None,
}

impl Declared {
    fn network(self) -> Result<Network, Box<dyn Error>> {
        let identity = |text: &str| match text.strip_prefix("mesh:") {
            Some(mesh) => NetworkIdentity::Mesh(mesh.to_owned()),
            None => NetworkIdentity::cloud("DigitalOcean".to_owned(), text),
        };
        let peers = self.peer.into_iter().map(|(name, held)| (name.to_owned(), Peer { identity: held.map(identity), prefixes: BTreeSet::new() })).collect();
        Ok(Network { name: self.name.to_owned(), declared_by: self.by.to_owned(), identity: self.identity.map(identity), prefixes: [self.prefix.parse()?].into(), peers })
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const PRODUCER: Declared = Declared { .. };

const CONSUMER: Declared = Declared { by: "shop/production", name: "main", .. };

const MESH: Declared = Declared { identity: Some("mesh:example.com"), prefix: "100.64.0.0/24", .. };

fn interface(range: &str, address: &str, network: Declared) -> Result<Interface<&'static str>, Box<dyn Error>> {
    let attachment = Attachment { range: range.parse()?, address: Some(address.parse()?) };
    Ok(Interface { device: None, network: network.network()?, attachment, masquerade: None, routes: BTreeMap::new(), forwards: false })
}

fn host(id: &'static str, interfaces: impl IntoIterator<Item = Interface<&'static str>>) -> Host<&'static str> {
    let interfaces = interfaces.into_iter().collect::<Vec<_>>();
    Host { id, addresses: interfaces.iter().filter_map(|interface| interface.attachment.address).collect(), egress: None, interfaces }
}

fn via(gateway: &'static str, to: &str, interface: Interface<&'static str>) -> Result<Interface<&'static str>, Box<dyn Error>> {
    Ok(Interface { routes: [(to.parse()?, gateway)].into(), ..interface })
}

fn listener(binding: Binding<&'static str>, transport: Transport) -> Listener<&'static str> {
    let hostname = Some(url::Host::Domain("db".to_owned()));
    Listener { binding, ports: NEBTreeMap::new("postgres".to_owned(), Port { transport, hostname, number: Some(PORT) }) }
}

fn answering(interface: &Interface<&'static str>, admits: Option<&str>) -> Result<Listener<&'static str>, Box<dyn Error>> {
    let admits = admits.map(|range| Ok::<_, Box<dyn Error>>([range.parse::<IpNet>()?].into())).transpose()?;
    Ok(listener(Binding::Address { address: interface.attachment, admits }, Transport::Plain))
}

const fn caller<'caller>(host: &'caller &'static str, namespace: Namespace) -> Caller<'caller, &'static str, &'static str> { Caller { host, namespace, project: &"shop" } }

const fn container<'caller>(host: &'caller &'static str) -> Caller<'caller, &'static str, &'static str> { caller(host, Namespace::Container) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [NETWORKS]

#[rstest]
#[case::native_id(Declared { identity: Some("A-1"), ..PRODUCER }, Declared { identity: Some("a-1"), ..CONSUMER }, true)]
#[case::peering_of_the_consumer(Declared { identity: Some("a"), ..PRODUCER }, Declared { identity: Some("b"), peer: Some(("theirs", Some("a"))), ..CONSUMER }, true)]
#[case::peering_of_the_producer(Declared { identity: Some("a"), peer: Some(("theirs", Some("b"))), ..PRODUCER }, Declared { identity: Some("b"), ..CONSUMER }, true)]
#[case::peering_whose_other_end_has_no_id_yet(Declared { identity: Some("a"), peer: Some(("theirs", None)), ..PRODUCER }, Declared { prefix: "10.20.2.0/24", ..CONSUMER }, false)]
#[case::equal_ranges_of_two_supplier_networks(Declared { identity: Some("a"), ..PRODUCER }, Declared { identity: Some("b"), ..CONSUMER }, false)]
#[case::network_made_elsewhere(PRODUCER, CONSUMER, true)]
#[case::network_one_side_ordered(Declared { identity: Some("a"), ..PRODUCER }, CONSUMER, true)]
#[case::block_that_ends_before_the_server(PRODUCER, Declared { prefix: "10.20.9.0/24", ..CONSUMER }, false)]
#[case::one_declaration_under_two_names(PRODUCER, Declared { name: "lab", ..PRODUCER }, false)]
#[case::name_that_two_backends_chose(PRODUCER, Declared { name: PRODUCER.name, prefix: "10.20.9.0/24", ..CONSUMER }, false)]
#[case::mesh_beside_a_network(Declared { identity: Some("mesh:example.com"), ..PRODUCER }, CONSUMER, false)]
#[case::two_meshes(Declared { identity: Some("mesh:example.com"), ..PRODUCER }, Declared { identity: Some("mesh:example.org"), ..CONSUMER }, false)]
fn hosts_meet_in_networks_both_sides_know(#[case] producer: Declared, #[case] consumer: Declared, #[case] is_joined: bool) -> Result<(), Box<dyn Error>> {
    let [server, client] = [("server", "10.20.1.0/24", SERVER, producer), ("client", "10.20.2.0/24", "10.20.2.9", consumer)]
        .map(|(id, range, address, network)| Ok::<_, Box<dyn Error>>(host(id, [interface(range, address, network)?])));
    let topology = Topology::new([server?, client?]);
    let ways = [topology.between(&"client", &"server").count(), topology.between(&"server", &"client").count()];
    let joined = [("client", "server"), ("server", "client")].into_iter().filter(|_| is_joined).collect::<BTreeSet<_>>();
    assert_eq!((ways, topology.joined()), ([usize::from(is_joined); 2], joined));
    Ok(())
}

#[rstest]
#[case::range_within_the_network_of_the_server(PRODUCER, Some(("10.20.7.0/24", SERVER)))]
#[case::range_within_another_network(Declared { name: "lab", prefix: "10.30.0.0/16", ..PRODUCER }, None)]
fn hosts_known_by_their_range_alone_reach_a_plain_port_in_their_network_and_never_over_the_internet(#[case] network: Declared, #[case] want: Option<(&str, &str)>) -> Result<(), Box<dyn Error>> {
    let range = "10.20.7.0/24".parse()?;
    let ranged = Interface { attachment: Attachment { range, address: None }, ..interface("10.20.7.0/24", CLIENT, network)? };
    let pods = Host { id: "cluster", addresses: BTreeSet::new(), egress: Some([range].into()), interfaces: vec![ranged] };
    let near = interface("10.20.1.0/24", SERVER, PRODUCER)?;
    let server = Server { host: Some("server"), listeners: vec![answering(&near, None)?] };
    let paths = Topology::new([host("server", [near]), pods]).paths(&caller(&"cluster", Namespace::Pod { range: "0.0.0.0/0".parse()? }), &server);
    let openings = paths.into_iter().flatten().flat_map(|path| path.openings().collect::<Vec<_>>()).collect::<Vec<_>>();
    let want = want.map(|(source, address)| Ok::<_, Box<dyn Error>>((Opening { source: source.parse()?, device: None, address: address.parse()? }, PORT))).transpose()?;
    assert_eq!(openings, want.into_iter().collect::<Vec<_>>());
    Ok(())
}

#[test]
fn an_address_the_caller_has_itself_leads_nowhere() -> Result<(), Box<dyn Error>> {
    let both = || interface("10.20.1.0/24", SERVER, PRODUCER);
    let topology = Topology::new([host("server", [both()?]), host("client", [both()?, interface("10.20.1.0/24", CLIENT, PRODUCER)?])]);
    assert_eq!(topology.joined(), BTreeSet::new());
    Ok(())
}

#[rstest]
#[case::the_gateway_forwards_both_ways(true, "10.20.2.0/24", &[Some("hub")])]
#[case::the_gateway_keeps_what_it_receives(false, "10.20.2.0/24", &[])]
#[case::the_network_knows_a_nearer_way(true, "10.0.0.0/8", &[None])]
fn a_static_route_counts_while_its_next_hop_forwards(#[case] forwards: bool, #[case] to: &str, #[case] want: &[Option<&str>]) -> Result<(), Box<dyn Error>> {
    let (near, far) = (interface("10.20.1.0/24", CLIENT, PRODUCER)?, interface("10.20.2.0/24", "10.20.2.4", PRODUCER)?);
    let hub = [interface("10.20.1.0/24", "10.20.1.1", PRODUCER)?, interface("10.20.2.0/24", "10.20.2.1", PRODUCER)?].map(|interface| Interface { forwards, ..interface });
    let topology = Topology::new([host("client", [via("hub", to, near)?]), host("server", [via("hub", "10.20.1.0/24", far)?]), host("hub", hub)]);
    assert_eq!(topology.between(&"client", &"server").map(|route| route.through).collect::<Vec<_>>(), want);
    Ok(())
}

#[test]
fn a_way_there_in_one_network_and_back_in_another_joins_nobody() -> Result<(), Box<dyn Error>> {
    let lab = Declared { name: "lab", prefix: "10.30.0.0/16", ..PRODUCER };
    let (back, there) = (interface("10.20.2.0/24", "10.20.2.4", PRODUCER)?, interface("10.30.1.0/24", "10.30.1.9", lab)?);
    let server = host("server", [via("hub", "10.20.1.0/24", back)?, interface("10.30.2.0/24", "10.30.2.4", lab)?]);
    let client = host("client", [interface("10.20.1.0/24", CLIENT, PRODUCER)?, via("hub", "10.30.2.0/24", there)?]);
    assert_eq!(Topology::new([server, client]).joined(), BTreeSet::new());
    Ok(())
}

#[rstest]
#[case::unique_local_ipv6("fd00:30::/64", "fd00:30::9", 1)]
#[case::two_families("10.20.1.0/24", CLIENT, 0)]
fn a_link_keeps_to_one_address_family(#[case] range: &str, #[case] address: &str, #[case] want: usize) -> Result<(), Box<dyn Error>> {
    let office = Declared { prefix: "fd00:30::/48", ..PRODUCER };
    let topology = Topology::new([host("server", [interface("fd00:30::/64", "fd00:30::4", office)?]), host("client", [interface(range, address, office)?])]);
    assert_eq!(topology.between(&"client", &"server").count(), want);
    Ok(())
}

#[test]
fn a_range_of_an_unrelated_network_hides_no_peer() -> Result<(), Box<dyn Error>> {
    let (theirs, ours) = (Declared { identity: Some("a"), ..PRODUCER }, Declared { identity: Some("b"), prefix: "10.30.0.0/16", peer: Some(("office", Some("a"))), ..PRODUCER });
    let lab = Declared { name: "lab", identity: Some("c"), ..PRODUCER };
    let client = host("client", [interface("10.30.1.0/24", "10.30.1.9", Declared { name: "main", ..ours })?, interface("10.20.1.0/24", CLIENT, lab)?]);
    let topology = Topology::new([host("server", [interface("10.20.1.0/24", SERVER, theirs)?]), client]);
    let carriers = topology.between(&"client", &"server").map(|route| route.carrier).collect::<Vec<_>>();
    assert_eq!(carriers, [Carrier::Peering { network: "main".to_owned(), peer: "office".to_owned() }]);
    Ok(())
}

// --- [PATHS]

#[test]
fn the_encrypted_way_comes_first_and_names_the_device_it_arrives_on() -> Result<(), Box<dyn Error>> {
    let mesh = Interface { device: Some("tailscale0".to_owned()), ..interface("100.64.0.4/32", "100.64.0.4", MESH)? };
    let office = interface("10.20.1.0/24", SERVER, PRODUCER)?;
    let server = Server { host: Some("server"), listeners: vec![answering(&office, Some("192.0.2.0/24"))?, answering(&mesh, None)?] };
    let topology = Topology::new([host("server", [office, mesh]), host("client", [interface("10.20.1.0/24", CLIENT, PRODUCER)?, interface("100.64.0.9/32", "100.64.0.9", MESH)?])]);
    let paths = topology.paths(&container(&"client"), &server)?;
    let address = |path: &Path<_>| path.endpoints.get("postgres")?.socket.as_ref()?.address().map(|address| address.ip().to_string());
    let got = paths.iter().map(|path| (path.encryption(), path.admission.clone(), address(path))).collect::<Vec<_>>();
    let required = Admission::Ranges(NEBTreeSet::new(format!("{CLIENT}/32").parse()?));
    assert_eq!(got, [(Encryption::Mesh, Admission::Open, Some("100.64.0.4".to_owned())), (Encryption::None, required, Some(SERVER.to_owned()))]);
    let openings = paths.iter().flat_map(Path::openings).collect::<BTreeSet<_>>();
    let want = [(CLIENT, None, SERVER), ("100.64.0.9", Some("tailscale0"), "100.64.0.4")]
        .map(|(source, device, address)| Ok::<_, Box<dyn Error>>((Opening { source: source.parse::<IpAddr>()?.into(), device: device.map(str::to_owned), address: address.parse()? }, PORT)));
    assert_eq!(openings, want.into_iter().collect::<Result<_, _>>()?);
    Ok(())
}

#[rstest]
#[case::declared_first(["zurich", "aarau"], true, "zurich")]
#[case::declared_last(["aarau", "zurich"], true, "aarau")]
#[case::declared_first_before_the_server_joined(["zurich", "aarau"], false, "aarau")]
fn between_two_meshes_the_first_one_of_the_caller_wins_once_the_server_has_an_address_there(
    #[case] order: [&'static str; 2],
    #[case] has_joined: bool,
    #[case] want: &str,
) -> Result<(), Box<dyn Error>> {
    let mesh = |name| {
        let (identity, prefix) = if name == "zurich" { ("mesh:zurich", "100.65.0.0/24") } else { ("mesh:aarau", "100.64.0.0/24") };
        Declared { name, identity: Some(identity), prefix, ..PRODUCER }
    };
    let joined = |name, number| interface(mesh(name).prefix, &mesh(name).prefix.replace("0/24", number), mesh(name));
    let next = joined("zurich", "4")?;
    let next = Interface { attachment: Attachment { address: next.attachment.address.filter(|_| has_joined), ..next.attachment }, ..next };
    let server = [joined("aarau", "4")?, next];
    let listeners = server.iter().map(|interface| answering(interface, None)).collect::<Result<_, _>>()?;
    let caller = order.map(|name| joined(name, "9")).into_iter().collect::<Result<Vec<_>, _>>()?;
    let topology = Topology::new([host("server", server), host("client", caller)]);
    let server = Server { host: Some("server"), listeners };
    let (paths, common) = (topology.paths(&container(&"client"), &server)?, topology.common_paths(&NEVec::new(container(&"client")), &server)?);
    assert_eq!([paths.first(), common.first().first()].map(|path| path.route.to_string()), [format!("over {want}"), format!("over {want}")]);
    Ok(())
}

#[rstest]
#[case::container_the_server_lets_in(Namespace::Container, &["shop"], (Carrier::Bridge, Admission::Open))]
#[case::container_of_another_project(Namespace::Container, &["blog"], (Carrier::Bridge, Admission::Project))]
#[case::program_on_the_host(Namespace::Host, &[], (Carrier::Loopback, Admission::Open))]
fn programs_of_one_machine_meet_there(#[case] namespace: Namespace, #[case] projects: &[&'static str], #[case] want: (Carrier, Admission)) -> Result<(), Box<dyn Error>> {
    let own = interface("10.20.1.0/24", SERVER, PRODUCER)?;
    let bindings = [Binding::Loopback, Binding::Bridge { projects: projects.iter().copied().collect() }];
    let listeners = bindings.map(|binding| listener(binding, Transport::Plain)).into_iter().chain([answering(&own, Some("192.0.2.0/24"))?]).collect();
    let paths = Topology::new([host("shared", [own])]).paths(&caller(&"shared", namespace), &Server { host: Some("shared"), listeners })?;
    assert_eq!((paths.first().route.carrier.clone(), paths.first().admission.clone()), want);
    Ok(())
}

#[test]
fn a_pod_reaches_its_host_in_the_family_of_its_own_range() -> Result<(), Box<dyn Error>> {
    let own = interface("fd00:30::/64", "fd00:30::4", Declared { prefix: "fd00:30::/48", ..PRODUCER })?;
    let server = Server { host: Some("shared"), listeners: vec![answering(&own, None)?] };
    let topology = Topology::new([host("shared", [own])]);
    let reached = ["fd42::/56", "10.42.0.0/16"].map(|range| Ok::<_, Box<dyn Error>>(topology.paths(&caller(&"shared", Namespace::Pod { range: range.parse()? }), &server).is_ok()));
    assert_eq!(reached.into_iter().collect::<Result<Vec<_>, _>>()?, [true, false]);
    Ok(())
}

#[test]
fn nodes_of_a_cluster_share_the_address_of_a_server_on_one_of_them() -> Result<(), Box<dyn Error>> {
    let (own, pods) = (interface("10.20.1.0/24", SERVER, PRODUCER)?, "10.42.0.0/16".parse()?);
    let listeners = vec![listener(Binding::Bridge { projects: ["shop"].into() }, Transport::Plain), answering(&own, Some("192.0.2.0/24"))?];
    let topology = Topology::new([host("server", [own]), host("client", [interface("10.20.1.0/24", CLIENT, PRODUCER)?])]);
    let callers = NEVec::from((caller(&"server", Namespace::Pod { range: pods }), vec![caller(&"client", Namespace::Pod { range: pods })]));
    let common = topology.common_paths(&callers, &Server { host: Some("server"), listeners })?;
    let got = common.iter().map(|paths| paths.iter().map(|path| path.admission.clone()).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(got, [[Admission::Ranges(NEBTreeSet::new(pods)), Admission::Ranges(NEBTreeSet::new(format!("{CLIENT}/32").parse()?))]]);
    Ok(())
}

#[test]
fn nodes_of_a_cluster_dial_the_mesh_although_one_of_them_has_every_address_itself() -> Result<(), Box<dyn Error>> {
    let node = |id, office, meshed: &str| Ok::<_, Box<dyn Error>>(host(id, [interface("10.20.1.0/24", office, PRODUCER)?, interface("100.64.0.0/24", meshed, MESH)?]));
    let (server, client) = (node("server", SERVER, "100.64.0.4")?, node("client", CLIENT, "100.64.0.9")?);
    let listeners = server.interfaces.iter().map(|interface| answering(interface, None)).collect::<Result<_, _>>()?;
    let pods = Namespace::Pod { range: "10.42.0.0/16".parse()? };
    let callers = NEVec::from((caller(&"server", pods), vec![caller(&"client", pods)]));
    let common = Topology::new([server, client]).common_paths(&callers, &Server { host: Some("server"), listeners })?;
    let got = common.iter().map(|paths| paths.iter().map(Path::encryption).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(got, [[Encryption::Local, Encryption::Mesh], [Encryption::Local, Encryption::None]]);
    Ok(())
}

#[rstest]
#[case::everybody(None, Some(""), &["open"])]
#[case::listed_egress(Some("203.0.113.0/24"), Some("203.0.113.7"), &["open"])]
#[case::one_family_of_two(Some("203.0.113.0/24"), Some("203.0.113.7 2001:db8::7"), &["open", "2001:db8::7/128"])]
#[case::one_address_beside_the_list(Some("203.0.113.0/24"), Some("203.0.113.7 198.51.100.7"), &["198.51.100.7/32 203.0.113.7/32"])]
#[case::range_within_the_list(Some("203.0.113.0/24"), Some("203.0.113.64/26"), &["open"])]
#[case::range_beyond_the_list(Some("203.0.113.0/24"), Some("203.0.112.0/23"), &["203.0.112.0/23"])]
#[case::egress_nobody_reported(Some("203.0.113.0/24"), None, &["unreported"])]
#[case::no_public_address(Some("203.0.113.0/24"), Some(""), &["private"])]
fn a_supplier_names_the_addresses_it_has_yet_to_admit(#[case] admits: Option<&str>, #[case] egress: Option<&str>, #[case] want: &[&str]) -> Result<(), Box<dyn Error>> {
    let admits = admits.map(|range| Ok::<_, Box<dyn Error>>([range.parse::<IpNet>()?].into())).transpose()?;
    let range = |text: &str| text.parse::<IpNet>().or_else(|_| text.parse::<IpAddr>().map(IpNet::from));
    let egress = egress.map(|ranges| ranges.split_ascii_whitespace().map(range).collect::<Result<_, _>>()).transpose()?;
    let client = Host { egress, ..host("client", []) };
    let server = Server { host: None, listeners: vec![listener(Binding::Internet { admits }, Transport::Tls(Trust::Public))] };
    let paths = Topology::new([client]).paths(&container(&"client"), &server)?;
    let admissions = paths.iter().map(|path| match &path.admission {
        Admission::Open => "open".to_owned(),
        Admission::Project => "project".to_owned(),
        Admission::Ranges(ranges) => ranges.iter().map(ToString::to_string).collect::<Vec<_>>().join(" "),
        Admission::Private => "private".to_owned(),
        Admission::Unreported => "unreported".to_owned(),
    });
    assert_eq!(admissions.collect::<Vec<_>>(), want);
    Ok(())
}

#[rstest]
#[case::the_first_one(Transport::Plain, &[], Ok("100.64.0.4"))]
#[case::another_encrypted_one_when_the_first_is_silent(Transport::Tls(Trust::Public), &["100.64.0.4"], Ok(SERVER))]
#[case::none_that_gives_up_encryption(Transport::Plain, &["100.64.0.4"], Err("100.64.0.4"))]
fn of_the_ways_to_a_server_the_first_that_answers_is_taken(#[case] transport: Transport, #[case] silent: &[&str], #[case] want: Result<&str, &str>) -> Result<(), Box<dyn Error>> {
    let (mesh, office) = (interface("100.64.0.4/32", "100.64.0.4", MESH)?, interface("10.20.1.0/24", SERVER, PRODUCER)?);
    let server = Server { host: Some("server"), listeners: vec![answering(&mesh, None)?, listener(Binding::from(&office), transport)] };
    let topology = Topology::new([host("server", [office, mesh]), host("client", [interface("10.20.1.0/24", CLIENT, PRODUCER)?, interface("100.64.0.9/32", "100.64.0.9", MESH)?])]);
    let candidates = BTreeMap::from([("db", topology.paths(&container(&"client"), &server)?)]);
    let address = |socket: SocketAddr| socket.ip().to_string();
    let dial = async |sockets: BTreeSet<SocketAddr>| {
        let unanswered = sockets.into_iter().filter(|socket| silent.contains(&address(*socket).as_str()));
        Ok::<_, Unanswered>(unanswered.map(|socket| (socket, "timed out".to_owned())).collect())
    };
    let selected = pin!(select(candidates, dial)).poll(&mut Context::from_waker(Waker::noop()));
    let selected = selected.map(|selected| selected.map(|paths| paths.values().flat_map(Path::sockets).map(address).collect::<Vec<_>>()).map_err(|unanswered| address(unanswered.socket)));
    assert_eq!(selected, Poll::Ready(want.map(|address| vec![address.to_owned()]).map_err(str::to_owned)));
    Ok(())
}

#[test]
fn a_host_opens_to_visitors_from_its_networks_and_their_peers() -> Result<(), Box<dyn Error>> {
    let mut office = interface("10.20.1.0/24", SERVER, PRODUCER)?;
    office.network.peers = [("lab".to_owned(), Peer { identity: None, prefixes: ["10.30.0.0/16".parse()?].into() })].into();
    let mesh = Interface { device: Some("wt0".to_owned()), ..interface("100.64.0.4/32", "100.64.0.4", MESH)? };
    let unnamed = Interface { device: None, ..interface("100.64.0.6/32", "100.64.0.6", MESH)? };
    let openings = [office, mesh, unnamed].iter().flat_map(Interface::visitors).collect::<BTreeSet<_>>();
    let got = openings.iter().map(|Opening { source, device, address }| (source.to_string(), device.as_deref(), address.to_string())).collect::<Vec<_>>();
    let want = [("0.0.0.0/0", Some("wt0"), "100.64.0.4"), ("10.20.0.0/16", None, SERVER), ("10.30.0.0/16", None, SERVER)];
    assert_eq!(got, want.map(|(source, device, address)| (source.to_owned(), device, address.to_owned())));
    Ok(())
}

#[test]
fn a_connection_is_as_encrypted_as_its_weakest_part() -> Result<(), Box<dyn Error>> {
    let (near, far) = (interface("10.20.1.0/24", CLIENT, PRODUCER)?, interface("10.20.1.0/24", SERVER, PRODUCER)?);
    let proxy = Server { host: Some("client"), listeners: vec![listener(Binding::Bridge { projects: ["shop"].into() }, Transport::Plain)] };
    let copy = Server { host: Some("server"), listeners: vec![answering(&far, None)?] };
    let topology = Topology::new([host("client", [near]), host("server", [far])]);
    let [local, remote] = [topology.paths(&container(&"client"), &proxy)?, topology.paths(&container(&"client"), &copy)?].map(|paths| paths.first().clone());
    assert_eq!((local.encryption(), [local, remote].iter().map(Path::encryption).max()), (Encryption::Local, Some(Encryption::None)));
    Ok(())
}

fn addresses() -> impl Strategy<Value = Vec<BTreeSet<u8>>> { vec(btree_set(1_u8..250, 1..3), 2..6) }

#[property_test]
fn openings_for_callers_admit_each_of_them_and_nobody_else(#[strategy = addresses()] addresses: Vec<BTreeSet<u8>>, #[strategy = 0_usize..6] admitted: usize) {
    const NAMES: [&str; 6] = ["server", "one", "two", "three", "four", "five"];
    let build = |(id, held): (&'static str, &BTreeSet<u8>)| -> Result<Host<&'static str>, Box<dyn Error>> {
        let interfaces = held.iter().map(|last| interface("10.20.1.0/24", &format!("10.20.1.{last}"), PRODUCER)).collect::<Result<Vec<_>, _>>()?;
        Ok(host(id, interfaces))
    };
    let hosts = NAMES.into_iter().zip(&addresses).map(build).collect::<Result<Vec<_>, _>>().map_err(|error| TestCaseError::fail(error.to_string()))?;
    let attachments = hosts.first().map_or_default(|server| server.interfaces.iter().map(|interface| interface.attachment).collect::<Vec<_>>());
    let topology = Topology::new(hosts.iter().cloned());
    let serving = |admits: &dyn Fn(Attachment) -> BTreeSet<IpNet>| {
        let listeners = attachments.iter().map(|&address| listener(Binding::Address { address, admits: Some(admits(address)) }, Transport::Plain));
        Server { host: Some("server"), listeners: listeners.collect() }
    };
    let callers = hosts.iter().skip(1).map(|host| container(&host.id)).collect::<Vec<_>>();
    let closed = serving(&|_| BTreeSet::new());
    let let_in = callers.iter().take(admitted).filter_map(|caller| topology.paths(caller, &closed).ok()).flatten().collect::<Vec<_>>();
    let openings = let_in.iter().flat_map(Path::openings).collect::<BTreeSet<_>>();
    let opened = serving(&|address| openings.iter().filter(|(opening, _)| Some(opening.address) == address.address).map(|(opening, _)| opening.source).collect());
    let known = openings.iter().map(|(opening, _)| opening.source).collect::<BTreeSet<_>>();
    for caller in &callers {
        let is_admitted = topology.paths(caller, &opened).is_ok_and(|paths| paths.iter().any(|path| path.admission == Admission::Open));
        let want = topology.paths(caller, &opened).is_ok_and(|paths| paths.iter().any(|path| path.route.from.iter().flatten().any(|source| known.contains(source))));
        prop_assert_eq!(is_admitted, want, "{} against {:?}", caller.host, opened.listeners);
    }
}
