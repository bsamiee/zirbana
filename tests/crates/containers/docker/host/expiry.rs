use core::assert_matches;
use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tempfile::TempDir;
use zirbana_docker::expiry::{Deadline, Deadlines, Lifetime};
use zirbana_docker::{ContainerSpec, DockerError};
use zirbana_machine::Machine;

use super::{Outcome, PORT, Shop, echoed, on, publishing, shell};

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
async fn a_sweep_removes_what_expired_in_its_own_home_remembers_what_ended_and_reports_a_deadline_it_cannot_read() -> Outcome<()> {
    let (shop, home, now) = (Shop::open("expiry")?, TempDir::new()?, Timestamp::now());
    let [before, after] = [now - HOUR, now + HOUR];
    let record = |at: Timestamp| json!({ "at": at, "accepted": 4 });
    for (name, deadline, recorded) in
        [("past", before, None), ("ahead", after, None), ("extended", before, Some(record(after))), ("ended", after, Some(record(before))), ("unread", before, Some(json!({ "at": "soon" })))]
    {
        let id = shop.create(&expiring(&shop, name, false, deadline)).await?;
        recorded.map_or(Ok(()), |recorded| fs_err::write(home.path().join(id), recorded.to_string()))?;
    }
    shop.create(&shop.echoing("stable")).await?;
    let theirs = shop.in_session("theirs", "session");
    shop.create(&expiring(&theirs, "theirs", false, before)).await?;
    let [over, away] = [("over", before), ("away", after)].map(|(name, at)| (home.path().join(name), record(at)));
    for (file, recorded) in [&over, &away] {
        fs_err::write(file, recorded.to_string())?;
    }

    assert_matches!(shop.remove_expired(home.path(), now).await, Err(DockerError::Malformed { .. }));
    assert_eq!(names(&shop).await?, ["ahead", "extended", "stable", "theirs", "unread"].map(str::to_owned).into());
    assert_eq!((fs_err::exists(&over.0)?, fs_err::exists(&away.0)?), (false, true), "the record of a container this engine does not hold stays until its own time is over");
    let observed = shop.observe().await?;
    for renews in [false, true] {
        let deadlines = Deadlines::read(&Machine::LOCAL, home.path(), &observed, [("ended".to_owned(), Lifetime { time: HOUR, renews_on_activity: renews })].into()).await?;
        assert_eq!(deadlines.has_ended("ended"), !renews, "one of the same lifetime stays ended, and one of another starts");
    }
    Ok(())
}

#[tokio::test]
async fn only_new_external_clients_renew_the_deadline_and_another_home_without_a_record_of_them_removes_nothing() -> Outcome<()> {
    let (shop, [ours, theirs], start) = (Shop::open("expiry")?, [TempDir::new()?, TempDir::new()?], Timestamp::now());
    let at = |minutes: i64| start + SignedDuration::from_mins(minutes);
    let web = on(expiring(&shop, "web", true, at(60)), publishing(None));
    let id = shop.install(&web).await?;
    let deadline_after = async |minutes| {
        shop.remove_expired(ours.path(), at(minutes)).await?;
        Outcome::Ok(Deadline::read(&ours.path().join(&id)).await?.map(|held| held.at))
    };
    assert_eq!([deadline_after(10).await?, deadline_after(20).await?], [Some(at(60)); 2], "no client connected");
    let mut client = shop.client(&id).await?;
    assert_eq!(deadline_after(30).await?, Some(at(90)), "a client connected since the last sweep");
    echoed(&mut client).await?;
    let neighbor = shop.install(&shop.echoing("neighbor")).await?;
    let address = shop.container(&id).await?.and_then(|held| held.inspection.network_settings?.networks?.into_values().next()?.ip_address).ok_or("the container has no address")?;
    for (caller, target) in [(&id, "127.0.0.1"), (&neighbor, address.as_str())] {
        shop.commands(caller).exec(shell(&format!("nc -z {target} {PORT}"))).await?;
    }
    assert_eq!(deadline_after(40).await?, Some(at(90)), "an open connection, the container itself and its neighbor keep nothing alive");
    shop.remove_expired(theirs.path(), at(80)).await?;
    assert_eq!(names(&shop).await?, ["neighbor", "web"].map(str::to_owned).into(), "the label alone is over, and the home that renewed it tells nobody");
    assert_eq!((deadline_after(91).await?, names(&shop).await?), (None, ["neighbor".to_owned()].into()));
    Ok(())
}
