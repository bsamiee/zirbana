#![cfg(target_os = "linux")]

use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, Lookup, ProviderError, Refusal, Supplier, azure};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, bought, online, swept};
use zirbana_virtual_networks::resources::Network;
use zirbana_virtual_networks::topology::{NetworkSpec, Source};
use zirbana_virtual_networks::{Networks, Topology};

// --- [FIXTURES] ------------------------------------------------------------------------

fn spec(range: &str) -> Outcome<NetworkSpec> {
    Ok(NetworkSpec { owner: Uuid::from_u128(4), source: Source::Create, prefixes: BTreeSet::from([range.parse()?]), subnets: BTreeMap::new(), peers: BTreeSet::new(), ingress: None })
}

fn subscription() -> Result<azure::Subscription, ProviderError> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } })
}

async fn inside(networks: &dyn Networks, network: &str) -> Result<Vec<String>, ProviderError> {
    Ok(networks.contents(network).await?.into_iter().map(|found| found.name.unwrap_or(found.identity.id)).sorted().collect())
}

async fn names_all_inside(internet: &Internet, networks: &dyn Networks, want: &[&str]) -> Outcome {
    let fresh = bought::<Network>(networks, &spec("10.40.0.0/16")?, Uuid::new_v4()).await?;
    assert_eq!(inside(networks, &fresh.identity.id).await?, [""; 0], "a network nobody used holds nothing of anybody");
    let supplier: &dyn Supplier<Network> = networks;
    let shop = supplier.read(Lookup::Id("shop")).await?.ok_or("the account lost its network")?.identity.id;
    let whole = inside(networks, &shop).await?;
    assert_eq!(whole, want, "inside {shop}");
    for &(fault, loss) in internet.misreads() {
        let failed = async |line: &Arc<_>| {
            let answer = internet.losing(line, loss, inside(networks, &shop)).await;
            assert_eq!(answer.unwrap_or_else(|_| whole.clone()), whole, "{line} {loss}, and the network answers without all it holds");
            Ok(())
        };
        swept(fault, failed).await?;
    }
    Ok(())
}

async fn refuses_another_range(internet: &Internet, networks: Arc<dyn Networks>) -> Outcome {
    let ordered = |range: &str| Ok::<_, Box<dyn Error>>(Topology::new([("shop".to_owned(), Arc::clone(&networks), spec(range)?)], BTreeMap::new())?);
    let settle = async |topology: Topology| topology.reconcile(None, Uuid::new_v4(), Duration::from_mins(5)).await;
    settle(ordered("10.20.0.0/16")?).await?;
    internet.written();
    let answer = settle(ordered("10.30.0.0/16")?).await;
    let refusal = answer.as_ref().err().and_then(ProviderError::refusal);
    assert_matches!((refusal, internet.written()), (Some(Refusal::Unsupported(_)), 0), "10.30.0.0/16 ordered by the owner of 10.20.0.0/16 answered {answer:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTENTS]

#[test]
fn azure_network_names_all_that_is_inside() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        objects.publish("virtualNetworks", &json!({ "location": "westus" }));
        for [network, remote] in [["shop", "depot"], ["depot", "shop"]] {
            let place = |name: &str| format!("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Network/virtualNetworks/{name}");
            let (subnet, peering) = (format!("{network}-apps"), format!("{network}-{remote}"));
            for (kind, id, name, properties) in [
                ("virtualNetworks", place(network), network, json!({ "resourceGuid": network })),
                ("subnets", format!("{}/subnets/{subnet}", place(network)), &*subnet, json!({ "addressPrefix": "10.20.1.0/24" })),
                ("virtualNetworkPeerings", format!("{}/virtualNetworkPeerings/{peering}", place(network)), &*peering, json!({ "remoteVirtualNetwork": { "id": place(remote) } })),
            ] {
                objects.stock(kind, &id.trim_start_matches('/').to_ascii_lowercase(), &json!({ "id": id, "name": name, "etag": "1", "properties": properties }));
            }
        }
    });
    online(shelf, async |internet| names_all_inside(internet, &subscription()?, &["shop-apps", "shop-depot"]).await)
}

// --- [RANGES]

#[test]
fn azure_refuses_another_range_to_the_owner_of_a_network() -> Outcome { online(Shelf::azure(|_| ()), async |internet| refuses_another_range(internet, Arc::new(subscription()?)).await) }
