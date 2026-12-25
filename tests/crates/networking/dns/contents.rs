#![cfg(target_os = "linux")]

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, azure, cloudflare, digitalocean, google};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, google_key, online, swept};
use zirbana_dns::records::RecordKey;
use zirbana_dns::zones::cloudflare::Zones;
use zirbana_dns::{DnsError, ZoneClient, ZoneProvider};

// --- [FIXTURES] ------------------------------------------------------------------------

const DOMAIN: &str = "example.com";
const FRESH: &str = "example.org";
const KNOWN: usize = 200;
const POINTER: &str = "cdn.example.com";
const OTHERS: [(&str, &str, &str); 4] = [(DOMAIN, "TXT", "\"theirs\""), ("team.example.com", "NS", "ns1.example.net."), ("host-7.example.com", "TXT", "\"theirs\""), (POINTER, "A", "198.51.100.4")];

fn rows() -> impl Iterator<Item = (String, &'static str, &'static str)> {
    let known = (0..KNOWN).map(|number| (format!("host-{number}.{DOMAIN}"), "A", "203.0.113.7"));
    known.chain(OTHERS.map(|(name, kind, data)| (name.to_owned(), kind, data)))
}

fn relative(name: &str) -> &str { name.strip_suffix(".example.com").unwrap_or("@") }

fn keys(rows: impl Iterator<Item = (String, &'static str, &'static str)>) -> Result<BTreeSet<RecordKey>, DnsError> { rows.map(|(name, kind, _)| format!("{name}. {kind}").parse()).collect() }

async fn names_every_other_record(internet: &Internet, provider: Arc<dyn ZoneProvider>) -> Outcome {
    let made = provider.create(FRESH, Uuid::new_v4()).await?.id;
    let fresh = ZoneClient::open(Arc::clone(&provider), FRESH, made.as_deref()).await?;
    assert_eq!(fresh.other_records(&BTreeSet::new()).await?, BTreeSet::new(), "a zone nobody wrote to holds nothing of anybody");
    let zone = ZoneClient::open(provider, DOMAIN, None).await?;
    let (known, others) = (keys(rows().take(KNOWN))?, keys(rows().skip(KNOWN))?);
    assert_eq!(zone.other_records(&known).await?, others, "{DOMAIN} beside the {KNOWN} records we know");
    for &(fault, loss) in internet.misreads() {
        let failed = async |line: &Arc<_>| {
            let answer = internet.losing(line, loss, zone.other_records(&known)).await;
            assert_eq!(answer.unwrap_or_else(|_| others.clone()), others, "{line} {loss}, and the zone answers without all it holds");
            Ok(())
        };
        swept(fault, failed).await?;
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn digitalocean_zone_names_every_other_record() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("domains", "domains/example.com", &json!({ "name": DOMAIN }));
        for (id, (name, kind, data)) in (1_000..).zip(rows()) {
            objects.stock("records", &format!("domains/example.com/records/{id}"), &json!({ "id": id, "name": relative(&name), "type": kind, "data": data }));
        }
    });
    online(shelf, async |internet| names_every_other_record(internet, Arc::new(digitalocean::Team::new(digitalocean::Client::connect("token")?, None))).await)
}

#[test]
fn cloudflare_zone_names_every_other_record() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| {
        objects.stock("zones", "zones/held", &json!({ "id": "held", "name": DOMAIN }));
        for (id, (name, kind, data)) in (1_000..).zip(rows()) {
            objects.stock("dns_records", &format!("zones/held/dns_records/{id}"), &json!({ "id": id.to_string(), "name": name, "type": kind, "content": data }));
        }
    });
    online(shelf, async |internet| {
        let zones = Zones { client: cloudflare::Client::connect("token")?, account: Some("023e105f4ecef8ad9ca31a8372d0c353".to_owned()) };
        names_every_other_record(internet, Arc::new(zones)).await
    })
}

#[test]
fn azure_zone_names_every_other_record() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        let zone = "subscriptions/prod/resourcegroups/shop/providers/microsoft.network/dnszones/example.com";
        objects.stock("dnsZones", zone, &json!({ "id": format!("/{zone}"), "name": DOMAIN, "location": "global" }));
        for (name, kind, data) in rows() {
            let records = match (&*name, kind) {
                (POINTER, _) => json!({ "TTL": 3_600, "targetResource": { "id": "/subscriptions/prod/resourceGroups/theirs/providers/Microsoft.Network/publicIPAddresses/theirs" } }),
                (_, "TXT") => json!({ "TTL": 3_600, "TXTRecords": [{ "value": [data] }] }),
                (_, "NS") => json!({ "TTL": 3_600, "NSRecords": [{ "nsdname": data }] }),
                _ => json!({ "TTL": 3_600, "ARecords": [{ "ipv4Address": data }] }),
            };
            let path = format!("{zone}/{}/{}", kind.to_ascii_lowercase(), relative(&name));
            let set = json!({ "id": format!("/{path}"), "name": relative(&name), "type": format!("Microsoft.Network/dnsZones/{kind}"), "etag": "1", "properties": records });
            objects.stock(kind, &path, &set);
        }
    });
    online(shelf, async |internet| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location::default() };
        names_every_other_record(internet, Arc::new(subscription)).await
    })
}

#[test]
fn google_zone_names_every_other_record() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let zone = "dns/v1/projects/prod/managedZones/held";
        objects.stock("managedZones", zone, &json!({ "name": "held", "id": "7000", "dnsName": "example.com." }));
        for (name, kind, data) in rows() {
            let set = match &*name {
                POINTER => json!({ "name": "cdn.example.com.", "type": kind, "ttl": 300, "routingPolicy": { "geo": { "items": [{ "location": "europe-west1", "rrdatas": [data] }] } } }),
                name => json!({ "name": format!("{name}."), "type": kind, "ttl": 300, "rrdatas": [data] }),
            };
            objects.stock("rrsets", &format!("{zone}/rrsets/{name}. {kind}"), &set);
        }
    });
    online(shelf, async |internet| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("prod")?))?;
        names_every_other_record(internet, Arc::new(google::Project { client, id: "prod".to_owned(), location: Location::default() })).await
    })
}
