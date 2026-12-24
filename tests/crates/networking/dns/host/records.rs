use core::error::Error;
use std::sync::Arc;

use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::{Location, Progress};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, ZoneClient, ZoneProvider};
use zirbana_docker_tests::cloud;

// --- [FIXTURES] ------------------------------------------------------------------------

const DOMAIN: &str = "example.com";
const OWNER: Uuid = Uuid::from_u128(4);
const TTL: Ttl = Ttl::Seconds(300);

async fn started() -> Result<Arc<dyn ZoneProvider>, Box<dyn Error>> {
    let config = connect(Credential::Key { id: "testing", secret: "testing", session_token: None }, Some("us-east-1")).await;
    Ok(Arc::new(Account::new(&config.into_builder().endpoint_url(cloud()?).build(), Location { region: Some("us-east-1".to_owned()), zone: None })))
}

fn sets(rows: &[(&str, &str, &[&str])]) -> Result<Vec<RecordSet>, DnsError> {
    rows.iter().map(|(name, kind, values)| RecordSet::parse(&format!("{name}.{DOMAIN}"), kind, TTL, values.iter().copied())).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_zone_is_made_once_for_its_request() -> Result<(), Box<dyn Error>> {
    let zones = started().await?;
    let request = Uuid::new_v4();
    assert!(ZoneClient::open(Arc::clone(&zones), DOMAIN, None).await.is_err_and(|error| error.rejected()), "no zone serves the domain yet");
    let created = zones.create(DOMAIN, request).await?;
    let repeated = zones.create(DOMAIN, request).await?;
    assert_eq!((repeated.id, repeated.operation), (created.id, None), "a repeated request finds the zone it made");
    assert!(zones.create(DOMAIN, Uuid::new_v4()).await.is_err_and(|error| error.rejected()), "another request makes no second zone");
    Ok(())
}

#[tokio::test]
async fn records_of_every_kind_read_back_as_written_and_leave_those_of_others() -> Result<(), Box<dyn Error>> {
    let zones = started().await?;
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
    let changes = zone.apply(&zone.plan(OWNER, &[], &first, false).await?).await?;
    for change in &changes {
        assert_ne!(zones.status(change).await?, Progress::Expired);
    }
    assert!(zone.plan(OWNER, &first, &first, false).await?.changes().is_empty(), "what was written reads back as itself");
    assert!(zone.plan(Uuid::new_v4(), &[], &first, false).await.is_err_and(|error| error.rejected()), "records nobody recorded belong to someone else");

    let second = sets(&[("www", "A", &["203.0.113.9"]), ("shop", "A", &["203.0.113.9"])])?;
    let (moved, late) = (zone.plan(OWNER, &first, &second, false).await?, zone.plan(OWNER, &first, &[], false).await?);
    zone.apply(&moved).await?;
    assert!(matches!(zone.apply(&late).await, Err(DnsError::Stale(_))), "a plan made before the last change is refused");
    assert_eq!(zone.plan(OWNER, &second, &second, false).await?.changes(), []);
    zone.apply(&zone.plan(OWNER, &second, &[], false).await?).await?;
    assert!(zone.plan(OWNER, &[], &first, false).await.is_ok_and(|plan| plan.changes().len() == first.len()), "nothing is left at the names");
    Ok(())
}

#[tokio::test]
async fn a_challenge_keeps_the_proofs_of_other_orders_at_its_name() -> Result<(), Box<dyn Error>> {
    let zones = started().await?;
    zones.create(DOMAIN, Uuid::new_v4()).await?;
    let zone = ZoneClient::open(Arc::clone(&zones), DOMAIN, None).await?;
    let [first, second, both] =
        [&["\"first\""][..], &["\"second\""], &["\"first\"", "\"second\""]].map(|values| RecordSet::parse(&format!("_acme-challenge.{DOMAIN}"), "TXT", TTL, values.iter().copied()));
    let (first, second, both) = (first?, second?, both?);
    let serves = async |set: &RecordSet| zone.plan(OWNER, core::slice::from_ref(set), core::slice::from_ref(set), false).await.map(|plan| plan.changes().is_empty());
    zone.apply(&zone.present_challenge(OWNER, &first, false).await?).await?;
    zone.apply(&zone.present_challenge(OWNER, &second, false).await?).await?;
    assert!(serves(&both).await?, "the second order keeps the proof of the first");
    zone.apply(&zone.clean_up_challenge(OWNER, &first).await?).await?;
    assert!(serves(&second).await?, "the finished order takes its own proof alone");
    zone.apply(&zone.clean_up_challenge(OWNER, &second).await?).await?;
    assert_eq!(zone.clean_up_challenge(OWNER, &second).await?.changes(), []);
    Ok(())
}
