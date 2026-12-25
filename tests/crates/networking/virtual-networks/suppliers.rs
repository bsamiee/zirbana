#![cfg(target_os = "linux")]

use core::error::Error;
use core::mem::discriminant;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::TryStreamExt;
use ipnet::IpNet;
use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, Observation, Supplier, azure, digitalocean, google};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, bought, converges, google_key, keeps_the_contract, online};
use zirbana_virtual_networks::resources::{Connection, IngressRule, NatGateway, Network, Peering, Protocol, Segment, Subnet, TimeoutSeconds, Translation};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Source, SubnetSpec};
use zirbana_virtual_networks::{Networks, Topology};

// --- [FIXTURES] ------------------------------------------------------------------------

const SETTLES: Duration = Duration::from_mins(5);

fn spec(range: &str) -> Outcome<NetworkSpec> {
    Ok(NetworkSpec { owner: Uuid::new_v4(), source: Source::Create, prefixes: BTreeSet::from([range.parse()?]), subnets: BTreeMap::new(), peers: BTreeSet::new(), ingress: None })
}

async fn network(networks: &dyn Networks, range: &str) -> Outcome<Observation<Network>> { bought::<Network>(networks, &spec(range)?, Uuid::new_v4()).await }

async fn keep_the_contract(internet: &Internet, networks: &dyn Networks) -> Outcome {
    let prefix = "10.20.1.0/24".parse::<IpNet>()?;
    keeps_the_contract::<Network, _>(internet, networks, async || spec("10.20.0.0/16"), |spec| spec).await?;
    keeps_the_contract::<Subnet, _>(internet, networks, async || network(networks, "10.20.0.0/16").await, |held| Segment { network: &held.identity.id, prefix, location: None }).await?;
    let ends = async || Ok((network(networks, "10.20.0.0/16").await?, network(networks, "10.30.0.0/16").await?));
    keeps_the_contract::<Peering, _>(internet, networks, ends, |(near, far)| Connection { network: &near.identity.id, remote: &far.identity.id, peer: &far.observed, accepts: false }).await
}

async fn converge(internet: &Internet, networks: Arc<dyn Networks>) -> Outcome {
    let rule = |port: u16, source: &str| Ok::<_, Box<dyn Error>>(IngressRule { protocol: Protocol::Tcp, ports: port.into(), source: source.parse()? });
    let nat = networks.nat_gateways().map(|_| NatSpec { size: NonZero::new(1), ..NatSpec::default() });
    let place = |range: &str, outward: Option<NatSpec>, ingress| {
        Ok::<_, Box<dyn Error>>(NetworkSpec { subnets: BTreeMap::from([(range.replace("0.0/16", "1.0/24").parse()?, SubnetSpec { nat: outward, ..SubnetSpec::default() })]), ingress, ..spec(range)? })
    };
    let shop = NetworkSpec { peers: BTreeSet::from(["warehouse".to_owned()]), ..place("10.20.0.0/16", nat, Some(BTreeSet::from([rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.7/32")?])))? };
    let specs = [("shop", shop), ("warehouse", place("10.30.0.0/16", None, None)?)];
    let declared = Topology::new(specs.clone().map(|(name, spec)| (name.to_owned(), Arc::clone(&networks), spec)), BTreeMap::new())?;
    let nothing = Topology::new([], BTreeMap::new())?;
    let held = async || {
        Ok(networks.discover().map_ok(|found| found.map(|observed| format!("{:?}", discriminant(&observed)))).map_ok(|found| found.observed).try_collect::<Vec<_>>().await?.into_iter().counts())
    };
    let settle = async |wanted: &Topology, previous| wanted.reconcile(previous, Uuid::new_v4(), SETTLES).await;
    let left = async |(): &()| {
        let observed = declared.observe(declared.keys()).await?;
        let changes = ["shop", "warehouse"].map(|network| declared.changes(network, &observed).map_err(|error| error.to_string()));
        Ok((changes, held().await?))
    };
    converges(internet, async || Ok(()), async |()| Ok(settle(&declared, None).await.map(drop)?), left).await?;
    let built = async || Ok(settle(&declared, None).await.map(drop)?);
    let wide = NetworkSpec { ingress: Some(BTreeSet::from([rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.0/24")?])), ..specs[0].1.clone() };
    let wide = Topology::new([("shop".to_owned(), Arc::clone(&networks), wide), ("warehouse".to_owned(), Arc::clone(&networks), specs[1].1.clone())], BTreeMap::new())?;
    let widened = async || Ok(settle(&wide, None).await.map(drop)?);
    converges(internet, widened, async |()| Ok(settle(&declared, Some(&wide)).await.map(drop)?), left).await?;
    let unguarded = Topology::new(specs.map(|(name, spec)| (name.to_owned(), Arc::clone(&networks), NetworkSpec { ingress: None, ..spec })), BTreeMap::new())?;
    let closed = async |(): &()| {
        let open = networks.discover().try_collect::<Vec<_>>().await?.into_iter().filter_map(|found| found.observed.try_as_firewall()).flat_map(|firewall| firewall.ingress).collect::<Vec<_>>();
        assert_eq!(open, [], "ports nobody declares any more stay open");
        held().await
    };
    converges(internet, built, async |()| Ok(settle(&unguarded, Some(&declared)).await.map(drop)?), closed).await?;
    converges(internet, built, async |()| Ok(settle(&nothing, Some(&declared)).await.map(drop)?), async |()| held().await).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn digitalocean_keeps_the_contract() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["vpcs", "subnets", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
        ["vpcs", "vpc_peerings", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.stock(kind, &format!("{kind}/other"), &json!({ "id": "other" })));
    });
    online(shelf, async |internet| {
        let team = &digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        keep_the_contract(internet, team).await?;
        converge(internet, Arc::new(team.clone())).await?;
        let prefix = "10.20.1.0/24".parse::<IpNet>()?;
        let place = async || {
            let network = network(team, "10.20.0.0/16").await?;
            let subnet = bought::<Subnet>(team, Segment { network: &network.identity.id, prefix, location: None }, Uuid::new_v4()).await?;
            Ok((network, subnet))
        };
        let gateways: &dyn Supplier<NatGateway> = team;
        keeps_the_contract(internet, gateways, place, |(network, subnet)| Translation {
            network: &network.identity.id,
            subnet: &subnet.identity.id,
            size: NonZero::new(1),
            addresses: const { &BTreeSet::new() },
            timeouts: TimeoutSeconds { tcp: None, udp: None, icmp: None },
        })
        .await
    })
}

#[test]
fn azure_keeps_the_contract() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        let place = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/virtualnetworks/other";
        objects.stock("virtualNetworks", place, &json!({ "id": format!("/{place}"), "name": "other", "location": "westus", "etag": "1", "properties": { "resourceGuid": "other" } }));
    });
    online(shelf, async |internet| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        keep_the_contract(internet, &subscription).await?;
        converge(internet, Arc::new(subscription)).await
    })
}

#[test]
fn google_keeps_the_contract() -> Outcome {
    let shelf = Shelf::google(|objects| {
        objects.stock(
            "networks",
            "compute/v1/projects/shop/global/networks/other",
            &json!({ "name": "other", "id": "7000", "selfLink": "https://www.googleapis.com/compute/v1/projects/shop/global/networks/other" }),
        )
    });
    online(shelf, async |internet| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        let project = google::Project { client, id: "shop".to_owned(), location: Location { region: Some("europe-west1".to_owned()), zone: None } };
        keep_the_contract(internet, &project).await?;
        converge(internet, Arc::new(project)).await
    })
}
