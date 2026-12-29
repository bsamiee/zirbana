use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use zirbana::reference::{Id, Kind};
use zirbana::{decoding::read, errors::InvalidValue, names::Name, project::Document};
use zirbana_placement::{PlanError, errors::PlacementConflict, network::PathKind, scheduling::Evidence};
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::decode;

use crate::{DB, Failure, app, target};

// --- [VALUES] --------------------------------------------------------------------------

const TAILNET: &str = r#","network":{"tailscale.tailnet":{"tailnet":"example.org"}}"#;

const PEERS: &str = r#"{"web":["100.100.0.17"],"box":["100.100.0.18"]}"#;

const OFFICE: &str = r#"{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web","machine:box"]}]}"#;

const ROUTED: &str = r#"{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[
    {"cidr":"10.30.1.0/24","machines":["machine:web","machine:hub"],"routes":[{"to":"10.30.2.0/24","via":"machine:hub"}]},
    {"cidr":"10.30.2.0/24","machines":["machine:box","machine:hub"],"routes":[{"to":"10.30.1.0/24","via":"machine:hub"}]}]}"#;

const ROUTED_BACK: &str = r#"{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web"]},
    {"cidr":"10.30.2.0/24","machines":["machine:box","machine:hub"],"routes":[{"to":"10.30.1.0/24","via":"machine:hub"}]}]}"#;

const WHOLE_BLOCK: &str = r#"{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[
    {"cidr":"10.30.1.0/24","machines":["machine:web","machine:hub"],"routes":[{"to":"10.30.0.0/16","via":"machine:hub"}]},{"cidr":"10.30.2.0/24","machines":["machine:box"]}]}"#;

const SUPPLIED_BLOCK: &str = r#"{"id":"network:office","blocks":["10.30.0.0/16"],"provider":{"digitalocean.vpc":{"region":"fra1"}},"subnets":[
    {"cidr":"10.30.1.0/24","machines":["machine:web","machine:hub"],"routes":[{"to":"10.30.0.0/16","via":"machine:hub"}]},{"cidr":"10.30.2.0/24","machines":["machine:box"]}]}"#;

const ONE_WAY_EACH: &str = r#"{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web"]},
    {"cidr":"10.30.2.0/24","machines":["machine:box","machine:hub"],"routes":[{"to":"10.30.1.0/24","via":"machine:hub"}]}]},
    {"id":"network:lab","blocks":["10.40.0.0/16"],"subnets":[{"cidr":"10.40.2.0/24","machines":["machine:box"]},
    {"cidr":"10.40.1.0/24","machines":["machine:web","machine:hub"],"routes":[{"to":"10.40.2.0/24","via":"machine:hub"}]}]}"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Topology {
    mesh: &'static str = "",
    networks: &'static str = "",
    addresses: &'static str = "{}",
    overlay: &'static str = "{}",
    starting: &'static [&'static str] = &[],
    unavailable: &'static [&'static str] = &[],
}

