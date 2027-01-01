#![feature(default_field_values)]

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::task::{Context, Poll, Waker};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use nonempty_collections::{NEBTreeMap, nebts, nev};
use rstest::rstest;
use zirbana_reachability::networks::{Attachment, Carrier, Host, Interface, Network, NetworkIdentity, Peer, Topology};
use zirbana_reachability::paths::{Admission, Binding, Caller, Encryption, Listener, Namespace, Path, Port, Server, Transport, Trust, Unanswered, Unreachable, select};
use zirbana_reachability::rules::Source;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Declared {
    by: &'static str = "studio/production",
    name: &'static str = "office",
    identity: Option<&'static str> = None,
    prefix: ([u8; 4], u8) = ([10, 20, 0, 0], 16),
    peer: Option<(&'static str, Option<&'static str>)> = None,
}

impl Declared {
    fn network(self) -> Network {
        let (address, length) = self.prefix;
        let identity = |text: &str| match text.strip_prefix("mesh:") {
            Some(mesh) => NetworkIdentity::Mesh(mesh.to_owned()),
            None => NetworkIdentity::cloud("DigitalOcean".to_owned(), text),
        };
        let peers = self.peer.into_iter().map(|(name, held)| (name.to_owned(), Peer { identity: held.map(identity), prefixes: [range([10, 30, 0, 0], 16)].into() })).collect();
        Network { name: self.name.to_owned(), declared_by: self.by.to_owned(), identity: self.identity.map(identity), prefixes: [range(address, length)].into(), peers }
    }

    fn member(self, number: u8) -> Interface<&'static str> {
        let ([first, second, third, _], _) = self.prefix;
        self.at([first, second, third, number], 24)
    }

    fn at(self, address: impl Into<IpAddr>, length: u8) -> Interface<&'static str> {
        let address = address.into();
        Interface::new(self.network(), Attachment { range: IpNet::new_assert(address, length).trunc(), address: Some(address) })
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const IPV6: [u16; 8] = [0xFD00, 0x30, 0, 0, 0, 0, 0, 4];

const PORT: NonZero<u16> = NonZero::new(32_768).unwrap();

const PODS: IpNet = range([10, 42, 0, 0], 16);
const ELSEWHERE: IpNet = range([192, 0, 2, 0], 24);
const EGRESS: IpNet = range([203, 0, 113, 0], 24);
const SIX: IpNet = IpNet::new_assert(IpAddr::V6(Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 7)), 128);

const OFFICE: Declared = Declared { .. };
const MAIN: Declared = Declared { by: "shop/production", name: "main", .. };
const LAB: Declared = Declared { name: "lab", prefix: ([10, 30, 0, 0], 16), .. };
const MESH: Declared = Declared { identity: Some("mesh:example.com"), prefix: ([100, 64, 0, 0], 24), .. };

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [NETWORKS]

const fn range([first, second, third, fourth]: [u8; 4], length: u8) -> IpNet { IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(first, second, third, fourth)), length) }

fn via(gateway: &'static str, to: IpNet, interface: Interface<&'static str>) -> Interface<&'static str> { Interface { routes: [(to, gateway)].into(), ..interface } }
fn on(device: &str, interface: Interface<&'static str>) -> Interface<&'static str> { Interface { device: Some(device.to_owned()), ..interface } }

fn host(id: &'static str, interfaces: impl Into<Vec<Interface<&'static str>>>) -> Host<&'static str> {
    let interfaces = interfaces.into();
    Host { id, addresses: interfaces.iter().filter_map(|interface| interface.attachment.address).collect(), interfaces, .. }
}

fn behind_a_hub(forwards: bool, to: IpNet) -> Vec<Host<&'static str>> {
    let hub = [OFFICE.member(1), OFFICE.at([10, 20, 2, 1], 24)].map(|interface| Interface { forwards, ..interface });
    vec![host("client", [via("hub", to, OFFICE.member(9))]), host("server", [via("hub", range([10, 20, 0, 0], 24), OFFICE.at([10, 20, 2, 4], 24))]), host("hub", hub)]
}

fn networked(server: Declared, client: Declared) -> Vec<Host<&'static str>> { vec![host("server", [server.at([10, 20, 1, 4], 24)]), host("client", [client.at([10, 20, 2, 9], 24)])] }

fn opening(range: IpNet, interface: Option<&str>, address: [u8; 4]) -> (SocketAddr, Source) { ((address, PORT.get()).into(), Source { range, interface: interface.map(str::to_owned) }) }

