use core::assert_matches;
use std::collections::BTreeSet;

use bollard::models::HostConfig;
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tempfile::TempDir;
use zirbana_docker::expiry::{Deadline, Deadlines, Lifetime};
use zirbana_docker::{ContainerSpec, DockerError};
use zirbana_machine::Machine;

use super::{Outcome, PORT, Shop, echoed, on, published, refusal, shell};

// --- [VALUES] --------------------------------------------------------------------------

const HOUR: SignedDuration = SignedDuration::from_hours(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn names(shop: &Shop) -> Outcome<BTreeSet<String>> {
    let observed = shop.observe().await?;
    Ok(observed.containers.iter().map(|held| held.name.as_str()).filter_map(|name| name.rsplit('.').next().map(str::to_owned)).collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn expiring(shop: &Shop, name: &str, renews: bool, deadline: Timestamp) -> ContainerSpec {
    shop.echoing(name).expiring(&shop.project.namespace, Lifetime { time: HOUR, renews_on_activity: renews }, deadline)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_sweep_removes_expired_containers_and_reports_malformed_deadlines() -> Outcome<()> {
    let (shop, home) = (Shop::open("expiry")?, TempDir::new()?);
    let now = Timestamp::now();
    let [before, after] = [now - HOUR, now + HOUR];
    for (name, deadline, record) in [
        ("past", before, None),
        ("ahead", after, None),
        ("extended", before, Some(json!({ "at": after, "accepted": 4 }))),
        ("ended", after, Some(json!({ "at": before, "accepted": 4 }))),
        ("unread", before, Some(json!({ "at": "soon" }))),
    ] {
        let id = shop.create(&expiring(&shop, name, false, deadline)).await?;
        record.map_or(Ok(()), |record| fs_err::write(home.path().join(id), record.to_string()))?;
    }
    shop.create(&shop.echoing("stable")).await?;
    let theirs = shop.in_session("theirs", "session");
    shop.create(&expiring(&theirs, "theirs", false, before)).await?;
    let [over, away] = [("over", before), ("away", after)].map(|(name, at)| (home.path().join(name), json!({ "at": at, "accepted": 4 }).to_string()));
    for (record, content) in [&over, &away] {
        fs_err::write(record, content)?;
    }
    assert_matches!(refusal(shop.remove_expired(home.path(), now).await)?, DockerError::Malformed { .. });
    assert_eq!(names(&shop).await?, ["ahead", "extended", "stable", "theirs", "unread"].map(str::to_owned).into());
    assert_eq!((fs_err::exists(&over.0)?, fs_err::exists(&away.0)?), (false, true), "the record of a container this engine does not hold stays until its own time is over");
    let observed = shop.observe().await?;
    for (renews, want) in [(false, true), (true, false)] {
        let deadlines = Deadlines::read(&Machine::LOCAL, home.path(), &observed, [("ended".to_owned(), Lifetime { time: HOUR, renews_on_activity: renews })].into()).await?;
        assert_eq!(deadlines.has_ended("ended"), want, "one of the same lifetime stays ended, and one of another starts");
    }
    Ok(())
}

#[tokio::test]
async fn only_new_external_clients_renew_the_deadline_across_homes() -> Outcome<()> {
    let (shop, [ours, theirs]) = (Shop::open("expiry")?, [TempDir::new()?, TempDir::new()?]);
    let start = Timestamp::now();
    let at = |minutes: i64| start + SignedDuration::from_mins(minutes);
    let web = on(expiring(&shop, "web", true, at(60)), HostConfig { port_bindings: Some(published(None)), ..HostConfig::default() });
    let id = shop.install(&web).await?;
    let deadline = async || Outcome::Ok(Deadline::read(&ours.path().join(&id)).await?.map(|held| held.at));
    shop.remove_expired(ours.path(), at(10)).await?;
    shop.remove_expired(ours.path(), at(20)).await?;
    assert_eq!(deadline().await?, Some(at(60)), "no client connected");
    let mut client = shop.client(&id).await?;
    shop.remove_expired(ours.path(), at(30)).await?;
    assert_eq!(deadline().await?, Some(at(90)), "a client connected since the last sweep");
    echoed(&mut client).await?;
    let neighbor = shop.install(&shop.echoing("neighbor")).await?;
    let address = shop.container(&id).await?.and_then(|held| held.inspection.network_settings?.networks?.into_values().next()?.ip_address).ok_or("the container has no address")?;
    for (caller, target) in [(&id, "127.0.0.1"), (&neighbor, address.as_str())] {
        shop.commands(caller).exec(shell(&format!("nc -z {target} {PORT}"))).await?;
    }
    shop.remove_expired(ours.path(), at(40)).await?;
    assert_eq!(deadline().await?, Some(at(90)), "an open connection, the container itself and its neighbor keep nothing alive");
    shop.remove(&neighbor).await?;
    shop.remove_expired(theirs.path(), at(80)).await?;
    assert_eq!(names(&shop).await?, ["web".to_owned()].into(), "another home has no record of the client");
    shop.remove_expired(ours.path(), at(91)).await?;
    assert_eq!((names(&shop).await?, deadline().await?), (BTreeSet::new(), None));
    Ok(())
}
