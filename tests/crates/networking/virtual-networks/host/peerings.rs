use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_virtual_networks::resources::{IngressRule, NextHop, Resource, State};
use zirbana_virtual_networks::topology::{NetworkSpec, Part, ResourceKey, Source, SubnetSpec};
use zirbana_virtual_networks::{Networks, Topology};

use crate::cloud::started;

// --- [FIXTURES] ------------------------------------------------------------------------

const SETTLES: Duration = Duration::from_secs(30);

fn network(range: &str, subnet: &str, peers: &[&str]) -> Result<NetworkSpec, ipnet::AddrParseError> {
    let held = SubnetSpec { location: Some("us-west-2a".to_owned()), machines: BTreeSet::from([format!("machine in {subnet}")]), ..SubnetSpec::default() };
    Ok(NetworkSpec {
        owner: Uuid::new_v5(&Uuid::NAMESPACE_URL, range.as_bytes()),
        source: Source::Create,
        prefixes: BTreeSet::from([range.parse()?]),
        subnets: BTreeMap::from([(subnet.parse()?, held)]),
        peers: peers.iter().map(|peer| (*peer).to_owned()).collect(),
        ingress: None,
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn peered_networks_route_to_each_other_until_the_peering_is_removed() -> Result<(), Box<dyn Error>> {
    let account = started().await?;
    let networks = Arc::new(account) as Arc<dyn Networks>;
    let declared = |peers: &[&str], ingress: Option<BTreeSet<IngressRule>>| -> Result<Topology, Box<dyn Error>> {
        let shop = NetworkSpec { ingress, ..network("10.20.0.0/16", "10.20.1.0/24", peers)? };
        let warehouse = network("10.30.0.0/16", "10.30.1.0/24", &[])?;
        Ok(Topology::new([("shop".to_owned(), Arc::clone(&networks), shop), ("warehouse".to_owned(), Arc::clone(&networks), warehouse)], BTreeMap::new())?)
    };
    let peered = declared(&["warehouse"], None)?;
    let observed = peered.reconcile(None, SETTLES).await?;
    let of = |part, network: &str| ResourceKey { part, network: network.to_owned() };
    let [opened, accepted] = [("shop", "warehouse"), ("warehouse", "shop")].map(|(network, peer)| observed.get(&of(Part::Peering(peer.to_owned()), network)));
    let (opened, accepted) = opened.zip(accepted).ok_or("a network has no peering")?;
    assert_eq!(opened.identity, accepted.identity, "both networks name one peering");
    assert_eq!(accepted.observed.try_as_peering_ref().map(|peering| &peering.state), Some(&State::Active));
    for (network, subnet, destination) in [("shop", "10.20.1.0/24", "10.30.1.0/24"), ("warehouse", "10.30.1.0/24", "10.20.1.0/24")] {
        let table = observed.get(&of(Part::RouteTable(subnet.parse()?), network)).and_then(|found| found.observed.try_as_route_table_ref()).ok_or("the subnet has no route table")?;
        let hops = table.routes.iter().map(|route| (route.destination, route.next_hop.clone())).collect::<Vec<_>>();
        assert_eq!(hops, [(destination.parse()?, Some(NextHop::Peering(opened.identity.id.clone())))], "{network} routes to its peer");
    }
    for network in ["shop", "warehouse"] {
        assert_eq!(peered.changes(network, &observed)?, [], "a settled {network} needs no change");
    }

    let public = declared(&["warehouse"], Some(BTreeSet::new()))?;
    public.reconcile(Some(&peered), SETTLES).await?;
    let apart = declared(&[], Some(BTreeSet::new()))?;
    let settled = apart.reconcile(Some(&public), SETTLES).await?;
    assert_eq!(apart.changes("shop", &settled)?, [], "the subnet reaches the internet through the main table once its own is gone");
    let left = networks.discover().try_filter(|found| core::future::ready(found.owner.is_some())).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?;
    assert!(left.iter().all(|held| matches!(held, Resource::Network(_) | Resource::Subnet(_) | Resource::Firewall(_))), "the peering leaves with its routes: {left:?}");
    assert_eq!(left.len(), 5, "both networks, their subnets and the firewall stay");
    Ok(())
}
