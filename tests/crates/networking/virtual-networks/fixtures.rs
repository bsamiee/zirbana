use core::mem::{Discriminant, discriminant};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use futures::TryStreamExt;
use ipnet::IpNet;
use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, Provider, ProviderError, Scope};
use zirbana_accounts_tests::{Outcome, Shelf, Suppliers, accounts};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IngressRule, Protocol, Resource};
use zirbana_virtual_networks::topology::{NatSpec, NetworkSpec, Part, ResourceKey, SubnetSpec, Topology};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const WITHIN: Duration = Duration::from_mins(5);

// --- [SUPPLIERS]

pub(crate) fn azure() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(accounts::azure(Some("shop"), Some("westus"))?)) }

pub(crate) fn digitalocean() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(accounts::digitalocean(Some("fra1"))?)) }

pub(crate) fn google() -> Outcome<Arc<dyn Networks>> { Ok(Arc::new(accounts::google("prod", Location { region: Some("europe-west1".to_owned()), zone: None })?)) }

pub(crate) fn suppliers() -> Suppliers<3> {
    let azure = Shelf::azure(|objects| {
        let place = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/virtualnetworks/other";
        objects.stock("virtualNetworks", place, &json!({ "id": format!("/{place}"), "name": "other", "location": "westus", "etag": "1", "properties": { "resourceGuid": "other" } }));
    });
    let digitalocean = Shelf::digitalocean(|objects| {
        ["vpcs", "vpc_peerings", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.stock(kind, &format!("{kind}/other"), &json!({ "id": "other", "region": "fra1" })));
    });
    let google = Shelf::google(|objects| {
        objects.stock("networks", "compute/v1/projects/prod/global/networks/other", &json!({ "name": "other", "id": "7000" }));
        objects.stock("addresses", "compute/v1/projects/prod/regions/europe-west1/addresses/outward", &json!({ "name": "outward", "id": "7001", "address": "203.0.113.9" }));
    });
    Suppliers([("azure.com", Box::new(azure)), ("digitalocean.com", Box::new(digitalocean)), ("googleapis.com", Box::new(google))])
}

// --- [DECLARATIONS]

pub(crate) fn rule(port: u16, source: &str) -> Outcome<IngressRule> { Ok(IngressRule { protocol: Protocol::Tcp(port.into()), source: source.parse()? }) }

pub(crate) fn outward(networks: &dyn Networks) -> NatSpec { NatSpec { size: (Scope::provider(networks) == Provider::Digitalocean).then_some(NonZero::<u64>::MIN), ..NatSpec::default() } }

pub(crate) fn spec(range: &str, subnets: &[&str]) -> Outcome<NetworkSpec> {
    let subnets = subnets.iter().map(|range| Ok((range.parse::<IpNet>()?, SubnetSpec::default()))).collect::<Result<BTreeMap<_, _>, ipnet::AddrParseError>>()?;
    Ok(NetworkSpec { owner: Uuid::new_v4(), prefixes: BTreeSet::from([range.parse()?]), subnets, .. })
}

pub(crate) fn with_subnet(network: &NetworkSpec, range: &str, subnet: SubnetSpec) -> Outcome<NetworkSpec> {
    let mut network = network.clone();
    network.subnets.insert(range.parse()?, subnet);
    Ok(network)
}

pub(crate) fn opening(network: &NetworkSpec, rules: &[IngressRule]) -> NetworkSpec { NetworkSpec { ingress: Some(rules.iter().copied().collect()), ..network.clone() } }

pub(crate) fn trading(networks: &dyn Networks) -> Outcome<[(&'static str, NetworkSpec); 2]> {
    let ingress = Some(BTreeSet::from([rule(443, "0.0.0.0/0")?, rule(22, "203.0.113.7/32")?]));
    let shop = NetworkSpec { peers: BTreeSet::from(["warehouse".to_owned()]), ingress, ..spec("10.20.0.0/16", &[])? };
    let shop = with_subnet(&shop, "10.20.1.0/24", SubnetSpec { nat: Some(outward(networks)), ..SubnetSpec::default() })?;
    Ok([("shop", shop), ("warehouse", spec("10.30.0.0/16", &["10.30.1.0/24"])?)])
}

pub(crate) fn topology<'name>(networks: &Arc<dyn Networks>, specs: impl IntoIterator<Item = (&'name str, NetworkSpec)>) -> Result<Topology, ProviderError> {
    Topology::new(specs.into_iter().map(|(name, spec)| (name.to_owned(), Arc::clone(networks), spec)), BTreeMap::new())
}

pub(crate) fn key(part: Part) -> ResourceKey { ResourceKey { part, network: "shop".to_owned() } }

// --- [OBSERVATIONS]

pub(crate) async fn held(networks: &dyn Networks) -> Outcome<HashMap<Discriminant<Resource>, usize>> {
    Ok(networks.discover().map_ok(|found| discriminant(&found.observed)).try_collect::<Vec<_>>().await?.into_iter().counts())
}

pub(crate) async fn settled(declared: &Topology, networks: &dyn Networks) -> Outcome<HashMap<Discriminant<Resource>, usize>> {
    let observed = declared.observe(declared.keys()).await?;
    for network in ["shop", "warehouse"] {
        assert_eq!(declared.changes(network, &observed)?, [], "a settled {network} needs no change");
    }
    held(networks).await
}
