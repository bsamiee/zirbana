use core::future::ready;
use std::collections::BTreeSet;
use std::error::Report;

use futures::{FutureExt, TryStreamExt};
use zirbana_accounts::Condition;
use zirbana_accounts_tests::{Cloud, Outcome};
use zirbana_virtual_networks::resources::{NextHop, Resource};
use zirbana_virtual_networks::topology::{NetworkSpec, Part, ResourceKey, SubnetSpec, Topology};

use super::{WITHIN, ZONE, in_zone, moto, on_aws};
use crate::fixtures::{opening, spec, topology, with_subnet};

// --- [FIXTURES] ------------------------------------------------------------------------

fn pair() -> Outcome<[(&'static str, NetworkSpec); 2]> {
    let populated = |range: &str, subnet: &str| {
        let machines = BTreeSet::from([format!("machine in {subnet}")]);
        with_subnet(&spec(range, &[])?, subnet, SubnetSpec { machines, ..in_zone(ZONE) })
    };
    let shop = NetworkSpec { peers: BTreeSet::from(["warehouse".to_owned()]), ..populated("10.20.0.0/16", "10.20.1.0/24")? };
    Ok([("shop", shop), ("warehouse", populated("10.30.0.0/16", "10.30.1.0/24")?)])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn peered_networks_route_to_each_other_until_the_peering_is_removed() -> Outcome {
    on_aws(moto()?, async |_, _, networks| {
        let [(_, shop), warehouse] = pair()?;
        let peered = topology(networks, [("shop", shop.clone()), warehouse.clone()])?;
        let observed = peered.reconcile(None, WITHIN).await?;
        let of = |part, network: &str| ResourceKey { part, network: network.to_owned() };
        let [opened, accepted] = [("shop", "warehouse"), ("warehouse", "shop")].map(|(network, peer)| observed.get(&of(Part::Peering(peer.to_owned()), network)));
        let (opened, accepted) = opened.zip(accepted).ok_or("a network has no peering")?;
        assert_eq!((&accepted.identity, &accepted.condition), (&opened.identity, &Condition::Ready), "both networks name one peering");
        for (network, subnet, destination) in [("shop", "10.20.1.0/24", "10.30.1.0/24"), ("warehouse", "10.30.1.0/24", "10.20.1.0/24")] {
            let table = observed.get(&of(Part::RouteTable(subnet.parse()?), network)).and_then(|found| found.observed.try_as_route_table_ref()).ok_or("the subnet has no route table")?;
            let hops = table.routes.iter().map(|route| (route.destination, route.next_hop.clone())).collect::<Vec<_>>();
            assert_eq!(hops, [(destination.parse()?, Some(NextHop::Peering(opened.identity.id.clone())))], "{network} routes to its peer");
            assert_eq!(peered.changes(network, &observed)?, [], "a settled {network} needs no change");
        }

        let public = topology(networks, [("shop", opening(&shop, &[])), warehouse.clone()])?;
        public.reconcile(Some(&peered), WITHIN).await?;
        let apart = topology(networks, [("shop", NetworkSpec { peers: BTreeSet::new(), ..opening(&shop, &[]) }), warehouse])?;
        let settled = apart.reconcile(Some(&public), WITHIN).await?;
        assert_eq!(apart.changes("shop", &settled)?, [], "its own table still reaches the internet after the peering leaves");
        let left = networks.discover().try_filter(|found| ready(found.owner.is_some())).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?;
        assert!(left.iter().all(|held| held.try_as_peering_ref().is_none()), "the peering leaves: {left:?}");
        let [table] = left.iter().filter_map(Resource::try_as_route_table_ref).collect::<Vec<_>>()[..] else { return Err(format!("only the public subnet keeps a table of its own: {left:?}").into()) };
        let leads_out = table.inherited.iter().any(|route| matches!(route.next_hop, Some(NextHop::InternetGateway(_))));
        assert!(table.routes.is_empty() && leads_out, "the gateway route stays: {table:?}");
        Ok(())
    })
}

#[test]
fn a_peering_that_fails_tells_its_reason_and_stands_in_no_removal() -> Outcome {
    let failing = moto()?.interposed(usize::MAX, |cloud, request| {
        let answered = async move { cloud.answer(request.clone()).await.map(|body| String::from_utf8_lossy(&body).replace("pending-acceptance", "failed").into()) };
        Some(answered.boxed())
    });
    on_aws(failing, async |_, client, networks| {
        let peered = topology(networks, pair()?)?;
        let refused = Report::new(peered.reconcile(None, WITHIN).await.err().ok_or("a failed peering settles")?).to_string();
        let native = client.describe_vpc_peering_connections().send().await?;
        let reason = native.vpc_peering_connections().first().and_then(|peering| peering.status()).and_then(|status| status.message()).ok_or("the cloud gives no reason")?;
        assert!(refused.contains(reason), "the refusal gives the reason of the provider, `{reason}`: {refused}");
        Topology::default().reconcile(Some(&peered), WITHIN).await?;
        let left = networks.discover().try_filter(|found| ready(found.owner.is_some())).try_collect::<Vec<_>>().await?;
        assert_eq!(left, [], "both networks leave while the failed peering is still listed");
        Ok(())
    })
}
