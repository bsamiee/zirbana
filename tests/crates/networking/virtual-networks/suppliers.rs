#![cfg(target_os = "linux")]

use core::error::Error;
use core::mem::discriminant;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use ipnet::IpNet;
use itertools::Itertools;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Location, Observation, Provider, Scope, Supplier, azure, digitalocean, google};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, Shelf, bought, converges, google_key, keeps_the_contract, online, reply, swept};
use zirbana_faults::{Fault, Line};
use zirbana_virtual_networks::networks::Reach;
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
    let rule = |port: u16, source: &str| Ok::<_, Box<dyn Error>>(IngressRule { protocol: Protocol::Tcp(port.into()), source: source.parse()? });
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
    let settle = async |wanted: &Topology, previous| wanted.reconcile(previous, SETTLES).await;
    let left = async |(): &()| {
        let observed = declared.observe(declared.keys()).await?;
        let changes = ["shop", "warehouse"].map(|network| declared.changes(network, &observed).map_err(|error| error.to_string()));
        Ok((changes, held().await?))
    };
    converges(internet, async || Ok(()), async |()| Ok(settle(&declared, None).await.map(drop)?), left).await?;
    let built = async || Ok(settle(&declared, None).await.map(drop)?);
    let bare = Topology::new(specs.clone().map(|(name, spec)| (name.to_owned(), Arc::clone(&networks), NetworkSpec { ingress: None, ..spec })), BTreeMap::new())?;
    let ssh = rule(22, "203.0.113.7/32")?;
    let stays_reachable = async |line: &Arc<Line>| {
        internet.reset().await?;
        settle(&bare, None).await?;
        let cut = internet.losing_writes(line, Loss::Closed, settle(&declared, Some(&bare))).await;
        let owned = networks.discover().try_collect::<Vec<_>>().await?.into_iter().filter(|found| found.owner.is_some()).filter_map(|found| found.observed.try_as_firewall());
        let closed = owned.filter(|firewall| firewall.subnets.as_ref().is_none_or(|behind| !behind.is_empty()) && !firewall.admits(&ssh)).collect::<Vec<_>>();
        assert_eq!(closed, [], "{line}: a firewall stands in front of machines before it admits their operators, after {:?}", cut.err());
        Ok(())
    };
    if Scope::provider(&*networks) != Provider::Google {
        swept(Fault::Unanswered, stays_reachable).await?;
    }
    settle(&declared, Some(&bare)).await?;
    let observed = declared.observe(declared.keys()).await?;
    let inside = ["10.20.0.0/16", "10.30.0.0/16"].map(|range| range.parse().map(|source| IngressRule { protocol: Protocol::Any, source }));
    let firewall = observed.values().find_map(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?;
    for (traffic, reach) in inside.into_iter().zip([Reach::Network, Reach::Peers]) {
        assert!(networks.admits() >= reach || firewall.admits(&traffic?), "machines of a network and of its peers reach each other: {firewall:?}");
    }
    let wide = NetworkSpec { ingress: Some(BTreeSet::from([rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.0/24")?])), ..specs[0].1.clone() };
    let wide = Topology::new([("shop".to_owned(), Arc::clone(&networks), wide), ("warehouse".to_owned(), Arc::clone(&networks), specs[1].1.clone())], BTreeMap::new())?;
    let widened = async || Ok(settle(&wide, None).await.map(drop)?);
    converges(internet, widened, async |()| Ok(settle(&declared, Some(&wide)).await.map(drop)?), left).await?;
    let closed = async |(): &()| {
        let firewalls = networks.discover().try_collect::<Vec<_>>().await?.into_iter().filter_map(|found| found.observed.try_as_firewall());
        let open = firewalls.flat_map(|found| found.ingress).filter(|admitted| admitted.protocol != Protocol::Any).collect::<Vec<_>>();
        assert_eq!(open, [], "ports nobody declares any more stay open");
        held().await
    };
    converges(internet, built, async |()| Ok(settle(&bare, Some(&declared)).await.map(drop)?), closed).await?;
    internet.written();
    settle(&bare, Some(&bare)).await?;
    assert_eq!(internet.written(), 0, "a firewall nobody declares any more is left alone");
    let renamed = specs.clone().map(|(name, spec)| (format!("old {name}"), Arc::clone(&networks), NetworkSpec { peers: spec.peers.iter().map(|peer| format!("old {peer}")).collect(), ..spec }));
    let renamed = Topology::new(renamed, BTreeMap::new())?;
    settle(&renamed, None).await?;
    internet.written();
    settle(&declared, Some(&renamed)).await?;
    assert_eq!(internet.written(), 0, "a network keeps its owner under another name, and nothing of it is written or removed");
    converges(internet, built, async |()| Ok(settle(&nothing, Some(&declared)).await.map(drop)?), async |()| held().await).await
}

#[derive(Debug)]
struct Busy {
    shelf: Shelf,
    call: (Method, &'static str),
    answer: (StatusCode, &'static str),
    is_met: AtomicBool,
}

#[async_trait]
impl Cloud for Busy {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (method, place) = &self.call;
        if request.method() == method && request.uri().path().contains(place) && !self.is_met.swap(true, Ordering::Relaxed) {
            reply(self.answer.0, self.answer.1)
        } else {
            self.shelf.answer(request).await
        }
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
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
fn every_droplet_stands_behind_the_firewall_and_a_rule_for_one_opens_nothing_for_all() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["vpcs", "subnets"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
        for (id, size) in [(8, "s-1vcpu-1gb"), (9, "gpu-h100x1-80gb")] {
            objects.stock("droplets", &format!("droplets/{id}"), &json!({ "id": id, "vpc_uuid": "1", "size_slug": size, "tags": [] }));
        }
        let by_hand = json!({ "id": "by-hand", "name": "by-hand", "droplet_ids": [8], "inbound_rules": [{ "protocol": "tcp", "ports": "5432", "sources": { "addresses": ["0.0.0.0/0"] } }] });
        objects.stock("firewalls", "firewalls/by-hand", &by_hand);
    });
    online(shelf, async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()));
        let rule = IngressRule { protocol: Protocol::Tcp(22.into()), source: "203.0.113.7/32".parse()? };
        let shop = NetworkSpec { subnets: BTreeMap::from([("10.20.0.0/16".parse()?, SubnetSpec::default())]), ingress: Some(BTreeSet::from([rule])), ..spec("10.20.0.0/16")? };
        let declared = Topology::new([("shop".to_owned(), Arc::new(team.clone()) as Arc<dyn Networks>, shop)], BTreeMap::new())?;
        let observed = declared.reconcile(None, SETTLES).await?;
        let firewall = observed.values().find_map(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?;
        assert_eq!((&firewall.unmanaged, firewall.undecoded.len()), (&BTreeSet::new(), 1), "a rule for one Droplet is no rule of the network: {firewall:?}");
        for (query, kind) in [([].as_slice(), "a Droplet"), ([("type", "gpus")].as_slice(), "a GPU Droplet")] {
            let droplets = team.client.list::<Value>(["droplets"], query.iter().copied()).await?;
            let tagged = droplets.iter().filter(|droplet| droplet["tags"].as_array().is_some_and(|tags| tags.contains(&json!("vpc:1")))).count();
            assert_eq!((droplets.len(), tagged), (1, 1), "{kind} of the network stands behind its firewall");
        }
        Ok(())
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

#[test]
fn a_network_waits_for_the_work_a_provider_still_does_on_it() -> Outcome {
    let settles = async |networks: Arc<dyn Networks>| {
        let place = |range: &str, peers: &[&str]| Ok::<_, Box<dyn Error>>((Arc::clone(&networks), NetworkSpec { peers: peers.iter().map(|peer| (*peer).to_owned()).collect(), ..spec(range)? }));
        let specs = [("shop", place("10.20.0.0/16", &["warehouse"])?), ("warehouse", place("10.30.0.0/16", &[])?)];
        let declared = Topology::new(specs.map(|(name, (networks, spec))| (name.to_owned(), networks, spec)), BTreeMap::new())?;
        declared.reconcile(None, SETTLES).await?;
        Topology::new([], BTreeMap::new())?.reconcile(Some(&declared), SETTLES).await?;
        Ok(())
    };
    let in_progress = r#"{"error":{"code":400,"message":"There is a peering operation in progress on the local or peer network. Try again later."}}"#;
    let google = Busy { shelf: Shelf::google(|_| ()), call: (Method::POST, "addPeering"), answer: (StatusCode::BAD_REQUEST, in_progress), is_met: AtomicBool::new(false) };
    online(google, async |_| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        settles(Arc::new(google::Project { client, id: "shop".to_owned(), location: Location { region: Some("europe-west1".to_owned()), zone: None } })).await
    })?;
    let shelf = Shelf::digitalocean(|objects| ["vpcs", "subnets"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" }))));
    let occupied = r#"{"id":"forbidden","message":"Can not delete VPC with members"}"#;
    let digitalocean = Busy { shelf, call: (Method::DELETE, "/v2/vpcs/"), answer: (StatusCode::FORBIDDEN, occupied), is_met: AtomicBool::new(false) };
    online(digitalocean, async |_| settles(Arc::new(digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned())))).await)
}
