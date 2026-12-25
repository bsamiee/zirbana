use core::cell::Cell;
use core::error::Error;
use std::sync::Arc;

use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{Location, Progress};
use zirbana_accounts_tests::{Moto, converges, online, orders_once};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::Zone;
use zirbana_dns::{DnsError, Publication, ZoneClient, ZoneProvider};
use zirbana_docker_tests::cloud;

// --- [FIXTURES] ------------------------------------------------------------------------

const DOMAIN: &str = "example.com";
const OWNER: Uuid = Uuid::from_u128(4);
const TTL: Ttl = Ttl::Seconds(300);

async fn connected(address: &str) -> Arc<dyn ZoneProvider> {
    let config = connect(Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None }), Some("us-east-1")).await;
    Arc::new(Account::new(&config.into_builder().endpoint_url(address).build(), Location { region: Some("us-east-1".to_owned()), zone: None }))
}

fn sets(rows: &[(&str, &str, &[&str])]) -> Result<Vec<RecordSet>, DnsError> {
    rows.iter().map(|(name, kind, values)| RecordSet::parse(&format!("{name}.{DOMAIN}"), kind, TTL, values.iter().copied())).collect()
}

fn stated(zone: &ZoneClient, owner: Uuid, previous: &[RecordSet], desired: &[RecordSet]) -> Publication {
    Publication { previous: previous.to_vec(), ..Publication::new(zone.zone().clone(), owner, desired.to_vec()) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn route53_orders_and_publishes_once() -> Result<(), Box<dyn Error>> {
    online(Moto::route53(cloud()?), async |internet| {
        let zones = connected(&internet.address).await;
        orders_once::<Zone, _>(internet, &*zones, async || Ok(()), |()| DOMAIN).await?;
        let (held, wanted) = (sets(&[("www", "A", &["203.0.113.7", "203.0.113.8"]), ("old", "TXT", &["\"proof\""])])?, sets(&[("www", "A", &["203.0.113.9"]), ("shop", "CNAME", &["www.example.com."])])?);
        let publish = async |zone: &ZoneClient, [previous, desired]: [&[RecordSet]; 2], resumed| {
            zone.publish(&stated(zone, OWNER, previous, desired), resumed).await
        };
        let opened = async || {
            let id = zones.create(DOMAIN, OWNER).await?.id;
            let zone = ZoneClient::open(Arc::clone(&zones), DOMAIN, id.as_deref()).await?;
            publish(&zone, [&[], &held], false).await?;
            Ok((zone, Cell::new(false)))
        };
        let rows = async |(zone, _): &(ZoneClient, Cell<bool>)| Ok(zone.records(None).await?.into_iter().map(|row| (row.observed.key.to_string(), row.observed.value)).collect::<Vec<_>>());
        converges(internet, opened, async |(zone, is_sent)| Ok(publish(zone, [&held, &wanted], is_sent.replace(true)).await.map(drop)?), rows).await
    })
}

#[tokio::test]
async fn records_of_every_kind_read_back_as_written_and_leave_those_of_others() -> Result<(), Box<dyn Error>> {
    let zones = connected(&cloud()?).await;
    zones.create(DOMAIN, Uuid::new_v4()).await?;
    let zone = ZoneClient::open(Arc::clone(&zones), DOMAIN, None).await?;
    let parts = format!("\"{}\" \"{}\"", "k".repeat(255), "k".repeat(45));
    let first = sets(&[
        ("www", "A", &["203.0.113.7", "203.0.113.8"]),
        ("www", "AAAA", &["2001:db8::7"]),
        ("shop", "CNAME", &["www.example.com."]),
        ("mail", "MX", &["10 mx1.example.net.", "20 mx2.example.net."]),
        ("_sip._tcp", "SRV", &["10 60 5060 sip.example.net."]),
        ("policy", "CAA", &["0 issue \"letsencrypt.org\""]),
        ("key", "TXT", &[&parts, "\"say \\\"hello\\\"\""]),
    ])?;
    let changes = zone.apply(&zone.plan(&stated(&zone, OWNER, &[], &first), false).await?).await?;
    for change in &changes {
        assert_ne!(zones.status(change).await?, Progress::Expired);
    }
    assert!(zone.plan(&stated(&zone, OWNER, &first, &first), false).await?.changes().is_empty(), "what was written reads back as itself");
    assert!(zone.plan(&stated(&zone, Uuid::new_v4(), &[], &first), false).await.is_err_and(|error| error.rejected()), "records nobody recorded belong to someone else");

    let second = sets(&[("www", "A", &["203.0.113.9"]), ("shop", "A", &["203.0.113.9"])])?;
    let (moved, late) = (zone.plan(&stated(&zone, OWNER, &first, &second), false).await?, zone.plan(&stated(&zone, OWNER, &first, &[]), false).await?);
    zone.apply(&moved).await?;
    assert!(matches!(zone.apply(&late).await, Err(DnsError::Stale(_))), "a plan made before the last change is refused");
    assert_eq!(zone.plan(&stated(&zone, OWNER, &second, &second), false).await?.changes(), []);
    zone.apply(&zone.plan(&stated(&zone, OWNER, &second, &[]), false).await?).await?;
    assert!(zone.plan(&stated(&zone, OWNER, &[], &first), false).await.is_ok_and(|plan| plan.changes().len() == first.len()), "nothing is left at the names");
    Ok(())
}

#[tokio::test]
async fn a_challenge_keeps_the_proofs_of_other_orders_at_its_name() -> Result<(), Box<dyn Error>> {
    let zones = connected(&cloud()?).await;
    zones.create(DOMAIN, Uuid::new_v4()).await?;
    let zone = ZoneClient::open(Arc::clone(&zones), DOMAIN, None).await?;
    let [first, second, both] =
        [&["\"first\""][..], &["\"second\""], &["\"first\"", "\"second\""]].map(|values| RecordSet::parse(&format!("_acme-challenge.{DOMAIN}"), "TXT", TTL, values.iter().copied()));
    let (first, second, both) = (first?, second?, both?);
    let serves = async |set: &RecordSet| zone.plan(&stated(&zone, OWNER, core::slice::from_ref(set), core::slice::from_ref(set)), false).await.map(|plan| plan.changes().is_empty());
    zone.apply(&zone.present_challenge(OWNER, &first, false).await?).await?;
    zone.apply(&zone.present_challenge(OWNER, &second, false).await?).await?;
    assert!(serves(&both).await?, "the second order keeps the proof of the first");
    zone.apply(&zone.clean_up_challenge(OWNER, &first).await?).await?;
    assert!(serves(&second).await?, "the finished order takes its own proof alone");
    zone.apply(&zone.clean_up_challenge(OWNER, &second).await?).await?;
    assert_eq!(zone.clean_up_challenge(OWNER, &second).await?.changes(), []);
    Ok(())
}
