use core::{assert_matches, net::Ipv4Addr};
use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpStream;
use zirbana_docker::expiry::{Deadline, Deadlines, Lifetime};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Owner, Project};
use zirbana_machine::Machine;

use super::{BOUND, Outcome, PORT, echoed, echoing, engine, port, project, refusal, remove_expired, shell, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOUR: SignedDuration = SignedDuration::from_hours(1);

fn expiring(project: &Project, name: &str, renews: bool, deadline: Timestamp) -> Outcome<ContainerSpec> { Ok(echoing(project, name).expiring(Lifetime::new(HOUR, renews)?, deadline)) }

async fn names(engine: &Docker, project: &Project) -> Outcome<BTreeSet<String>> {
    let observed = engine.observe_project(project, BOUND).await.map_err(shown)?;
    Ok(observed.containers.iter().map(|held| held.name.as_str()).filter_map(|name| name.rsplit('.').next().map(str::to_owned)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_sweep_removes_expired_containers_and_reports_malformed_deadlines() -> Outcome<()> {
    let (engine, project, home) = (engine()?, project("expiry")?, TempDir::new()?);
    let now = Timestamp::now();
    let [before, after] = [now - HOUR, now + HOUR];
    for (name, deadline, record) in [
        ("past", before, None),
        ("ahead", after, None),
        ("extended", before, Some(json!({ "at": after, "accepted": 4 }))),
        ("ended", after, Some(json!({ "at": before, "accepted": 4 }))),
        ("unread", before, Some(json!({ "at": "soon" }))),
    ] {
        let id = engine.create(&expiring(&project, name, false, deadline)?).await?;
        record.map_or(Ok(()), |record| fs_err::write(home.path().join(id), record.to_string()))?;
    }
    engine.create(&echoing(&project, "stable")).await?;
    let theirs = project.clone().owned_by(Owner { home: "theirs".to_owned(), session: "session".to_owned(), engine: "engine".to_owned() });
    engine.create(&expiring(&theirs, "theirs", false, before)?).await?;
    let [over, away] = [("over", before), ("away", after)].map(|(name, at)| (home.path().join(name), json!({ "at": at, "accepted": 4 }).to_string()));
    for (record, content) in [&over, &away] {
        fs_err::write(record, content)?;
    }
    assert_matches!(refusal(remove_expired(&engine, &project, home.path(), now).await)?, DockerError::Malformed { .. });
    assert_eq!(names(&engine, &project).await?, ["ahead", "extended", "stable", "theirs", "unread"].map(str::to_owned).into());
    assert_eq!((fs_err::exists(&over.0)?, fs_err::exists(&away.0)?), (false, true), "the record of a container this engine does not hold stays until its own time is over");
    let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
    for (renews, want) in [(false, true), (true, false)] {
        let deadlines = Deadlines::read(&Machine::LOCAL, home.path(), &observed, [("ended".to_owned(), Lifetime::new(HOUR, renews)?)].into()).await?;
        assert_eq!(deadlines.has_ended("ended"), want, "one of the same lifetime stays ended, and one of another starts");
    }
    Ok(())
}

#[tokio::test]
async fn only_new_external_clients_renew_the_deadline_across_homes() -> Outcome<()> {
    let (engine, project, [ours, theirs]) = (engine()?, project("expiry")?, [TempDir::new()?, TempDir::new()?]);
    let start = Timestamp::now();
    let at = |minutes: i64| start + SignedDuration::from_mins(minutes);
    let spec = with_settings(expiring(&project, "web", true, at(60))?, json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1" }] } } }))?;
    let id = engine.converge(&spec).await.map_err(shown)?;
    let deadline = async || Outcome::Ok(Deadline::read(&ours.path().join(&id)).await?.map(|held| held.at));
    remove_expired(&engine, &project, ours.path(), at(10)).await.map_err(shown)?;
    remove_expired(&engine, &project, ours.path(), at(20)).await.map_err(shown)?;
    assert_eq!(deadline().await?, Some(at(60)), "no client connected");
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port(&engine, &id).await?)).await?;
    echoed(&mut client).await?;
    remove_expired(&engine, &project, ours.path(), at(30)).await.map_err(shown)?;
    assert_eq!(deadline().await?, Some(at(90)), "a client connected since the last sweep");
    echoed(&mut client).await?;
    let neighbor = engine.converge(&echoing(&project, "neighbor")).await.map_err(shown)?;
    let address = engine.container(&id).await?.and_then(|held| held.inspection.network_settings?.networks?.into_values().next()?.ip_address).ok_or("the container has no address")?;
    for (caller, target) in [(&id, "127.0.0.1"), (&neighbor, address.as_str())] {
        engine.output(caller, shell(&format!("nc -z {target} {PORT}"))).await?;
    }
    remove_expired(&engine, &project, ours.path(), at(40)).await.map_err(shown)?;
    assert_eq!(deadline().await?, Some(at(90)), "an open connection, the container itself and its neighbor keep nothing alive");
    engine.remove(&neighbor).await?;
    remove_expired(&engine, &project, theirs.path(), at(80)).await.map_err(shown)?;
    assert_eq!(names(&engine, &project).await?, ["web".to_owned()].into(), "another home has no record of the client");
    remove_expired(&engine, &project, ours.path(), at(91)).await.map_err(shown)?;
    assert_eq!((names(&engine, &project).await?, deadline().await?), (BTreeSet::new(), None));
    Ok(())
}
