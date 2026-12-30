use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts_tests::{Bytes, Cloud, Moto, Outcome, Reply, Request, online};
use zirbana_docker_tests::Service;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IngressRule, NextHop, Resource, State};
use zirbana_virtual_networks::topology::{NetworkSpec, Part, ResourceKey, Source, SubnetSpec, Topology};

use super::RECONCILE_TIMEOUT;
use super::ec2::{account, account_at};

// --- [FIXTURES] ------------------------------------------------------------------------

fn network(range: &str, subnet: &str, peers: &[&str]) -> Result<NetworkSpec, ipnet::AddrParseError> {
    let held = SubnetSpec { location: Some("us-west-2a".to_owned()), machines: BTreeSet::from([format!("machine in {subnet}")]), ..SubnetSpec::default() };
    Ok(NetworkSpec {
        owner: Uuid::new_v5(&Uuid::NAMESPACE_URL, range.as_bytes()),
        source: Source::Create,
        prefixes: BTreeSet::from([range.parse()?]),
        ipv6: false,
        subnets: BTreeMap::from([(subnet.parse()?, held)]),
        peers: peers.iter().map(|peer| (*peer).to_owned()).collect(),
        ingress: None,
    })
}

#[derive(Debug)]
struct Refusing(Moto);

#[async_trait]
impl Cloud for Refusing {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_told = request.body().starts_with(b"Action=DescribeVpcPeeringConnections");
        let (head, body) = self.0.answer(request).await.into_parts();
        let told = if is_told { String::from_utf8_lossy(&body).replace("pending-acceptance", "failed").into() } else { body };
        Reply::from_parts(head, told)
    }

    async fn reset(&self) -> Outcome { self.0.reset().await }

    fn is_near(&self) -> bool { self.0.is_near() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn peered_networks_route_to_each_other_until_the_peering_is_removed() -> Result<(), Box<dyn Error>> {
    let account = account().await?;
    let networks = Arc::new(account) as Arc<dyn Networks>;
    let declared = |peers: &[&str], ingress: Option<BTreeSet<IngressRule>>| -> Result<Topology, Box<dyn Error>> {
        let shop = NetworkSpec { ingress, ..network("10.20.0.0/16", "10.20.1.0/24", peers)? };
        let warehouse = network("10.30.0.0/16", "10.30.1.0/24", &[])?;
        Ok(Topology::new([("shop".to_owned(), Arc::clone(&networks), shop), ("warehouse".to_owned(), Arc::clone(&networks), warehouse)], BTreeMap::new())?)
    };
    let peered = declared(&["warehouse"], None)?;
    let observed = peered.reconcile(None, RECONCILE_TIMEOUT).await?;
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
    public.reconcile(Some(&peered), RECONCILE_TIMEOUT).await?;
    let apart = declared(&[], Some(BTreeSet::new()))?;
    let settled = apart.reconcile(Some(&public), RECONCILE_TIMEOUT).await?;
    assert_eq!(apart.changes("shop", &settled)?, [], "its own table still reaches the internet after the peering leaves");
    let left = networks.discover().try_filter(|found| core::future::ready(found.owner.is_some())).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?;
    assert!(left.iter().all(|held| matches!(held, Resource::Network(_) | Resource::Subnet(_) | Resource::Firewall(_) | Resource::RouteTable(_))), "the peering leaves: {left:?}");
    let tables = left.iter().filter_map(Resource::try_as_route_table_ref).collect::<Vec<_>>();
    assert_eq!(tables.len(), 1, "only the public subnet keeps a separate table");
    assert!(
        tables.iter().all(|table| table.routes.is_empty() && table.inherited.iter().any(|route| matches!(route.next_hop, Some(NextHop::InternetGateway(_))))),
        "the gateway route stays: {tables:?}"
    );
    Ok(())
}

#[test]
fn a_peering_that_fails_tells_its_reason_and_stands_in_no_removal() -> Outcome {
    online(Refusing(Moto::ec2(Service::moto()?.url())), async |internet| {
        let account = account_at(&internet.address).await;
        let (client, networks) = (Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let specs = [("shop", network("10.20.0.0/16", "10.20.1.0/24", &["warehouse"])?), ("warehouse", network("10.30.0.0/16", "10.30.1.0/24", &[])?)];
        let peered = Topology::new(specs.map(|(name, spec)| (name.to_owned(), Arc::clone(&networks), spec)), BTreeMap::new())?;
        let refused = Report::new(peered.reconcile(None, RECONCILE_TIMEOUT).await.err().ok_or("a failed peering settles")?).to_string();
        let native = client.describe_vpc_peering_connections().send().await?;
        let reason = native.vpc_peering_connections().first().and_then(|peering| peering.status()).and_then(|status| status.message()).ok_or("the cloud gives no reason")?;
        assert!(refused.contains(reason), "the refusal gives the reason of the provider, `{reason}`: {refused}");
        Topology::new([], BTreeMap::new())?.reconcile(Some(&peered), RECONCILE_TIMEOUT).await?;
        let left = networks.discover().try_filter(|found| core::future::ready(found.owner.is_some())).try_collect::<Vec<_>>().await?;
        assert_eq!(left, [], "both networks leave while the failed peering is still listed");
        Ok(())
    })
}