// --- [PROGRAMS]

fn listener(binding: Binding<&'static str>, transport: Transport) -> Listener<&'static str> {
    let hostname = Some(url::Host::Domain("db".to_owned()));
    Listener { binding, ports: NEBTreeMap::new("postgres".to_owned(), Port { transport, hostname, number: Some(PORT) }) }
}

fn plain(interface: &Interface<&'static str>, admits: Option<BTreeSet<IpNet>>) -> Listener<&'static str> { listener(Binding::Address { address: interface.attachment, admits }, Transport::Plain) }

const fn server(listeners: Vec<Listener<&'static str>>) -> Server<&'static str, &'static str> { Server { host: Some("server"), listeners } }

const fn caller(host: &'static str, namespace: Namespace) -> Caller<&'static str, &'static str> { Caller { host, namespace, project: "shop" } }
const fn container(host: &'static str) -> Caller<&'static str, &'static str> { caller(host, Namespace::Container) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [NETWORKS]

#[rstest]
#[case::native_id(|| networked(Declared { identity: Some("A-1"), ..OFFICE }, Declared { identity: Some("a-1"), ..MAIN }), &["in main"])]
#[case::peering_of_the_client(|| networked(Declared { identity: Some("a"), ..OFFICE }, Declared { identity: Some("b"), peer: Some(("theirs", Some("a"))), ..MAIN }), &["from main to its peer office"])]
#[case::peering_of_the_server(|| networked(Declared { identity: Some("a"), peer: Some(("theirs", Some("b"))), ..OFFICE }, Declared { identity: Some("b"), ..MAIN }), &["from main to its peer office"])]
#[case::peering_whose_other_end_has_no_id_yet(|| networked(Declared { identity: Some("a"), peer: Some(("theirs", None)), ..OFFICE }, Declared { prefix: ([10, 20, 2, 0], 24), ..MAIN }), &[])]
#[case::equal_ranges_of_two_supplier_networks(|| networked(Declared { identity: Some("a"), ..OFFICE }, Declared { identity: Some("b"), ..MAIN }), &[])]
#[case::network_made_elsewhere(|| networked(OFFICE, MAIN), &["in main"])]
#[case::network_one_side_ordered(|| networked(Declared { identity: Some("a"), ..OFFICE }, MAIN), &["in main"])]
#[case::block_that_ends_before_the_server(|| networked(OFFICE, Declared { prefix: ([10, 20, 9, 0], 24), ..MAIN }), &[])]
#[case::one_declaration_under_two_names(|| networked(OFFICE, Declared { name: "lab", ..OFFICE }), &[])]
#[case::name_that_two_backends_chose(|| networked(OFFICE, Declared { name: OFFICE.name, prefix: ([10, 20, 9, 0], 24), ..MAIN }), &[])]
#[case::mesh_beside_a_network(|| networked(Declared { identity: MESH.identity, ..OFFICE }, MAIN), &[])]
#[case::ipv6(|| vec![host("server", [OFFICE.at(IPV6, 64)]), host("client", [OFFICE.at([0xFD00, 0x30, 0, 0, 0, 0, 0, 9_u16], 64)])], &["in office"])]
#[case::two_address_families(|| vec![host("server", [OFFICE.at(IPV6, 64)]), host("client", [OFFICE.member(9)])], &[])]
#[case::its_own_address(|| vec![host("server", [OFFICE.member(4)]), host("client", [OFFICE.member(4), OFFICE.member(9)])], &[])]
#[case::one_network_there_and_another_one_back(
    || vec![
        host("server", [via("hub", range([10, 20, 0, 0], 24), OFFICE.at([10, 20, 2, 4], 24)), LAB.at([10, 30, 2, 4], 24)]),
        host("client", [OFFICE.member(9), via("hub", range([10, 30, 2, 0], 24), LAB.member(9))]),
    ],
    &[]
)]
#[case::a_gateway_that_keeps_what_it_receives(|| behind_a_hub(false, range([10, 20, 2, 0], 24)), &[])]
#[case::a_gateway_that_forwards_both_ways(|| behind_a_hub(true, range([10, 20, 2, 0], 24)), &["in office through hub"])]
#[case::a_network_nearer_than_its_gateway(|| behind_a_hub(true, range([10, 0, 0, 0], 8)), &["in office"])]
#[case::a_peering_beside_an_unrelated_network_of_the_same_range(
    || {
        let ours = Declared { name: "main", identity: Some("b"), peer: Some(("office", Some("a"))), ..LAB };
        vec![host("server", [Declared { identity: Some("a"), ..OFFICE }.member(4)]), host("client", [ours.member(9), Declared { name: "other", identity: Some("c"), ..OFFICE }.member(9)])]
    },
    &["from main to its peer office"]
)]
fn a_client_reaches_a_server_over(#[case] hosts: fn() -> Vec<Host<&'static str>>, #[case] want: &[&str]) {
    let topology = Topology::new(hosts());
    let [there, back] = [("client", "server"), ("server", "client")].map(|(from, to)| topology.between(&from, &to).map(|route| route.to_string()).collect::<Vec<_>>());
    let joined = topology.joined();
    assert_eq!((there.as_slice(), back.len()), (want.iter().map(|way| (*way).to_owned()).collect::<Vec<_>>().as_slice(), want.len()));
    assert_eq!([("client", "server"), ("server", "client")].map(|pair| joined.contains(&pair)), [!want.is_empty(); 2]);
}

#[rstest]
#[case::range_within_the_network_of_the_server(OFFICE, 1)]
#[case::range_within_another_network(LAB, 0)]
fn hosts_known_by_their_range_alone_reach_a_plain_port_in_their_network_and_never_over_the_internet(#[case] network: Declared, #[case] count: usize) {
    let (range, near) = (range([10, 20, 7, 0], 24), OFFICE.member(4));
    let ranged = Interface::new(network.network(), Attachment { range, address: None });
    let pods = Host { id: "cluster", egress: Some([range].into()), interfaces: vec![ranged], .. };
    let listeners = server(vec![plain(&near, None)]);
    let paths = Topology::new([host("server", [near]), pods]).paths(&caller("cluster", Namespace::Pod { range: PODS }), &listeners);
    let openings = paths.into_iter().flatten().flat_map(|path| path.openings().collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(openings, vec![opening(range, None, [10, 20, 0, 4]); count]);
}

#[test]
fn a_host_opens_to_visitors_from_its_networks_and_their_peers() {
    let peered = Declared { peer: Some(("lab", None)), ..OFFICE };
    let interfaces = [peered.member(4), on("wt0", MESH.at([100, 64, 0, 4], 32)), MESH.at([100, 64, 0, 6], 32)];
    let openings = interfaces.iter().flat_map(|interface| interface.visitors(PORT)).collect::<BTreeSet<_>>();
    let want = [(range([10, 20, 0, 0], 16), None, [10, 20, 0, 4]), (range([10, 30, 0, 0], 16), None, [10, 20, 0, 4]), (range([0; 4], 0), Some("wt0"), [100, 64, 0, 4])];
    assert_eq!(openings, want.map(|(range, interface, address)| opening(range, interface, address)).into(), "a mesh without a device opens nothing");
}

// --- [PATHS]

#[test]
fn the_encrypted_way_comes_first_and_opens_the_device_it_arrives_on() -> Result<(), Unreachable> {
    let (office, mesh) = (OFFICE.member(4), on("tailscale0", MESH.member(4)));
    let listeners = server(vec![plain(&office, Some([ELSEWHERE].into())), plain(&mesh, None)]);
    let topology = Topology::new([host("server", [office, mesh]), host("client", [OFFICE.member(9), MESH.member(9)])]);
    let paths = topology.paths(&container("client"), &listeners)?;
    let got = paths.iter().map(|path| (path.encryption(), path.admission.clone(), path.openings().collect::<Vec<_>>())).collect::<Vec<_>>();
    let want = [
        (Encryption::Mesh, Admission::Open, vec![opening(range([100, 64, 0, 9], 32), Some("tailscale0"), [100, 64, 0, 4])]),
        (Encryption::None, Admission::Ranges(nebts![range([10, 20, 0, 9], 32)]), vec![opening(range([10, 20, 0, 9], 32), None, [10, 20, 0, 4])]),
    ];
    assert_eq!(got, want);
    Ok(())
}

#[test]
fn what_the_ways_of_a_caller_open_admits_each_of_them_and_no_other_caller() -> Result<(), Unreachable> {
    let own = [4, 5].map(|number| OFFICE.member(number));
    let serving = |openings: &BTreeSet<(SocketAddr, Source)>| {
        let sources = |address: Option<IpAddr>| openings.iter().filter(|(socket, _)| Some(socket.ip()) == address).map(|(_, source)| source.range).collect();
        server(own.iter().map(|interface| plain(interface, Some(sources(interface.attachment.address)))).collect())
    };
    let topology = Topology::new([host("server", own.clone()), host("client", [9, 10].map(|number| OFFICE.member(number))), host("stranger", [OFFICE.member(11)])]);
    let openings = topology.paths(&container("client"), &serving(&BTreeSet::new()))?.iter().flat_map(Path::openings).collect::<BTreeSet<_>>();
    let admissions = |caller| topology.paths(&container(caller), &serving(&openings)).map(|paths| paths.into_iter().map(|path| path.admission).collect::<Vec<_>>());
    assert_eq!([admissions("client")?, admissions("stranger")?], [vec![Admission::Open; 4], vec![Admission::Ranges(nebts![range([10, 20, 0, 11], 32)]); 2]]);
    Ok(())
}

#[rstest]
#[case::declared_first(["zurich", "aarau"], true, "over zurich")]
#[case::declared_last(["aarau", "zurich"], true, "over aarau")]
#[case::declared_first_before_the_server_joined(["zurich", "aarau"], false, "over aarau")]
fn between_two_meshes_the_first_one_of_the_caller_wins_once_the_server_has_an_address_there(#[case] order: [&'static str; 2], #[case] has_joined: bool, #[case] want: &str) -> Result<(), Unreachable> {
    let joined = |name: &'static str, number| match name {
        "zurich" => Declared { name, identity: Some("mesh:zurich"), prefix: ([100, 65, 0, 0], 24), ..MESH }.member(number),
        _ => Declared { name, ..MESH }.member(number),
    };
    let (own, next) = (joined("aarau", 4), joined("zurich", 4));
    let next = Interface { attachment: Attachment { address: next.attachment.address.filter(|_| has_joined), ..next.attachment }, ..next };
    let listeners = server([&own, &next].map(|interface| plain(interface, None)).into());
    let topology = Topology::new([host("server", [own, next]), host("client", order.map(|name| joined(name, 9)))]);
    let (paths, common) = (topology.paths(&container("client"), &listeners)?, topology.common_paths(&nev![container("client")], &listeners)?);
    assert_eq!([paths.first(), common.first().first()].map(|path| path.route.to_string()), [want, want]);
    Ok(())
}

#[rstest]
#[case::container_the_server_lets_in(Namespace::Container, &["shop"], Some((Carrier::Bridge, Admission::Open)))]
#[case::container_of_another_project(Namespace::Container, &["blog"], Some((Carrier::Bridge, Admission::Project)))]
#[case::program_on_the_host(Namespace::Host, &[], Some((Carrier::Loopback, Admission::Open)))]
#[case::pod(Namespace::Pod { range: PODS }, &["shop"], Some((Carrier::Own, Admission::Ranges(nebts![PODS]))))]
#[case::pod_in_another_family_than_its_host(Namespace::Pod { range: PODS }, &["shop"], None, OFFICE.at(IPV6, 64))]
fn programs_of_one_machine_meet_there(
    #[case] namespace: Namespace,
    #[case] projects: &[&'static str],
    #[case] want: Option<(Carrier, Admission)>,
    #[case(default(OFFICE.member(4)))] own: Interface<&'static str>,
) {
    let bridge = listener(Binding::Bridge { projects: projects.iter().copied().collect() }, Transport::Plain);
    let listeners = server(vec![listener(Binding::Loopback, Transport::Plain), bridge, plain(&own, Some([ELSEWHERE].into()))]);
    let paths = Topology::new([host("server", [own])]).paths(&caller("server", namespace), &listeners);
    assert_eq!(paths.ok().map(|paths| (paths.first().route.carrier.clone(), paths.first().admission.clone())), want);
}

#[rstest]
#[case::at_the_address_they_share(
    &[OFFICE], Some([ELSEWHERE].into()),
    &[[(Encryption::Local, Admission::Ranges(nebts![PODS])), (Encryption::None, Admission::Ranges(nebts![range([10, 20, 0, 9], 32)]))]]
)]
#[case::over_their_mesh(
    &[OFFICE, MESH], None,
    &[[(Encryption::Local, Admission::Open), (Encryption::Mesh, Admission::Open)], [(Encryption::Local, Admission::Open), (Encryption::None, Admission::Open)]]
)]
fn nodes_of_a_cluster_dial_a_server_on_one_of_them(#[case] networks: &[Declared], #[case] admits: Option<BTreeSet<IpNet>>, #[case] want: &[[(Encryption, Admission); 2]]) -> Result<(), Unreachable> {
    let node = |id, number| host(id, networks.iter().map(|network| network.member(number)).collect::<Vec<_>>());
    let (own, other) = (node("server", 4), node("client", 9));
    let bridge = listener(Binding::Bridge { projects: ["shop"].into() }, Transport::Plain);
    let listeners = server(own.interfaces.iter().map(|interface| plain(interface, admits.clone())).chain([bridge]).collect());
    let callers = nev![caller("server", Namespace::Pod { range: PODS }), caller("client", Namespace::Pod { range: PODS })];
    let common = Topology::new([own, other]).common_paths(&callers, &listeners)?;
    let got = common.iter().map(|paths| paths.iter().map(|path| (path.encryption(), path.admission.clone())).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(got, want);
    Ok(())
}

#[rstest]
#[case::everybody(None, Some(BTreeSet::new()), &[Admission::Open])]
#[case::listed_egress(Some([EGRESS].into()), Some([range([203, 0, 113, 7], 32)].into()), &[Admission::Open])]
#[case::one_family_of_two(Some([EGRESS].into()), Some([range([203, 0, 113, 7], 32), SIX].into()), &[Admission::Open, Admission::Ranges(nebts![SIX])])]
#[case::one_address_beside_the_list(
    Some([EGRESS].into()), Some([range([203, 0, 113, 7], 32), range([198, 51, 100, 7], 32)].into()),
    &[Admission::Ranges(nebts![range([203, 0, 113, 7], 32), range([198, 51, 100, 7], 32)])]
)]
#[case::range_wider_than_the_list(Some([EGRESS].into()), Some([range([203, 0, 113, 0], 23)].into()), &[Admission::Ranges(nebts![range([203, 0, 113, 0], 23)])])]
#[case::egress_nobody_reported(Some([EGRESS].into()), None, &[Admission::Unreported])]
#[case::no_public_address(Some([EGRESS].into()), Some(BTreeSet::new()), &[Admission::Private])]
fn a_supplier_names_the_addresses_it_has_yet_to_admit(#[case] admits: Option<BTreeSet<IpNet>>, #[case] egress: Option<BTreeSet<IpNet>>, #[case] want: &[Admission]) -> Result<(), Unreachable> {
    let hosted = Server { host: None, listeners: vec![listener(Binding::Internet { admits }, Transport::Tls(Trust::Public))] };
    let paths = Topology::new([Host { id: "client", egress, .. }]).paths(&container("client"), &hosted)?;
    assert_eq!(paths.into_iter().map(|path| path.admission).collect::<Vec<_>>(), want);
    Ok(())
}

