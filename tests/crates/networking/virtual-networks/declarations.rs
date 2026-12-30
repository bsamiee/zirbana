use core::mem::{Discriminant, discriminant};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, connected};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IngressRule, Ipv6Access, Protocol};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Observed, SubnetSpec, Topology};

use super::accounts::{account, project, spec, subscription, team};

// --- [FIXTURES] ------------------------------------------------------------------------

fn aws() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(account()?)) }

fn digitalocean() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(team()?)) }

fn azure() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(subscription()?)) }

fn google() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(project()?)) }

fn with_subnet(range: &str, subnet: SubnetSpec) -> Outcome<NetworkSpec> { Ok(NetworkSpec { subnets: BTreeMap::from([(range.parse()?, subnet)]), ..spec("10.20.0.0/16")? }) }

fn routed(destination: &str, subnet: SubnetSpec) -> Outcome<NetworkSpec> {
    with_subnet("10.20.1.0/24", SubnetSpec { routes: BTreeMap::from([(destination.parse()?, Some("router".to_owned()))]), ..subnet })
}

fn behind(uplink: &str) -> Outcome<NetworkSpec> {
    let nat = NatSpec { uplink: Some(uplink.parse()?), ..NatSpec::default() };
    Ok(NetworkSpec { ingress: Some(BTreeSet::new()), ..with_subnet("10.20.1.0/24", SubnetSpec { nat: Some(nat), ..SubnetSpec::default() })? })
}

fn refused(networks: impl IntoIterator<Item = (&'static str, Arc<dyn Networks>, NetworkSpec)>) -> Outcome<(String, Discriminant<Refusal>)> {
    match Topology::new(networks.into_iter().map(|(name, account, spec)| (name.to_owned(), account, spec)), BTreeMap::new()) {
        Err(ProviderError::Refused { resource, refusal, .. }) => Ok((resource, discriminant(&refusal))),
        Err(other) => Err(other.into()),
        Ok(topology) => Err(format!("a topology of {:?} was accepted", topology.keys()).into()),
    }
}

fn zones(request: &Request<Bytes>) -> Option<Value> {
    let zone = |name: &str, state: &str| format!("<item><zoneName>{name}</zoneName><zoneState>{state}</zoneState></item>");
    let held = [zone("us-west-2a", "available"), zone("us-west-2b", "available"), zone("us-west-2d", "constrained")].concat();
    let is_asked = str::from_utf8(request.body()).is_ok_and(|form| form.starts_with("Action=DescribeAvailabilityZones"));
    is_asked.then(|| json!(format!("<DescribeAvailabilityZonesResponse><availabilityZoneInfo>{held}</availabilityZoneInfo></DescribeAvailabilityZonesResponse>")))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_subnet_outside_its_network(digitalocean, || with_subnet("10.30.1.0/24", SubnetSpec::default()), "subnet 10.30.1.0/24 of shop", Refusal::Invalid)]
#[case::an_ipv6_range_nobody_assigns(digitalocean, || Ok(NetworkSpec { ipv6: true, ..spec("10.20.0.0/16")? }), "network of shop", Refusal::Unsupported)]
#[case::internal_ipv6_in_a_network_without_it(
    google,
    || with_subnet("10.20.1.0/24", SubnetSpec { ipv6: Some(Ipv6Access::Internal), ..SubnetSpec::default() }),
    "the internal IPv6 range of 10.20.1.0/24",
    Refusal::Invalid
)]
#[case::a_subnet_too_small_for_its_supplier(azure, || with_subnet("10.20.1.0/30", SubnetSpec::default()), "the new subnet 10.20.1.0/30", Refusal::Unsupported)]
#[case::a_rule_its_supplier_does_not_filter(
    azure,
    || Ok(NetworkSpec { ingress: Some(BTreeSet::from([IngressRule { protocol: Protocol::Icmp, source: "::/0".parse()? }])), ..spec("10.20.0.0/16")? }),
    "icmp from ::/0",
    Refusal::Unsupported
)]
#[case::a_route_to_a_machine_in_no_subnet(digitalocean, || routed("192.168.0.0/16", SubnetSpec::default()), "IP forwarding on router of shop", Refusal::Invalid)]
#[case::two_routes_to_one_destination(
    digitalocean,
    || routed("0.0.0.0/0", SubnetSpec { nat: Some(NatSpec { size: Some(NonZero::<u64>::MIN), ..NatSpec::default() }), ..SubnetSpec::default() }),
    "route table for 10.20.1.0/24 of shop",
    Refusal::Invalid
)]
#[case::a_way_out_through_a_machine_behind_it(
    azure,
    || routed("0.0.0.0/0", SubnetSpec { machines: BTreeSet::from(["router".to_owned()]), ..SubnetSpec::default() }),
    "the route of 10.20.1.0/24 to 0.0.0.0/0",
    Refusal::Invalid
)]
#[case::a_gateway_behind_itself(aws, || behind("10.20.1.0/24"), "NAT gateway for 10.20.1.0/24 of shop", Refusal::Invalid)]
#[case::a_gateway_in_a_subnet_nobody_declares(aws, || behind("10.20.2.0/24"), "NAT gateway for 10.20.1.0/24 of shop", Refusal::Invalid)]
#[case::a_gateway_in_a_subnet_where_its_supplier_has_none(azure, || behind("10.20.2.0/24"), "the NAT gateway of 10.20.1.0/24", Refusal::Unsupported)]
fn a_network_no_supplier_can_build_is_refused_without_a_request(
    #[case] account: fn() -> Outcome<Arc<dyn Networks>>,
    #[case] declared: fn() -> Outcome<NetworkSpec>,
    #[case] resource: &str,
    #[case] refusal: fn(&'static str) -> Refusal,
) -> Outcome {
    assert_eq!(refused([("shop", account()?, declared()?)])?, (resource.to_owned(), discriminant(&refusal(""))));
    Ok(())
}

