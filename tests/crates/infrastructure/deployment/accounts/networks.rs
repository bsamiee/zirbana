use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::BTreeMap;

use ipnet::Ipv4Net;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nebts;
use rstest::rstest;
use serde_json::Value;
use zirbana::literal;
use zirbana::network::Wireguard;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts_tests::{Objects, Outcome, Shelf};
use zirbana_declarations::{Environment, Machine, Vpc};
use zirbana_declarations::{aws, digitalocean, environment, json, machine, nat, subnet, vpc, wireguard};
use zirbana_deployment::retirement::report::{Reason, Settlement};
use zirbana_deployment::state::work::Infrastructure;
use zirbana_deployment::state::work::meshes::{JoinedMesh, MembershipRequest, MeshConfiguration, WireguardNetwork};
use zirbana_deployment::state::work::networks::{NetworkDetails, NetworkPart};
use zirbana_mesh_networks::Membership;
use zirbana_mesh_networks::peers::Peer;
use zirbana_provisioning::graph::{Action, Interruption};
use zirbana_provisioning::record::{Open, Request, State};
use zirbana_virtual_networks::resources::Network;
use zirbana_virtual_networks::topology::{PartSpec, RouteTarget};

use super::{at_digitalocean, droplet, droplets, retiring, tools};
use crate::aliases::HOST_KEY;
use crate::environments::{Checkout, OWNER, bought, declared, naming, object, standing};
use crate::{closed, server, unprivileged};

// --- [VALUES] --------------------------------------------------------------------------

const PEERING: &str = "network:apps/peering:data";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn subnets(objects: &Objects) -> BTreeMap<String, String> {
    let collections = objects.rows("vpcs").map(|(network, _)| format!("{network}/subnets")).collect_vec();
    collections.iter().flat_map(|held| objects.rows(held)).filter_map(|(place, subnet)| Some((subnet["ip_range"].as_str()?.to_owned(), place.clone()))).collect()
}

fn ranges(shelf: &Shelf) -> Vec<String> { shelf.change(|objects| subnets(objects).into_keys().collect()) }

fn enter(shelf: &Shelf, range: &str, members: &[&str]) {
    shelf.change(|objects| {
        let subnet = subnets(objects).remove(range).unwrap_or_default();
        members.iter().for_each(|member| objects.stock(&format!("{subnet}/members/{member}"), &json!({ "urn": format!("do:{member}") })));
    });
}

fn leave(shelf: &Shelf, range: &str, member: &str) -> Option<Value> { shelf.change(|objects| objects.remove(&format!("{}/members/{member}", subnets(objects).remove(range)?))) }

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn office(ranges: &[&str]) -> Vpc { vpc("office", "10.30.0.0/16").provider(digitalocean::vpc("fra1")).subnets(ranges.iter().map(|range| subnet(*range))) }
fn within(network: Vpc) -> Environment { environment("production").networks(network) }
fn leaving_by(size: i32) -> Environment { within(vpc("office", "10.30.0.0/16").provider(digitalocean::vpc("fra1")).subnets(subnet("10.30.1.0/24").nat(nat().size(size)))) }

fn guarding(member: &Machine) -> Environment {
    let guarded = vpc("office", "10.30.0.0/16").provider(digitalocean::vpc("fra1")).operators("198.51.100.0/24").subnets(subnet("10.30.1.0/24").machines(member));
    within(guarded).machines(member)
}

fn launched() -> Machine { machine("web", droplet().launch(digitalocean::Launch::new("debian-13-x64"))).connection(unprivileged()) }
fn data() -> Vpc { vpc("data", "10.1.0.0/16").provider(aws::vpc("eu-west-1").credential("UNSET")) }
fn apps(peers: Option<Vpc>) -> Vpc { vpc("apps", "10.0.0.0/16").provider(aws::vpc("eu-west-1").credential("UNSET")).peers(peers) }

// --- [RECORDS]

fn peering() -> Request<Infrastructure> {
    let needs = ["apps", "data"].map(|network| Segment::Network(literal!(Name, network)).into());
    Request { dependencies: needs.into(), ..standing::<NetworkPart>(bought(object::<Network>(Some("token"), "pcx-1"), NetworkDetails { .. })) }
}

fn ended(state: State<Infrastructure>) -> Request<Infrastructure> { Request { state, ..peering() } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SUBNETS]

#[test]
fn a_subnet_leaves_with_the_retired_machine_in_it_once_nothing_else_is_there() -> Outcome {
    at_digitalocean(droplets, async |shelf| {
        let first = Checkout::declaring(&tools(within(office(&["10.30.1.0/24", "10.30.2.0/24"]))))?;
        first.converge().await?;
        enter(shelf, "10.30.2.0/24", &["droplet:7", "loadbalancer:7"]);
        let next = first.next(retiring(droplet()).networks(office(&["10.30.1.0/24"])))?;
        next.record_server(Some("token"), "7").await?;
        let remove = async || -> Outcome<_> {
            let outcomes = next.remove(naming(&[])?).await?.outcomes;
            Ok((outcomes.iter().any(|outcome| matches!(outcome.settlement, Settlement::Kept(Reason::Unnamed(_)))), ranges(shelf)))
        };
        assert_eq!(remove().await?, (true, ["10.30.1.0/24", "10.30.2.0/24"].map(str::to_owned).into()), "something else has the number of that machine");
        leave(shelf, "10.30.2.0/24", "loadbalancer:7").ok_or("nothing else was in the subnet")?;
        assert_eq!(remove().await?, (false, vec!["10.30.1.0/24".to_owned()]), "the machine went before its subnet");
        Ok(())
    })
}