#[rstest]
#[case::the_first_one(Transport::Plain, None, Ok([100, 64, 0, 4]))]
#[case::another_encrypted_one_when_the_first_is_silent(Transport::Tls(Trust::Public), Some([100, 64, 0, 4]), Ok([10, 20, 0, 4]))]
#[case::none_that_gives_up_encryption(Transport::Plain, Some([100, 64, 0, 4]), Err([100, 64, 0, 4]))]
fn of_the_ways_to_a_server_the_first_that_answers_is_taken(#[case] transport: Transport, #[case] silent: Option<[u8; 4]>, #[case] want: Result<[u8; 4], [u8; 4]>) -> Result<(), Unreachable> {
    let (office, mesh) = (OFFICE.member(4), MESH.member(4));
    let listeners = server(vec![plain(&mesh, None), listener(Binding::from(&office), transport)]);
    let topology = Topology::new([host("server", [office, mesh]), host("client", [OFFICE.member(9), MESH.member(9)])]);
    let candidates = BTreeMap::from([("db", topology.paths(&container("client"), &listeners)?)]);
    let dial = async |sockets: BTreeSet<SocketAddr>| {
        let unanswered = sockets.into_iter().filter(|socket| silent.is_some_and(|silent| socket.ip() == IpAddr::from(silent)));
        Ok::<_, Unanswered>(unanswered.map(|socket| (socket, "timed out".to_owned())).collect())
    };
    let selected = pin!(select(candidates, dial)).poll(&mut Context::from_waker(Waker::noop()));
    let reached = |paths: BTreeMap<_, Path<_>>| paths.values().flat_map(Path::sockets).collect::<Vec<_>>();
    let socket = |address: [u8; 4]| SocketAddr::new(IpAddr::from(address), PORT.get());
    assert_eq!(selected.map(|selected| selected.map(reached).map_err(|unanswered| unanswered.socket)), Poll::Ready(want.map(|address| vec![socket(address)]).map_err(socket)));
    Ok(())
}