#[rstest]
#[case::of_one_owner(digitalocean, |shop: &NetworkSpec, depot: NetworkSpec| NetworkSpec { owner: shop.owner, ..depot }, "10.30.0.0/16", &[], "network of depot")]
#[case::at_two_suppliers(azure, |_: &NetworkSpec, depot: NetworkSpec| depot, "10.30.0.0/16", &["depot"], "peering with depot of shop")]
#[case::with_one_range(digitalocean, |_: &NetworkSpec, depot: NetworkSpec| depot, "10.20.128.0/20", &["depot"], "peering with depot of shop")]
#[case::where_one_peers_with_itself(digitalocean, |_: &NetworkSpec, depot: NetworkSpec| depot, "10.30.0.0/16", &["shop"], "peering with shop of shop")]
fn networks_that_cannot_stand_together_are_refused_without_a_request(
    #[case] account: fn() -> Outcome<Arc<dyn Networks>>,
    #[case] beside: fn(&NetworkSpec, NetworkSpec) -> NetworkSpec,
    #[case] range: &str,
    #[case] peers: &[&str],
    #[case] resource: &str,
) -> Outcome {
    let shop = NetworkSpec { peers: peers.iter().map(|peer| (*peer).to_owned()).collect(), ..spec("10.20.0.0/16")? };
    let depot = beside(&shop, spec(range)?);
    assert_eq!(refused([("shop", digitalocean()?, shop), ("depot", account()?, depot)])?, (resource.to_owned(), discriminant(&Refusal::Invalid(""))));
    Ok(())
}

#[rstest]
#[case::in_an_open_zone("us-west-2a", None, true)]
#[case::in_a_constrained_zone("us-west-2d", None, false)]
#[case::behind_a_subnet_in_an_open_zone("us-west-2d", Some("us-west-2b"), true)]
#[case::behind_a_subnet_in_a_constrained_zone("us-west-2a", Some("us-west-2d"), false)]
fn a_new_nat_gateway_needs_a_zone_that_makes_one(#[case] own: &str, #[case] beside: Option<&str>, #[case] is_made: bool) -> Outcome {
    let edge = "10.20.2.0/24";
    let subnet = |zone: &str| SubnetSpec { location: Some(zone.to_owned()), ..SubnetSpec::default() };
    let nat = NatSpec { uplink: beside.map(|_| edge.parse()).transpose()?, ..NatSpec::default() };
    let behind = [("10.20.1.0/24".parse()?, SubnetSpec { nat: Some(nat), ..subnet(own) })];
    let subnets = behind.into_iter().chain(beside.map(|zone| Outcome::Ok((edge.parse()?, subnet(zone)))).transpose()?).collect();
    let declared = NetworkSpec { ingress: Some(BTreeSet::new()), subnets, ..spec("10.20.0.0/16")? };
    connected(Answers(zones), |_, runtime| {
        let topology = Topology::new([("shop".to_owned(), aws()?, declared)], BTreeMap::new())?;
        let checked = runtime.block_on(topology.check_gateways("shop", &Observed::default()));
        let refused = checked.err().map(|error| error.to_string());
        assert_eq!(refused.is_none(), is_made, "{refused:?}");
        assert!(refused.is_none_or(|reason| reason.contains("us-west-2d (zones that have one: us-west-2a, us-west-2b)")), "the plan names the zones to choose from");
        Ok(())
    })
}
