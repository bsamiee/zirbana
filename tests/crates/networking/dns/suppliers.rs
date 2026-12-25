#![cfg(target_os = "linux")]

use core::cell::Cell;
use std::sync::Arc;

use itertools::Itertools;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, Lookup, ProviderError, Refusal, Supplier, azure, cloudflare, digitalocean, google};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, converges, google_key, online, orders_once};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zone, ZoneProvider};
use zirbana_dns::{DnsError, Publication, ZoneClient};

// --- [FIXTURES] ------------------------------------------------------------------------

const DOMAIN: &str = "example.com";
const SHOP: Uuid = Uuid::from_u128(4);
const STRANGER: Uuid = Uuid::from_u128(5);

type Rows<'text> = &'text [(&'text str, &'text str, &'text [&'text str])];

const HELD: Rows<'_> = &[("www", "A", &["203.0.113.7", "203.0.113.8"]), ("old", "TXT", &["\"proof\""]), ("shop", "A", &["203.0.113.7"])];
const WANTED: Rows<'_> = &[("www", "A", &["203.0.113.8", "203.0.113.9"]), ("shop", "CNAME", &["www.example.com."]), ("policy", "CAA", &["0 issue \"letsencrypt.org\""])];
const FOREIGN: Rows<'_> = &[("mail", "MX", &["10 mx1.example.net.", "20 mx2.example.net."]), ("www", "TXT", &["\"theirs\""])];

fn sets(rows: Rows<'_>) -> Result<Vec<RecordSet>, DnsError> {
    rows.iter().map(|(name, kind, values)| RecordSet::parse(&format!("{name}.{DOMAIN}"), kind, Ttl::Seconds(600), values.iter().copied())).collect()
}

async fn publish(zone: &ZoneClient, owner: Uuid, [previous, desired]: [Rows<'_>; 2], resumed: bool) -> Result<(), DnsError> {
    let publication = Publication { previous: sets(previous)?, ..Publication::new(zone.zone().clone(), owner, sets(desired)?) };
    zone.publish(&publication, resumed).await.map(drop)
}

async fn orders_and_publishes_once(internet: &Internet, provider: Arc<dyn ZoneProvider>) -> Outcome {
    orders_once::<Zone, _>(internet, &*provider, async || Ok(()), |()| DOMAIN).await?;
    let opened = async || {
        let id = provider.create(DOMAIN, SHOP).await?.id;
        let zone = ZoneClient::open(Arc::clone(&provider), DOMAIN, id.as_deref()).await?;
        publish(&zone, STRANGER, [&[], FOREIGN], false).await?;
        publish(&zone, SHOP, [&[], HELD], false).await?;
        internet.written();
        let taken = publish(&zone, SHOP, [&[], FOREIGN], false).await;
        assert!(taken.is_err_and(|error| error.rejected()) && internet.written() == 0, "records of another owner are not taken");
        Ok((zone, Cell::new(false)))
    };
    let rows = async |(zone, _): &(ZoneClient, Cell<bool>)| {
        let rows = zone.records(None).await?.into_iter().filter(|row| row.failure.is_none());
        Ok(rows.map(|row| (row.observed.key.to_string(), row.observed.value, row.owner)).sorted().collect_vec())
    };
    for wanted in [WANTED, &[]] {
        converges(internet, opened, async |(zone, is_sent)| Ok(publish(zone, SHOP, [HELD, wanted], is_sent.replace(true)).await?), rows).await?;
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn digitalocean_orders_and_publishes_once() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| objects.stock("domains", "domains/example.org", &json!({ "name": "example.org" })));
    online(shelf, async |internet| orders_and_publishes_once(internet, Arc::new(digitalocean::Team::new(digitalocean::Client::connect("token")?, None))).await)
}

#[test]
fn cloudflare_orders_and_publishes_once() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| objects.stock("zones", "zones/other", &json!({ "id": "other", "name": "example.org" })));
    online(shelf, async |internet| {
        let account = cloudflare::Account { client: cloudflare::Client::connect("token")?, id: None };
        orders_and_publishes_once(internet, Arc::new(account)).await
    })
}

#[test]
fn a_cloudflare_zone_is_read_in_the_selected_account_alone() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| objects.stock("zones", "zones/held", &json!({ "id": "held", "account": { "id": "ours" } })));
    online(shelf, async |_| {
        let client = cloudflare::Client::connect("token")?;
        let read = async |id: Option<&str>| {
            let zones: &dyn Supplier<Zone> = &cloudflare::Account { client: client.clone(), id: id.map(str::to_owned) };
            zones.read(Lookup::Id("held")).await.map(|found| found.is_some())
        };
        assert_eq!((read(None).await?, read(Some("ours")).await?), (true, true));
        assert!(read(Some("theirs")).await.is_err_and(|error: ProviderError| matches!(error.refusal(), Some(Refusal::Invalid(_)))), "a zone of another account counts as ours");
        Ok(())
    })
}

#[test]
fn azure_orders_and_publishes_once() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        let place = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/dnszones/example.org";
        objects.stock("dnsZones", place, &json!({ "id": format!("/{place}"), "name": "example.org", "location": "global" }));
    });
    online(shelf, async |internet| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location::default() };
        orders_and_publishes_once(internet, Arc::new(subscription)).await
    })
}

#[test]
fn google_orders_and_publishes_once() -> Outcome {
    let shelf = Shelf::google(|objects| objects.stock("managedZones", "dns/v1/projects/shop/managedZones/other", &json!({ "name": "other", "id": "7000", "dnsName": "example.org." })));
    online(shelf, async |internet| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        orders_and_publishes_once(internet, Arc::new(google::Project { client, id: "shop".to_owned(), location: Location::default() })).await
    })
}
