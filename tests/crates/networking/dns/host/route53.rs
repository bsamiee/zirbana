use std::sync::Arc;

use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::{Location, Progress, aws_sdk::AccessKey};
use zirbana_accounts_tests::{Moto, Outcome, converges, online, orders_once};
use zirbana_dns::records::{RecordChange, RecordSet, Ttl};
use zirbana_dns::{DnsError, ZoneClient, ZoneProvider, zones::Zone};
use zirbana_docker_tests::Service;

// --- [FIXTURES] ------------------------------------------------------------------------

const DOMAIN: &str = "example.com";
const OWNER: Uuid = Uuid::from_u128(4);

async fn connected(address: &str) -> Arc<dyn ZoneProvider> {
    let config = connect(Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("us-east-1")).await;
    Arc::new(Account::new(&config.into_builder().endpoint_url(address).build(), Location { region: Some("us-east-1".to_owned()), zone: None }))
}

fn sets(rows: &[(&str, &str, &[&str])]) -> Result<Vec<RecordSet>, DnsError> {
    rows.iter().map(|(name, kind, values)| RecordSet::parse(&format!("{name}.{DOMAIN}"), kind, Ttl::Seconds(300), values.iter().copied())).collect()
}

async fn held(zone: &ZoneClient) -> Result<Vec<RecordSet>, DnsError> { zone.contents().await?.iter().map(|row| row.observed.set().cloned()).collect() }

async fn replace(zone: &ZoneClient, desired: &[RecordSet]) -> Outcome {
    let (provider, rows) = (zone.managed()?, zone.contents().await?);
    let current = rows.iter().map(|row| row.observed.set()).collect::<Result<Vec<_>, _>>()?;
    let removed = current.iter().filter(|set| !desired.contains(set)).map(|set| RecordChange { key: set.key().clone(), previous: vec![(*set).clone()], desired: None });
    let added = desired.iter().filter(|set| !current.contains(set)).map(|set| RecordChange { key: set.key().clone(), previous: Vec::new(), desired: Some(set.clone()) });
    let changes = removed.chain(added).collect_vec();
    let replaced = rows.iter().filter(|row| changes.iter().any(|change| change.key == row.observed.key)).cloned().collect_vec();
    for operation in provider.change(zone.zone(), &changes, &replaced, Some(OWNER)).await? {
        assert_ne!(provider.status(&operation).await?, Progress::Expired, "{operation} is known to the provider");
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn route53_orders_once_and_replaces_records_of_every_kind() -> Outcome {
    online(Moto::enveloped(Service::moto()?.url()), async |internet| {
        let zones = connected(&internet.address).await;
        orders_once::<Zone, _>(internet, &*zones, async || Ok(()), |()| DOMAIN).await?;
        let parts = format!("\"{}\" \"{}\"", "k".repeat(255), "k".repeat(45));
        let former = sets(&[
            ("www", "A", &["203.0.113.7", "203.0.113.8"]),
            ("www", "AAAA", &["2001:db8::7"]),
            ("shop", "CNAME", &["www.example.com."]),
            ("mail", "MX", &["10 mx1.example.net.", "20 mx2.example.net."]),
            ("_sip._tcp", "SRV", &["10 60 5060 sip.example.net."]),
            ("policy", "CAA", &["0 issue \"letsencrypt.org\""]),
            ("key", "TXT", &[&parts, "\"say \\\"hello\\\"\""]),
        ])?;
        let desired = sets(&[("www", "A", &["203.0.113.9"]), ("shop", "A", &["203.0.113.9"])])?;
        let stage = async || {
            let id = zones.create(DOMAIN, OWNER).await?.id;
            let zone = ZoneClient::open(Arc::clone(&zones), DOMAIN, id.as_deref()).await?;
            replace(&zone, &former).await?;
            assert_eq!(held(&zone).await?.iter().sorted().collect_vec(), former.iter().sorted().collect_vec());
            Ok(zone)
        };
        converges(internet, stage, async |zone| replace(zone, &desired).await, async |zone| Ok(held(zone).await?)).await
    })
}