impl Topology {
    fn setup(self) -> Result<(Document, Evidence), Failure> {
        let machines = ["box", "hub", "web"].map(|name| format!(r#"{{"id":"machine:{name}","capacity":{{"digitalocean.droplet":{{"region":"fra1","size":"s-1vcpu-1gb"}}}}}}"#)).join(",");
        let place = r#"{"workload":"app:shop/process:web","on":"machine:web"},{"workload":"postgres","on":"machine:box"}"#;
        let stated = format!(r#"{{"id":"environment:production","machines":[{machines}],"networks":[{}],"place":[{place}]}}"#, self.networks);
        let shop = app("shop", DB);
        let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio"{},"apps":[{shop}],"environments":[{stated}]}}"#, self.mesh))?;
        let mut evidence = observed(target(&document)?);
        evidence.addresses.extend(read::<BTreeMap<Name, BTreeSet<IpAddr>>>(self.addresses.as_bytes())?);
        evidence.addresses.retain(|name, _| !self.starting.contains(&name.as_ref()));
        evidence.overlay_addresses = read(self.overlay.as_bytes())?;
        evidence.allocating = self.starting.iter().map(|name| name.parse::<Name>()).collect::<Result<_, InvalidValue>>()?;
        evidence.machines.iter_mut().filter(|(name, _)| self.unavailable.contains(&name.as_ref())).for_each(|(_, limits)| limits.available = false);
        Ok((document, evidence))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn database_from_web() -> Result<PlacementConflict, Failure> {
    Ok(PlacementConflict::Unreachable { workload: "app:shop/process:web".parse()?, machine: "web".parse()?, destination: "instance:main-app-shop-db".to_owned() })
}

fn conflicts<T>(outcome: Result<T, PlanError>) -> Result<Vec<PlacementConflict>, Failure> {
    match outcome {
        Ok(_) => Ok(Vec::new()),
        Err(PlanError::Conflicts(conflicts)) => Ok(conflicts.into_iter().filter(|conflict| !matches!(conflict, PlacementConflict::Count { .. })).collect()),
        Err(refused) => Err(refused.into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::one_subnet_beside_public_addresses(
    Topology { networks: OFFICE, addresses: r#"{"web":["10.30.1.17","198.51.100.7"],"box":["10.30.1.18","203.0.113.8"]}"#, .. }, "10.30.1.18", "10.30.1.17", || Ok([None, None])
)]
#[case::two_subnets_of_one_network(
    Topology { networks: r#"{"id":"network:office","blocks":["10.30.0.0/16"],
        "subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web"]},{"cidr":"10.30.2.0/24","machines":["machine:box"]}]}"#,
        addresses: r#"{"web":["10.30.1.17"],"box":["10.30.2.18"]}"#, .. }, "10.30.2.18", "10.30.1.17", || Ok([None, None])
)]
#[case::two_addresses_in_the_subnet(Topology { networks: OFFICE, addresses: r#"{"box":["10.30.1.19","10.30.1.18"],"web":["10.30.1.17"]}"#, .. }, "10.30.1.18", "10.30.1.17", || Ok([None, None]))]
#[case::skip_an_address_local_to_both_hosts(
    Topology { networks: OFFICE, addresses: r#"{"box":["10.30.1.18","10.30.1.19"],"web":["10.30.1.17","10.30.1.18"]}"#, .. }, "10.30.1.19", "10.30.1.17", || Ok([None, None])
)]
#[case::unique_local_ipv6(
    Topology { networks: r#"{"id":"network:office","blocks":["fd00:30::/48"],"subnets":[{"cidr":"fd00:30:0:1::/64","machines":["machine:web","machine:box"]}]}"#,
        addresses: r#"{"web":["fd00:30:0:1::17"],"box":["fd00:30:0:1::18"]}"#, .. }, "fd00:30:0:1::18", "fd00:30:0:1::17", || Ok([None, None])
)]
#[case::gateway_both_ways(
    Topology { networks: ROUTED, addresses: r#"{"web":["10.30.1.17"],"box":["10.30.2.18"]}"#, .. }, "10.30.2.18", "10.30.1.17",
    || Ok([Some(PathKind::Gateway { machine: "machine:hub".parse()? }), Some(PathKind::Gateway { machine: "machine:hub".parse()? })])
)]
#[case::gateway_for_the_whole_block_of_an_own_network(
    Topology { networks: WHOLE_BLOCK, addresses: r#"{"web":["10.30.1.17"],"box":["10.30.2.18"]}"#, .. }, "10.30.2.18", "10.30.1.17",
    || Ok([Some(PathKind::Gateway { machine: "machine:hub".parse()? }), None])
)]
#[case::no_gateway_for_a_block_that_digitalocean_routes_itself(
    Topology { networks: SUPPLIED_BLOCK, addresses: r#"{"web":["10.30.1.17"],"box":["10.30.2.18"]}"#, .. }, "10.30.2.18", "10.30.1.17", || Ok([None, None])
)]
#[case::gateway_on_the_way_back(
    Topology { networks: ROUTED_BACK, addresses: r#"{"web":["10.30.1.17"],"box":["10.30.2.18"]}"#, .. }, "10.30.2.18", "10.30.1.17",
    || Ok([None, Some(PathKind::Gateway { machine: "machine:hub".parse()? })])
)]
#[case::peered_networks(
    Topology { networks: r#"{"id":"network:office","blocks":["10.30.0.0/16"],"provider":{"digitalocean.vpc":{"region":"fra1"}},
        "subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web"]}],"peers":["network:lab"]},
        {"id":"network:lab","blocks":["10.40.0.0/16"],"provider":{"digitalocean.vpc":{"region":"fra1"}},"subnets":[{"cidr":"10.40.1.0/24","machines":["machine:box"]}]}"#,
        addresses: r#"{"web":["10.30.1.17"],"box":["10.40.1.18"]}"#, .. }, "10.40.1.18", "10.30.1.17",
    || Ok([Some(PathKind::Peering { destination_network: "lab".parse()? }), Some(PathKind::Peering { destination_network: "office".parse()? })])
)]
#[case::mesh_with_a_range_of_its_own(
    Topology { mesh: TAILNET, overlay: r#"{"web":["10.100.0.17"],"box":["10.100.0.18"]}"#, .. }, "10.100.0.18", "10.100.0.17", || Ok([Some(PathKind::Overlay), Some(PathKind::Overlay)])
)]
fn private_paths_resolve_both_directions(
    #[case] topology: Topology,
    #[case] server: IpAddr,
    #[case] caller: IpAddr,
    #[case] kinds: fn() -> Result<[Option<PathKind>; 2], Failure>,
) -> Result<(), Failure> {
    let (document, evidence) = topology.setup()?;
    let environment = target(&document)?;
    let placement = solved(&document, environment, evidence.clone())?;
    let admission = placement.admit(&document, environment, &evidence);
    admission.result?;
    let (from, to) = ("machine:web".parse::<Id<{ Kind::Machine }>>()?, "machine:box".parse::<Id<{ Kind::Machine }>>()?);
    let got = [placement.path(&from, &to), admission.paths.between(&to, &from).first()].map(|path| path.map(|path| (path.kind.clone(), path.observed)));
    let [forward, back] = kinds()?;
    assert_eq!(got, [Some((forward, Some(server))), Some((back, Some(caller)))], "to the server and back, {topology:?}");
    Ok(())
}

