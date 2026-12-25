use core::assert_matches;
use core::net::Ipv4Addr;
use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpStream;
use zirbana_docker::containers::name_of;
use zirbana_docker::expiry::{Deadline, Lifetime, ended_lifetime};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Owner, Project};

use crate::{BOUND, Outcome, PORT, echoed, echoing, engine, port, project, refusal, remove_expired, shell, shown, stated};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOUR: SignedDuration = SignedDuration::from_hours(1);

fn expiring(project: &Project, name: &str, renews: bool, deadline: Timestamp) -> Outcome<ContainerSpec> {
    let mut spec = echoing(project, name);
    spec.body.labels = Some(Lifetime::new(HOUR, renews)?.labels(&project.namespace, deadline));
    Ok(spec)
}

async fn names(engine: &Docker, project: &Project) -> Outcome<BTreeSet<String>> {
    let observed = engine.observe_project(project, BOUND).await.map_err(shown)?;
    Ok(observed.containers.iter().filter_map(name_of).filter_map(|name| name.rsplit('.').next().map(str::to_owned)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_sweep_removes_what_is_past_its_deadline_and_reports_the_record_it_cannot_read() -> Outcome<()> {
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
    let [gone, away] = ["gone", "away"].map(|name| home.path().join(name));
    for (record, held_by) in [(&gone, engine.api().info().await?.id), (&away, Some("another engine".to_owned()))] {
        fs_err::write(record, json!({ "at": after, "accepted": 4, "engine": held_by }).to_string())?;
    }
    assert_matches!(refusal(remove_expired(&engine, &project, home.path(), now).await)?, DockerError::Decode { .. });
    assert_eq!(names(&engine, &project).await?, ["ahead", "extended", "stable", "theirs", "unread"].map(str::to_owned).into());
    assert_eq!((fs_err::exists(&gone)?, fs_err::exists(&away)?), (false, true), "the record of a container that is gone, and one of a container elsewhere");
    let ended = fs_err::read(ended_lifetime(&project, "ended", home.path()))?;
    assert_eq!((Lifetime::new(HOUR, false)?.has_ended(&ended), Lifetime::new(HOUR, true)?.has_ended(&ended)), (true, false), "one of this lifetime stays ended, and one of another starts");
    Ok(())
}

#[tokio::test]
async fn a_container_is_kept_while_clients_connect_whichever_home_sweeps_and_goes_once_none_did() -> Outcome<()> {
    let (engine, project, [ours, theirs]) = (engine()?, project("expiry")?, [TempDir::new()?, TempDir::new()?]);
    let start = Timestamp::now();
    let at = |minutes: i64| start + SignedDuration::from_mins(minutes);
    let spec = stated(expiring(&project, "web", true, at(60))?, &json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1" }] } } }))?;
    let id = engine.converge(&spec).await.map_err(shown)?;
    let daemon = engine.api().info().await?.id;
    let deadline = async || Outcome::Ok(Deadline::read(&ours.path().join(&id)).await?.filter(|held| held.engine == daemon).map(|held| held.at));
    remove_expired(&engine, &project, ours.path(), at(10)).await.map_err(shown)?;
    remove_expired(&engine, &project, ours.path(), at(20)).await.map_err(shown)?;
    assert_eq!(deadline().await?, Some(at(60)), "no client connected");
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port(&engine, &id).await?)).await?;
    echoed(&mut client).await?;
    remove_expired(&engine, &project, ours.path(), at(30)).await.map_err(shown)?;
    assert_eq!(deadline().await?, Some(at(90)), "a client connected since the last sweep");
    echoed(&mut client).await?;
    let neighbor = engine.converge(&echoing(&project, "neighbor")).await.map_err(shown)?;
    let address = engine.container(&id).await?.and_then(|held| held.network_settings?.networks?.into_values().next()?.ip_address).ok_or("the container has no address")?;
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
