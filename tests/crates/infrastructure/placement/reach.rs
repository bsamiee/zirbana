use core::net::IpAddr;
use core::num::NonZero;

use rstest::rstest;
use zirbana::reference::EnvironmentAddress;
use zirbana_placement::reach::{Endpoint, Gap, Host, Interface, NetworkIdentity, Path, Reader};

use crate::Failure;

// --- [FIXTURES] ------------------------------------------------------------------------

const SERVER: &str = "10.20.1.4";

const CLIENT: &str = "10.20.1.9";

fn cloud(id: &str) -> NetworkIdentity { NetworkIdentity::Cloud { provider: "DigitalOcean".to_owned(), id: id.to_owned(), immutable: id.to_owned() } }

fn tailnet(name: &str) -> NetworkIdentity { NetworkIdentity::Mesh(format!("Tailscale {name}")) }

fn interface(address: &str, range: &str, network: Option<NetworkIdentity>, peers: Option<NetworkIdentity>) -> Result<Interface, Failure> {
    let parsed = address.parse().ok().zip(range.parse().ok()).ok_or(Failure::Missing("address in a range"))?;
    Ok(Interface { address: parsed.0, range: parsed.1, network, peers: peers.into_iter().collect() })
}

fn host(key: &str, interfaces: impl IntoIterator<Item = Interface>) -> Host { Host { key: key.to_owned(), interfaces: interfaces.into_iter().collect() } }

fn consumer() -> Result<EnvironmentAddress, Failure> { Ok("shop/production".parse()?) }

fn endpoints(address: &str, consumers: &[EnvironmentAddress], admits: Option<&str>) -> Result<Vec<Endpoint>, Failure> {
    let address = address.parse::<IpAddr>().map_err(|_| Failure::Missing("address of the server"))?;
    let admits = admits.map(|range| range.parse().map(|range| [range].into())).transpose().map_err(|_| Failure::Missing("range the firewall admits"))?;
    let port = NonZero::new(32_768).ok_or(Failure::Missing("port"))?;
    let paths = [Path::Loopback, Path::Bridge { consumers: consumers.iter().cloned().collect() }, Path::Private { address, admits }];
    Ok(paths.map(|path| Endpoint { path, sockets: vec![(url::Host::Domain("server".to_owned()), port)] }).into())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::one_network_by_its_native_id(interface(SERVER, "10.20.0.0/16", Some(cloud("a")), None), interface("10.21.0.9", "10.21.0.0/16", Some(cloud("a")), None), Ok(()))]
#[case::a_peering_the_consumer_declared(interface(SERVER, "10.20.0.0/16", Some(cloud("a")), None), interface("10.30.0.9", "10.30.0.0/16", Some(cloud("b")), Some(cloud("a"))), Ok(()))]
#[case::a_peering_the_producer_declared(interface(SERVER, "10.20.0.0/16", Some(cloud("a")), Some(cloud("b"))), interface("10.30.0.9", "10.30.0.0/16", Some(cloud("b")), None), Ok(()))]
#[case::equal_ranges_of_two_networks(interface(SERVER, "10.20.0.0/16", Some(cloud("a")), None), interface(CLIENT, "10.20.0.0/16", Some(cloud("b")), None), Err(Gap::Apart))]
#[case::one_mesh(interface("100.64.0.4", "100.64.0.4/32", Some(tailnet("example.com")), None), interface("100.64.0.9", "100.64.0.9/32", Some(tailnet("example.com")), None), Ok(()))]
#[case::two_meshes(interface("100.64.0.4", "100.64.0.4/32", Some(tailnet("example.com")), None), interface("100.64.0.9", "100.64.0.9/32", Some(tailnet("example.org")), None), Err(Gap::Apart))]
#[case::a_network_made_elsewhere(interface(SERVER, "10.20.0.0/16", None, None), interface(CLIENT, "10.20.1.0/24", None, None), Ok(()))]
#[case::a_network_one_side_ordered(interface(SERVER, "10.20.0.0/16", Some(cloud("a")), None), interface(CLIENT, "10.20.0.0/16", None, None), Ok(()))]
#[case::a_range_that_ends_before_the_server(interface(SERVER, "10.20.0.0/16", None, None), interface("10.20.9.9", "10.20.9.0/24", None, None), Err(Gap::Apart))]
#[case::an_address_both_machines_have(interface(SERVER, "10.20.0.0/16", None, None), interface(SERVER, "10.20.0.0/16", None, None), Err(Gap::Apart))]
fn machines_reach_each_other_by_a_network_both_know(#[case] server: Result<Interface, Failure>, #[case] client: Result<Interface, Failure>, #[case] want: Result<(), Gap>) -> Result<(), Failure> {
    let (server, client, consumer) = (server?, client?, consumer()?);
    let offered = endpoints(&server.address.to_string(), &[], None)?;
    let got = host("server", [server]).reached(&offered, (&consumer, &host("client", [client])), Reader::Container).map(|reached| reached.into_iter().cloned().collect::<Vec<_>>());
    assert_eq!(got, want.map(|()| offered.last().cloned().into_iter().collect()));
    Ok(())
}

#[rstest]
#[case::container_the_producer_let_in(Reader::Container, true, Ok(1))]
#[case::container_before_the_producer_applied(Reader::Container, false, Err(Gap::Closed))]
#[case::daemon(Reader::Daemon, false, Ok(0))]
fn programs_of_one_machine_meet_there(#[case] reader: Reader, #[case] is_let_in: bool, #[case] want: Result<usize, Gap>) -> Result<(), Failure> {
    let (consumer, on) = (consumer()?, || Ok::<_, Failure>(host("shared", [interface(SERVER, "10.20.0.0/16", Some(cloud("a")), None)?])));
    let offered = endpoints(SERVER, if is_let_in { core::slice::from_ref(&consumer) } else { &[] }, None)?;
    let got = on()?.reached(&offered, (&consumer, &on()?), reader).map(|reached| reached.into_iter().cloned().collect::<Vec<_>>());
    assert_eq!(got, want.map(|index| offered.get(index).cloned().into_iter().collect()));
    Ok(())
}

#[rstest]
#[case::the_client("10.20.1.9/32", Ok(1))]
#[case::another_machine("10.20.1.8/32", Err(Gap::Closed))]
fn a_managed_firewall_decides_over_a_private_address(#[case] admits: &str, #[case] want: Result<usize, Gap>) -> Result<(), Failure> {
    let (server, client) = (interface(SERVER, "10.20.0.0/16", Some(cloud("a")), None)?, interface(CLIENT, "10.20.0.0/16", Some(cloud("a")), None)?);
    let offered = endpoints(SERVER, &[], Some(admits))?;
    let got = host("server", [server]).reached(&offered, (&consumer()?, &host("client", [client])), Reader::Daemon).map(|reached| reached.len().get());
    assert_eq!(got, want);
    Ok(())
}