#[rstest]
#[case::no_network(Topology { addresses: r#"{"web":["10.30.1.17"],"box":["10.30.1.18"]}"#, .. })]
#[case::two_networks_without_a_peering(Topology { networks: r#"{"id":"network:office","blocks":["10.30.0.0/16"],"subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web"]}]},
    {"id":"network:lab","blocks":["10.40.0.0/16"],"subnets":[{"cidr":"10.40.1.0/24","machines":["machine:box"]}]}"#, .. })]
#[case::two_networks_peered_with_a_third(Topology { networks: r#"{"id":"network:office","blocks":["10.30.0.0/16"],"provider":{"digitalocean.vpc":{"region":"fra1"}},
    "subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web"]}],"peers":["network:hall"]},
    {"id":"network:lab","blocks":["10.40.0.0/16"],"provider":{"digitalocean.vpc":{"region":"fra1"}},"subnets":[{"cidr":"10.40.1.0/24","machines":["machine:box"]}],"peers":["network:hall"]},
    {"id":"network:hall","blocks":["10.50.0.0/16"],"provider":{"digitalocean.vpc":{"region":"fra1"}}}"#, .. })]
#[case::subnets_of_two_address_families(Topology { networks: r#"{"id":"network:office","blocks":["10.30.0.0/16","fd00:30::/48"],
    "subnets":[{"cidr":"10.30.1.0/24","machines":["machine:web"]},{"cidr":"fd00:30:0:1::/64","machines":["machine:box"]}]}"#, .. })]
#[case::unavailable_gateway(Topology { networks: ROUTED, unavailable: &["hub"], .. })]
#[case::unavailable_gateway_on_the_way_back(Topology { networks: ROUTED_BACK, unavailable: &["hub"], .. })]
#[case::a_way_there_in_one_network_and_back_in_another(Topology { networks: ONE_WAY_EACH, addresses: r#"{"web":["10.30.1.17","10.40.1.17"],"box":["10.30.2.18","10.40.2.18"]}"#,
    unavailable: &["hub"], .. })]
#[case::overlay_addresses_without_a_declared_tailnet(Topology { overlay: PEERS, .. })]
#[case::server_outside_the_declared_tailnet(Topology { mesh: TAILNET, overlay: r#"{"web":["100.100.0.17"]}"#, .. })]
#[case::server_address_outside_its_subnet(Topology { networks: OFFICE, addresses: r#"{"box":["10.30.9.18"]}"#, .. })]
#[case::caller_address_outside_its_subnet(Topology { networks: OFFICE, addresses: r#"{"web":["10.30.9.17"]}"#, .. })]
#[case::no_address_on_a_machine_that_runs(Topology { networks: OFFICE, addresses: r#"{"box":[]}"#, .. })]
#[case::mesh_address_already_on_the_caller(Topology { mesh: TAILNET, overlay: r#"{"web":["100.100.0.17","100.100.0.18"],"box":["100.100.0.18"]}"#, .. })]
fn missing_private_path_identifies_the_unreachable_server(#[case] topology: Topology) -> Result<(), Failure> {
    let (document, evidence) = topology.setup()?;
    let environment = target(&document)?;
    assert_eq!(conflicts(solved(&document, environment, evidence))?, [database_from_web()?], "{topology:?}");
    Ok(())
}

#[rstest]
#[case::both(OFFICE, &["box", "web"])]
#[case::gateway(ROUTED, &["hub"])]
fn admission_requires_observed_addresses_for_new_machines(#[case] networks: &'static str, #[case] starting: &'static [&'static str]) -> Result<(), Failure> {
    let (document, evidence) = Topology { networks, starting, .. }.setup()?;
    let environment = target(&document)?;
    let placement = solved(&document, environment, evidence.clone())?;
    assert_eq!(conflicts(placement.admit(&document, environment, &evidence).result)?, [database_from_web()?], "before an address of {starting:?} is seen");
    let addresses = observed(environment).addresses;
    Ok(placement.admit(&document, environment, &Evidence { addresses, ..evidence }).result?)
}
