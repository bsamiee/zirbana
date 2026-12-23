use core::error::Error;

use ipnet::IpNet;
use uuid::Uuid;
use zirbana_virtual_networks::networks::{Network, NetworkSpec, Networks, SubnetSpec, aws};
use zirbana_virtual_networks::peerings::{PeeringState, Peerings};
use zirbana_virtual_networks::routes::{NextHop, RouteChange, Routes};

use crate::cloud::{Cloud, ready};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn network(networks: &Networks, owner: &str, range: &str, subnet: &str) -> Result<(Network, Network), Box<dyn Error>> {
    let spec = NetworkSpec { prefixes: vec![range.parse()?], subnets: vec![subnet.parse()?] };
    let parent = ready(networks.create(&spec, owner, Uuid::new_v4()).await?)?;
    let child = ready(networks.create_subnet(&SubnetSpec { parent: &parent, prefix: subnet.parse()?, location: Some("us-west-2a") }, &format!("{owner}-1"), Uuid::new_v4()).await?)?;
    Ok((parent, child))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn peered_networks_route_to_each_other_until_the_route_and_the_peering_are_removed() -> Result<(), Box<dyn Error>> {
    let (_cloud, config) = Cloud::start().await?;
    let networks = Networks::from(aws::Networks::new(config));
    let (left, subnet) = network(&networks, "shop", "10.20.0.0/16", "10.20.1.0/24").await?;
    let (right, _) = network(&networks, "warehouse", "10.30.0.0/16", "10.30.1.0/24").await?;

    let peerings = Peerings::between((&networks, &left), (&networks, &right))?;
    assert_eq!(peerings.read().await?, None);
    ready(peerings.create(Uuid::new_v4()).await?)?;
    let peering = ready(peerings.create(Uuid::new_v4()).await?)?;
    assert_eq!((peering.state, peerings.read().await?.as_ref()), (PeeringState::Active, Some(&peering)), "the second request accepts what the first asked for");
    let mirrored = Peerings::between((&networks, &right), (&networks, &left))?.read().await?;
    assert_eq!(mirrored.map(|found| found.identities), Some(peering.identities.clone()), "both networks name one peering");

    let routes = Routes::of(&networks, &left, &subnet, "shop-1");
    let destination: IpNet = "10.30.0.0/16".parse()?;
    let table = ready(routes.create_table(Uuid::new_v4()).await?)?;
    let hop = NextHop::Peering(peering.identities.first().ok_or("the peering has no identity")?.clone());
    let route = ready(routes.update(Some(&table), RouteChange { destination, next_hop: Some(&hop), previous: None }, Uuid::new_v4()).await?)?.ok_or("the route is missing")?;
    assert_eq!((route.next_hop.as_ref(), route.managed), (Some(&hop), true));
    let attachment = ready(routes.attach(Some(&table), &[], Uuid::new_v4()).await?)?;
    assert_eq!(routes.read().await?.attached, Some(attachment.clone()));
    let stale = RouteChange { destination, next_hop: None, previous: None };
    assert!(routes.update(Some(&table), stale, Uuid::new_v4()).await.is_err_and(|error| error.rejected()), "a route changed since it was read stays");

    ready(routes.update(Some(&table), RouteChange { destination, next_hop: None, previous: Some(&route) }, Uuid::new_v4()).await?)?;
    routes.detach_table(&attachment, Uuid::new_v4()).await?;
    routes.delete_table(&table, Uuid::new_v4()).await?;
    let left_over = routes.read().await?;
    assert_eq!((left_over.managed, left_over.attached), (None, None));
    peerings.delete(&peering, Uuid::new_v4()).await?;
    assert_eq!(peerings.read().await?, None);
    Ok(())
}
