use core::cell::Cell;
use std::sync::Arc;

use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{Location, Progress};
use zirbana_accounts_tests::{Moto, Outcome, converges, online, orders_once};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::Zone;
use zirbana_dns::{DnsError, Publication, ZoneClient, ZoneProvider};
use zirbana_docker_tests::cloud;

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

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn route53_orders_once_and_replaces_records_of_every_kind_as_planned() -> Outcome {
    online(Moto::enveloped(cloud()?), async |internet| {
        let zones = connected(&internet.address).await;
        orders_once::<Zone, _>(internet, &*zones, async || Ok(()), |()| DOMAIN).await?;
        let parts = format!("\"{}\" \"{}\"", "k".repeat(255), "k".repeat(45));
        let held = sets(&[
            ("www", "A", &["203.0.113.7", "203.0.113.8"]),
            ("www", "AAAA", &["2001:db8::7"]),
            ("shop", "CNAME", &["www.example.com."]),
            ("mail", "MX", &["10 mx1.example.net.", "20 mx2.example.net."]),
            ("_sip._tcp", "SRV", &["10 60 5060 sip.example.net."]),
            ("policy", "CAA", &["0 issue \"letsencrypt.org\""]),
            ("key", "TXT", &[&parts, "\"say \\\"hello\\\"\""]),
        ])?;
        let wanted = sets(&[("www", "A", &["203.0.113.9"]), ("shop", "A", &["203.0.113.9"])])?;
        let stated = |zone: &ZoneClient, previous: &[RecordSet], desired: &[RecordSet]| Publication { previous: previous.to_vec(), ..Publication::new(zone.zone().clone(), OWNER, desired.to_vec()) };
        let publish = async |zone: &ZoneClient, [previous, desired]: [&[RecordSet]; 2], resumed| -> Outcome {
            let operations = zone.publish(&stated(zone, previous, desired), resumed).await?;
            for operation in &operations {
                assert_ne!(zones.status(operation).await?, Progress::Expired, "{operation} is known to the provider");
            }
            Ok(())
        };
        let opened = async || {
            let id = zones.create(DOMAIN, OWNER).await?.id;
            let zone = ZoneClient::open(Arc::clone(&zones), DOMAIN, id.as_deref()).await?;
            let late = zone.plan(&stated(&zone, &[], &wanted), false).await?;
            publish(&zone, [&[], &held], false).await?;
            assert!(matches!(zone.apply(&late).await, Err(DnsError::Stale(_))), "a plan made before the last change is refused");
            Ok((zone, Cell::new(false)))
        };
        let rows = async |(zone, _): &(ZoneClient, Cell<bool>)| Ok(zone.records(None).await?.into_iter().map(|row| (row.observed.key.to_string(), row.observed.value)).collect::<Vec<_>>());
        converges(internet, opened, async |(zone, is_sent)| publish(zone, [&held, &wanted], is_sent.replace(true)).await, rows).await
    })
}
