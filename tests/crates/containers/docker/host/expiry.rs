use core::assert_matches;
use core::net::Ipv4Addr;
use std::collections::BTreeSet;
use std::path::Path;

use bollard::models::{ExecConfig, HostConfig};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use zirbana_docker::containers::name_of;
use zirbana_docker::containers::ports::published;
use zirbana_docker::expiry::{Deadline, Lifetime, Sweep, ended_lifetime};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Owner, Project};

use crate::{BOUND, Outcome, echoing, engine, project, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOUR: SignedDuration = SignedDuration::from_hours(1);

async fn swept(engine: &Docker, project: &Project, deadlines: &Path, now: Timestamp) -> Result<(), Vec<DockerError>> {
    let sweep = Sweep { namespace: &project.namespace, home: "ours", deadlines, now, bound: BOUND };
    engine.remove_expired(sweep).await.map_err(Vec::from)
}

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
    let stated = [
        ("past", before, None),
        ("ahead", after, None),
        ("extended", before, Some(json!({ "at": after, "accepted": 4 }))),
        ("ended", after, Some(json!({ "at": before, "accepted": 4 }))),
        ("unread", before, Some(json!({ "at": "soon" }))),
    ];
    for (name, deadline, record) in stated {
        let id = engine.create(&expiring(&project, name, false, deadline)?).await?;
        record.map_or(Ok(()), |record| fs_err::write(home.path().join(id), record.to_string()))?;
    }
    engine.create(&echoing(&project, "stable")).await?;
    let theirs = project.clone().owned_by(Owner { home: "theirs".to_owned(), session: "session".to_owned(), engine: "engine".to_owned() });
    engine.create(&expiring(&theirs, "theirs", false, before)?).await?;
    let refused = swept(&engine, &project, home.path(), now).await;
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([DockerError::Malformed { .. }]));
    assert_eq!(names(&engine, &project).await?, ["ahead", "extended", "stable", "theirs", "unread"].map(str::to_owned).into());
    let ended = fs_err::read(ended_lifetime(&project, "ended", home.path()))?;
    let [same, renewing] = [false, true].map(|renews| Ok::<_, DockerError>(Lifetime::new(HOUR, renews)?.has_ended(&ended)));
    assert_eq!((same?, renewing?), (true, false), "the next container of this lifetime stays ended, and one of another lifetime starts");
    Ok(())
}

#[tokio::test]
async fn a_sweep_keeps_the_record_of_a_container_it_cannot_see_until_its_time_is_over() -> Outcome<()> {
    let (engine, project, home) = (engine()?, project("expiry")?, TempDir::new()?);
    let now = Timestamp::now();
    let web = expiring(&project, "web", true, now + HOUR)?;
    let id = engine.converge(&web).await.map_err(shown)?;
    swept(&engine, &project, home.path(), now).await.map_err(shown)?;
    let file = home.path().join(&id);
    let held = fs_err::read_to_string(&file)?;
    let away = home.path().join("0".repeat(64));
    fs_err::write(&away, held)?;
    let left = async |at| {
        swept(&engine, &project, home.path(), at).await.map_err(shown)?;
        Outcome::Ok((fs_err::exists(&file)?, fs_err::exists(&away)?))
    };
    assert_eq!((left(now).await?, left(now + HOUR + HOUR).await?), ((true, true), (false, false)), "a record stays until its own time is over");
    Ok(())
}

#[tokio::test]
async fn a_container_is_kept_while_clients_connect_whichever_home_sweeps_and_goes_once_none_did() -> Outcome<()> {
    let (engine, project, [ours, theirs]) = (engine()?, project("expiry")?, [TempDir::new()?, TempDir::new()?]);
    let start = Timestamp::now();
    let at = |minutes: i64| start + SignedDuration::from_mins(minutes);
    let mut spec = expiring(&project, "web", true, at(60))?;
    spec.body.host_config = Some(HostConfig { port_bindings: serde_path_to_error::deserialize(json!({ "80/tcp": [{ "HostIp": Ipv4Addr::LOCALHOST }] }))?, ..HostConfig::default() });
    let id = engine.converge(&spec).await.map_err(shown)?;
    let port = published(engine.container(&id).await?.as_slice()).into_iter().next().ok_or("Docker published no port")?;
    let deadline = async || Outcome::Ok(Deadline::read(&ours.path().join(&id)).await?.map(|held| held.at));
    swept(&engine, &project, ours.path(), at(10)).await.map_err(shown)?;
    let dial = |address: &str| ExecConfig { cmd: Some(["sh", "-c", &format!("echo | nc -w 1 {address} 80")].map(str::to_owned).into()), ..ExecConfig::default() };
    let beside = engine.converge(&echoing(&project, "beside")).await.map_err(shown)?;
    let networks = engine.container(&id).await?.and_then(|held| held.network_settings?.networks).unwrap_or_default();
    let joined = networks.into_values().find_map(|endpoint| endpoint.ip_address).ok_or("Docker names no address")?;
    for (container, address) in [(&id, "127.0.0.1"), (&beside, joined.as_str())] {
        assert_eq!(engine.output(container, dial(address)).await?, b"\n", "{address} answers");
    }
    swept(&engine, &project, ours.path(), at(20)).await.map_err(shown)?;
    assert_eq!(deadline().await?, Some(at(60)), "only the container itself and its neighbour connected");
    engine.stop_and_remove(&beside).await?;
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port.get())).await?;
    client.write_all(b"!").await?;
    client.read_exact(&mut [0]).await?;
    swept(&engine, &project, ours.path(), at(30)).await.map_err(shown)?;
    assert_eq!(deadline().await?, Some(at(90)), "a client connected since the last sweep");
    client.write_all(b"!").await?;
    client.read_exact(&mut [0]).await?;
    let neighbor = engine.converge(&echoing(&project, "neighbor")).await.map_err(shown)?;
    let address = engine.container(&id).await?.and_then(|held| held.network_settings?.networks?.into_values().next()?.ip_address).ok_or("the container has no address")?;
    for (caller, target) in [(&id, "127.0.0.1"), (&neighbor, address.as_str())] {
        engine.output(caller, ExecConfig { cmd: Some(["nc", "-z", target, "80"].map(str::to_owned).into()), ..ExecConfig::default() }).await?;
    }
    swept(&engine, &project, ours.path(), at(40)).await.map_err(shown)?;
    assert_eq!(deadline().await?, Some(at(90)), "an open connection, the container itself and its neighbor keep nothing alive");
    engine.remove(&neighbor).await?;
    swept(&engine, &project, theirs.path(), at(80)).await.map_err(shown)?;
    assert_eq!(names(&engine, &project).await?, ["web".to_owned()].into(), "another home has no record of the client");
    swept(&engine, &project, ours.path(), at(91)).await.map_err(shown)?;
    assert_eq!((names(&engine, &project).await?, deadline().await?), (BTreeSet::new(), None));
    Ok(())
}