#[test]
fn a_new_subnet_takes_the_range_of_a_former_one_once_nobody_is_there() -> Outcome {
    at_digitalocean(droplets, async |shelf| {
        let first = Checkout::declaring(&tools(within(office(&["10.30.1.0/24", "10.30.2.0/23", "10.30.4.0/24"]))))?;
        first.converge().await?;
        enter(shelf, "10.30.2.0/23", &["droplet:99"]);
        let next = first.next(within(office(&["10.30.1.0/24", "10.30.2.0/24"])))?;
        let refused = next.converge().await;
        let is_named = refused.as_ref().is_err_and(|failure| failure.to_string().contains("network:office/subnet:10.30.2.0/23"));
        assert_eq!((is_named, ranges(shelf)), (true, ["10.30.1.0/24", "10.30.2.0/23", "10.30.4.0/24"].map(str::to_owned).into()), "{refused:?}");
        leave(shelf, "10.30.2.0/23", "droplet:99").ok_or("nobody was in the subnet")?;
        next.converge().await?;
        assert_eq!(ranges(shelf), ["10.30.1.0/24", "10.30.2.0/24", "10.30.4.0/24"]);
        Ok(())
    })
}

// --- [FIREWALLS]

#[rstest]
#[case::another_size_of_its_gateway(leaving_by(1), &[], leaving_by(2), "network:office/subnet:10.30.1.0/24/gateway")]
#[case::a_firewall_around_its_members(within(office(&["10.30.1.0/24"])), &["droplet:7"], guarding(&launched()), "network:office/ingress")]
fn a_plan_warns_that_connections_can_break_for(#[case] former: Environment, #[case] members: &[&str], #[case] next: Environment, #[case] address: &str) -> Outcome {
    let publishing = |objects: &mut Objects| {
        droplets(objects);
        ["vpcs", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
    };
    at_digitalocean(publishing, async |shelf| {
        let first = Checkout::declaring(&tools(former))?;
        first.converge().await?;
        enter(shelf, "10.30.1.0/24", members);
        let step = first.next(next)?.step(address).await?;
        assert_eq!((step.action.is_change(), step.interruption), (true, Interruption::Connections), "{step}");
        Ok(())
    })
}

#[rstest]
#[case::beside_a_member_elsewhere(Some(closed("desk")), &["0.0.0.0/0", "::/0"])]
#[case::around_all_members(None, &[])]
fn a_supplier_network_opens_the_port_of_a_mesh_once_a_member_stands_outside_of_it(#[case] elsewhere: Option<Machine>, #[case] admitted: &[&str]) -> Outcome {
    at_digitalocean(droplets, async |shelf| {
        let production = guarding(&server("web", droplet()).existing("7")).machines(elsewhere).mesh(wireguard::network().port(51_999));
        let applied = Checkout::declaring(&tools(production))?.apply().await?;
        let rules = shelf.change(|objects| objects.rows("firewalls").filter_map(|(_, firewall)| firewall["inbound_rules"].as_array()).flatten().cloned().collect_vec());
        let opening = rules.iter().filter(|rule| rule["protocol"] == "udp" && rule["ports"] == "51999");
        let sources = opening.filter_map(|rule| rule["sources"]["addresses"].as_array()).flatten().filter_map(Value::as_str);
        assert_eq!(sources.sorted().collect_vec(), admitted, "{}", applied.plan);
        Ok(())
    })
}

// --- [ROUTES]

#[test]
fn a_machine_forwards_while_a_recorded_route_table_outside_the_definition_leads_there() -> Outcome {
    const FORWARDING: &str = "machine:hub/forwarding";
    at_digitalocean(droplets, async |_| {
        let hub = server("hub", droplet()).existing("7");
        let part = |spec| Request { work: NetworkPart { spec, provider: None, origin: None }.into(), ..Request::completed((), ()) };
        let ends = async |routed: &str| -> Outcome<_> {
            let checkout = Checkout::declaring(&tools(guarding(&hub)))?;
            checkout.place(FORWARDING, part(PartSpec::IpForwarding)).await?;
            let routes = [("0.0.0.0/0".parse()?, RouteTarget::Machine("hub".to_owned()))].into();
            let table = Request { dependencies: [FORWARDING.parse()?].into(), ..part(PartSpec::RouteTable { routes }) };
            checkout.place(&format!("network:office/subnet:{routed}/route-table"), table).await?;
            let plan = checkout.inspect().await?;
            let changes = plan.changes.as_ref().ok_or_else(|| plan.to_string())?;
            Ok(changes.find(&FORWARDING.parse()?).is_some())
        };
        assert_eq!([ends("10.30.2.0/24").await?, ends("10.30.1.0/24").await?], [false, true], "to a subnet that left, and to one that routes otherwise now");
        Ok(())
    })
}

#[rstest]
#[case::stays_as_declared(vec![apps(Some(data())), data()], vec![peering()], &[], &[])]
#[case::leaves_once_neither_side_declares_it(vec![apps(None), data()], vec![peering()], &[], &[PEERING])]
#[case::leaves_before_its_network(vec![apps(None)], vec![peering()], &["network:data"], &[PEERING])]
#[case::stays_while_its_order_is_open(vec![apps(None)], vec![ended(State::Open(Open { .. }))], &[PEERING, "network:data"], &[])]
#[case::holds_no_network_after_a_refusal(vec![apps(None)], vec![ended(State::Rejected { at: Timestamp::UNIX_EPOCH, reason: "peering limit".to_owned() })], &[], &["network:data"])]
#[case::holds_no_network_after_its_removal(vec![apps(None)], vec![peering(), Request { action: Action::Remove, ..Request::completed((), ()) }], &[], &["network:data"])]
#[tokio::test]
async fn a_peering(#[case] networks: Vec<Vpc>, #[case] requests: Vec<Request<Infrastructure>>, #[case] kept: &[&str], #[case] asked: &[&str]) -> Outcome {
    let checkout = Checkout::declaring(&tools(environment("production").networks(networks)))?;
    let former = declared(environment("production").networks([apps(Some(data())), data()]))?;
    checkout.update(|state| state.declared = Some(Box::new(former))).await?;
    for network in ["network:apps", "network:data"] {
        checkout.place(network, standing::<NetworkPart>(bought(object::<Network>(Some("token"), network), NetworkDetails { .. }))).await?;
    }
    for request in requests {
        checkout.place(PEERING, request).await?;
    }
    let outcomes = checkout.removal(naming(&[])?).await?.outcomes;
    let settled = outcomes.into_iter().partition::<Vec<_>, _>(|outcome| matches!(outcome.settlement, Settlement::Kept(_)));
    let targets = <[_; 2]>::from(settled).map(|outcomes| outcomes.iter().map(|outcome| outcome.target.to_string()).sorted().collect_vec());
    assert_eq!(targets, [kept, asked], "what stays, and what its supplier is asked for");
    Ok(())
}

// --- [MESHES]

#[rstest]
#[case::beside_one_that_stays(&["data"], &["machine:web"], &["machine:data", "machine:web"])]
#[case::with_the_other_one(&[], &["machine:data", "machine:web"], &[])]
fn a_silent_machine_leaves_its_mesh_once_every_silent_member_knows_or_goes_too(#[case] staying: &[&str], #[case] forgotten: &[&str], #[case] left: &[&str]) -> Outcome {
    const MEMBERS: [(&str, Ipv4Addr, &str); 2] =
        [("data", Ipv4Addr::new(10, 77, 0, 1), "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="), ("web", Ipv4Addr::new(10, 77, 0, 2), "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=")];
    let meshed = |machines: &[&str]| environment("production").machines(machines.iter().map(|name| closed(name))).mesh(wireguard::network().range("10.77.0.0/24"));
    Checkout::with_suppliers(&tools(meshed(staying)), async |checkout| {
        let range = "10.77.0.0/24".parse::<Ipv4Net>()?;
        for (name, address, key) in MEMBERS {
            let addresses = nebts![IpAddr::V4(address)];
            let membership = Membership { member: object::<Peer>(Some("token"), key), name: name.to_owned(), interface: "wg0".to_owned(), addresses, ranges: [range.into()].into() };
            let joined = Request::completed(MembershipRequest { mesh: Wireguard { range: Some(range), .. }.into(), address: Some(address) }, JoinedMesh { request: OWNER, membership });
            checkout.place(&format!("machine:{name}/mesh:{OWNER}"), joined).await?;
        }
        let members = MEMBERS.map(|(name, address, _)| (literal!(Id<Machine>, name), address)).into();
        let (port, mtu) = const { (NonZero::new(51_820).unwrap(), NonZero::new(1_280).unwrap()) };
        let network = MeshConfiguration::Wireguard(WireguardNetwork { range, port, mtu, members, .. });
        checkout.place(&format!("mesh:{OWNER}"), Request::completed(network, BTreeMap::new())).await?;
        let (former, hosts) = (declared(meshed(&["data", "web"]))?, MEMBERS.map(|(name, ..)| (literal!(Id<Machine>, name), HOST_KEY.to_owned())));
        checkout.update(|state| (state.declared = Some(Box::new(former)), state.hosts.extend(hosts))).await?;
        let settled = checkout.remove(naming(forgotten)?).await?.outcomes;
        let state = checkout.state().await?;
        let joined = state.records.iter().filter(|(address, record)| address.kind() == Kind::Mesh && address.segments().len() > 1 && record.current.is_some());
        let joined = joined.map(|(address, _)| Address::from(address.root().clone()).to_string()).collect_vec();
        assert_eq!([state.hosts.keys().map(ToString::to_string).collect_vec(), joined], [left; 2], "{settled:?}");
        Ok(())
    })
}
