use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use rstest::rstest;
use uuid::Uuid;
use zirbana_virtual_networks::resources::{ExplicitRoutes, NetworkCapabilities};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Part, PartSpec, RouteTarget, SubnetSpec, Topology};

use super::fixtures::key;

// --- [FIXTURES] ------------------------------------------------------------------------

const EVERYWHERE: IpNet = IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

const COMPLETE: NetworkCapabilities = NetworkCapabilities { explicit_routes: ExplicitRoutes::All, .. };

fn led_by(machine: &str) -> SubnetSpec {
    let routes = BTreeMap::from([(EVERYWHERE, Some(machine.to_owned())), (IpNet::new_assert(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0)), 16), None)]);
    SubnetSpec { routes, ..SubnetSpec::default() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_gateway_in_another_subnet_waits_for_the_way_out_of_that_subnet() -> Result<(), Box<dyn Error>> {
    let (public, private) = ("10.20.1.0/24".parse::<IpNet>()?, "10.20.2.0/24".parse::<IpNet>()?);
    let waits_for = |uplink: Option<IpNet>| {
        let subnets = BTreeMap::from([(public, SubnetSpec::default()), (private, SubnetSpec { nat: Some(NatSpec { uplink, ..NatSpec::default() }), ..SubnetSpec::default() })]);
        let spec = NetworkSpec { owner: Uuid::from_u128(1), subnets, ingress: Some(BTreeSet::new()), .. };
        let needed = Topology::outline([("shop".to_owned(), COMPLETE, spec)]).dependencies(&key(Part::NatGateway(private)));
        needed.into_iter().map(|key| key.part).collect::<BTreeSet<_>>()
    };
    let alone = BTreeSet::from([Part::Network, Part::Firewall, Part::Subnet(private)]);
    assert_eq!(waits_for(None), alone, "a regional gateway");
    assert_eq!(waits_for(Some(public)), &alone | &BTreeSet::from([Part::Subnet(public), Part::RouteTable(public)]), "a gateway in {public}");
    Ok(())
}

#[rstest]
#[case::by_the_internet_gateway(SubnetSpec::default(), RouteTarget::InternetGateway, false)]
#[case::by_its_nat_gateway(SubnetSpec { nat: Some(NatSpec::default()), ..SubnetSpec::default() }, RouteTarget::NatGateway, false)]
#[case::by_a_machine_and_past_no_gateway(led_by("router"), RouteTarget::Machine("router".to_owned()), true)]
fn a_subnet_leads_out(#[case] subnet: SubnetSpec, #[case] target: RouteTarget, #[case] is_stated: bool) -> Result<(), Box<dyn Error>> {
    let (near, far) = ("10.20.1.0/24".parse::<IpNet>()?, "10.30.1.0/24".parse::<IpNet>()?);
    let network = |owner, prefix, subnet| NetworkSpec { owner: Uuid::from_u128(owner), subnets: BTreeMap::from([(prefix, subnet)]), .. };
    let populated = |machine: &str, subnet: SubnetSpec| SubnetSpec { machines: BTreeSet::from([machine.to_owned()]), ..subnet };
    let shop = NetworkSpec { peers: BTreeSet::from(["depot".to_owned()]), ingress: Some(BTreeSet::new()), ..network(1, near, populated("web", subnet)) };
    let depot = network(2, far, populated("stock", SubnetSpec::default()));
    let table = |capabilities| Topology::outline([("shop".to_owned(), capabilities, shop.clone()), ("depot".to_owned(), capabilities, depot.clone())]).part(&key(Part::RouteTable(near)));
    let outward = (EVERYWHERE, target);
    let stated = PartSpec::RouteTable { routes: is_stated.then(|| outward.clone()).into_iter().collect() };
    let complete = PartSpec::RouteTable { routes: BTreeMap::from([outward, (far, RouteTarget::Peering("depot".to_owned()))]) };
    assert_eq!(table(COMPLETE), Some(complete), "a supplier whose tables hold every route");
    assert_eq!(table(NetworkCapabilities::default()), Some(stated), "a supplier that routes to gateways and peers itself");
    Ok(())
}
