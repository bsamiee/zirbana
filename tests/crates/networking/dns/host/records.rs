use core::error::Error;
use core::iter;
use core::time::Duration;
use std::process::Command;
use std::{io, thread};

use aws_types::SdkConfig;
use uuid::Uuid;
use zirbana_accounts::Progress;
use zirbana_accounts::aws::{Credential, connect};
use zirbana_dns::DnsError;
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Zones, route53};

// --- [FIXTURES] ------------------------------------------------------------------------

const IMAGE: &str = "motoserver/moto@sha256:9d6a02f85c40484818cece7a5f54cb27ca4a5eabcfe395c8da1462dcd4997219";
const DOMAIN: &str = "example.com";
const OWNER: &str = "shop";
const TTL: Ttl = Ttl::Seconds(300);
const PAUSE: Duration = Duration::from_millis(100);
const ATTEMPTS: usize = 300;

struct Cloud(String);

impl Drop for Cloud {
    fn drop(&mut self) { drop(docker(&["rm", "--force", "--volumes", &self.0])); }
}

impl Cloud {
    async fn start() -> Result<(Self, SdkConfig), Box<dyn Error>> {
        let cloud = Self(format!("zirbana-dns-{}", Uuid::new_v4().simple()));
        docker(&["run", "--detach", "--name", &cloud.0, "--publish", "127.0.0.1::5000", IMAGE])?;
        let answers = || docker(&["exec", &cloud.0, "python", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:5000/moto-api/')"]).is_ok();
        let mut attempts = iter::repeat_with(answers).take(ATTEMPTS).inspect(|ready| {
            if !ready {
                thread::sleep(PAUSE)
            }
        });
        attempts.any(|ready| ready).ok_or("the cloud did not start")?;
        let address = docker(&["port", &cloud.0, "5000/tcp"])?;
        let config = connect(Credential::Key { id: "testing", secret: "testing", session_token: None }, Some("us-east-1")).await;
        Ok((cloud, config.into_builder().endpoint_url(format!("http://{address}")).build()))
    }
}

fn docker(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).output()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()).ok_or_else(|| io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()))
}

fn sets(rows: &[(&str, &str, &[&str])]) -> Result<Vec<RecordSet>, DnsError> {
    rows.iter().map(|(name, kind, values)| RecordSet::parse(&format!("{name}.{DOMAIN}"), kind, TTL, values.iter().copied())).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_zone_is_made_once_for_its_request() -> Result<(), Box<dyn Error>> {
    let (_cloud, config) = Cloud::start().await?;
    let (zones, request) = (Zones::from(route53::Zones::new(&config, None)), Uuid::new_v4());
    assert!(zones.open(DOMAIN).await.is_err_and(|error| error.rejected()), "no zone serves the domain yet");
    let (zone, _) = zones.create(DOMAIN, request).await?;
    let (repeated, change) = zones.create(DOMAIN, request).await?;
    assert_eq!((repeated.is_same(&zone), change), (true, None), "a repeated request finds the zone it made");
    assert!(zones.create(DOMAIN, Uuid::new_v4()).await.is_err_and(|error| error.rejected()), "another request makes no second zone");
    Ok(())
}

#[tokio::test]
async fn records_of_every_kind_read_back_as_written_and_leave_those_of_others() -> Result<(), Box<dyn Error>> {
    let (_cloud, config) = Cloud::start().await?;
    let zones = Zones::from(route53::Zones::new(&config, None));
    zones.create(DOMAIN, Uuid::new_v4()).await?;
    let zone = zones.open(DOMAIN).await?;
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
        assert_ne!(zone.status(change).await?, Progress::Expired);
    }
    assert!(zone.plan(OWNER, &first, &first, false).await?.changes().is_empty(), "what was written reads back as itself");
    assert!(zone.plan("another", &[], &first, false).await.is_err_and(|error| error.rejected()), "records nobody recorded belong to someone else");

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
    let (_cloud, config) = Cloud::start().await?;
    let zones = Zones::from(route53::Zones::new(&config, None));
    zones.create(DOMAIN, Uuid::new_v4()).await?;
    let zone = zones.open(DOMAIN).await?;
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
