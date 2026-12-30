use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use uuid::Uuid;
use zirbana_virtual_networks::resources::{ExplicitRoutes, NetworkCapabilities};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Part, PartSpec, ResourceKey, RouteTarget, Source, SubnetSpec, Topology};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_gateway_in_another_subnet_waits_for_the_way_out_of_that_subnet() -> Result<(), Box<dyn Error>> {
    let (public, private) = ("10.20.1.0/24".parse::<IpNet>()?, "10.20.2.0/24".parse::<IpNet>()?);
    let waits_for = |uplink: Option<IpNet>| {
        let subnets = BTreeMap::from([(public, SubnetSpec::default()), (private, SubnetSpec { nat: Some(NatSpec { uplink, ..NatSpec::default() }), ..SubnetSpec::default() })]);
        let (owner, ingress) = (Uuid::from_u128(1), Some(BTreeSet::new()));
        let spec = NetworkSpec { owner, source: Source::Create, prefixes: BTreeSet::new(), ipv6: false, subnets, peers: BTreeSet::new(), ingress };
        let topology = Topology::outline([("shop".to_owned(), NetworkCapabilities { explicit_routes: ExplicitRoutes::All, .. }, spec)]);
        let needed = topology.dependencies(&ResourceKey { part: Part::NatGateway(private), network: "shop".to_owned() });
        needed.into_iter().map(|key| key.part).collect::<BTreeSet<_>>()
    };
    let alone = BTreeSet::from([Part::Network, Part::Firewall, Part::Subnet(private)]);
    assert_eq!(waits_for(None), alone, "a regional gateway");
    assert_eq!(waits_for(Some(public)), &alone | &BTreeSet::from([Part::Subnet(public), Part::RouteTable(public)]), "a gateway in {public}");
    Ok(())
}

#[test]
fn a_subnet_routes_by_its_gateway_its_peers_and_what_the_supplier_leaves_to_it() -> Result<(), Box<dyn Error>> {
    let (public, translated) = ("10.20.1.0/24".parse::<IpNet>()?, "10.20.2.0/24".parse::<IpNet>()?);
    let (routed, far) = ("10.20.3.0/24".parse::<IpNet>()?, "10.30.1.0/24".parse::<IpNet>()?);
    let everywhere = "0.0.0.0/0".parse::<IpNet>()?;
    let populated = |machine: &str| SubnetSpec { machines: BTreeSet::from([machine.to_owned()]), ..SubnetSpec::default() };
    let network = |owner, subnets, ingress| NetworkSpec {
        owner: Uuid::from_u128(owner),
        source: Source::Create,
        prefixes: BTreeSet::new(),
        ipv6: false,
        subnets,
        peers: BTreeSet::from(["depot".to_owned()]),
        ingress,
    };
    let office = "192.168.0.0/16".parse::<IpNet>()?;
    let shop = BTreeMap::from([
        (public, SubnetSpec::default()),
        (translated, SubnetSpec { nat: Some(NatSpec::default()), ..populated("web") }),
        (routed, SubnetSpec { routes: BTreeMap::from([(everywhere, Some("router".to_owned())), (office, None)]), ..populated("worker") }),
    ]);
    let specs = [("shop", network(1, shop, Some(BTreeSet::new()))), ("depot", NetworkSpec { peers: BTreeSet::new(), ..network(2, BTreeMap::from([(far, populated("stock"))]), None) })];
    let targets = |capabilities: NetworkCapabilities| {
        let topology = Topology::outline(specs.clone().map(|(name, spec)| (name.to_owned(), capabilities, spec)));
        [public, translated, routed].map(|prefix| topology.part(&ResourceKey { part: Part::RouteTable(prefix), network: "shop".to_owned() }))
    };
    let table = |routes: &[(IpNet, RouteTarget)]| Some(PartSpec::RouteTable { routes: routes.iter().cloned().collect() });
    let (peer, router) = ((far, RouteTarget::Peering("depot".to_owned())), (everywhere, RouteTarget::Machine("router".to_owned())));
    let complete = NetworkCapabilities { explicit_routes: ExplicitRoutes::All, .. };
    let expected = [table(&[(everywhere, RouteTarget::InternetGateway)]), table(&[(everywhere, RouteTarget::NatGateway), peer.clone()]), table(&[router.clone(), peer])];
    assert_eq!(targets(complete), expected, "a supplier whose tables hold every route");
    assert_eq!(targets(NetworkCapabilities::default()), [table(&[]), table(&[]), table(&[router])], "a supplier that routes to gateways and peers itself");
    Ok(())
}
