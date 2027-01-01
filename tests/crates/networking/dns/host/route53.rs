use std::{collections::BTreeSet, sync::Arc};

use zirbana_accounts::Progress;
use zirbana_accounts_tests::{Moto, Outcome, accounts, converges, online, orders_once};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, Publication, Stage, ZoneClient, ZoneProvider, zones::Zone};
use zirbana_docker_tests::Service;

use crate::publications::SHOP;

// --- [VALUES] --------------------------------------------------------------------------

const DOMAIN: &str = "example.com";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn held(zone: &ZoneClient) -> Result<BTreeSet<RecordSet>, DnsError> { zone.contents().await?.iter().map(|row| row.observed.set().cloned()).collect() }

async fn replace(zone: &ZoneClient, former: &BTreeSet<RecordSet>, desired: &BTreeSet<RecordSet>) -> Outcome {
    let revised = Publication::new(zone, SHOP, former.clone()).revised(desired.clone());
    let accepted = zone.advance(Publication { stage: Stage::Sent, attempted: Some(desired.clone()), ..revised }).await?.0;
    let Stage::Accepted { operation } = &accepted.stage else { return Err(format!("Route 53 left the change at {:?}", accepted.stage).into()) };
    assert_ne!(zone.managed()?.status(operation).await?, Progress::Expired, "{operation} is known to the provider");
    Ok(())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn sets(rows: &[(&str, &str, &[&str])]) -> Result<BTreeSet<RecordSet>, DnsError> {
    rows.iter().map(|(name, kind, values)| RecordSet::parse(&format!("{name}.{DOMAIN}"), kind, Ttl::Seconds(300), values.iter().copied())).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn route53_orders_once_and_replaces_records_of_every_kind() -> Outcome {
    online(Moto::enveloped(Service::moto()?.url()), async |internet| {
        let zones = Arc::new(accounts::aws(internet, "us-east-1").await) as Arc<dyn ZoneProvider>;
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
            let id = zones.create(DOMAIN, SHOP).await?.id;
            let zone = ZoneClient::open(Arc::clone(&zones), DOMAIN, id.as_deref()).await?;
            replace(&zone, &BTreeSet::new(), &former).await?;
            assert_eq!(held(&zone).await?, former);
            Ok(zone)
        };
        converges(internet, stage, async |zone| replace(zone, &former, &desired).await, async |zone| Ok(held(zone).await?)).await
    })
}
