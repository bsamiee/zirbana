use core::assert_matches;
use core::net::Ipv4Addr;
use std::net::TcpListener;

use itertools::Itertools;
use serde_json::json;
use zirbana_docker::containers::helpers::IMAGES;
use zirbana_docker::{ConflictOwner, DockerError, Owner, Project};
use zirbana_docker_tests::{Object, docker, own};

use crate::{Outcome, echoing, engine, port, project, refusal, shown, stated};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn names_that_belong_to_someone_else_are_refused_together_and_left_alone() -> Outcome<()> {
    let (engine, project) = (engine()?, project("conflicts")?);
    let (network, data, web) = (project.network().name, project.container_name("data"), project.container_name("web"));
    own(None, &[network.as_str(), &data, &web].map(Object::Named))?;
    docker(&["network", "create", &network], "")?;
    docker(&["volume", "create", &data], "")?;
    docker(&["create", "--name", &web, &IMAGES.curl.reference], "")?;
    let foreign = async || Outcome::Ok((engine.network(&network).await?, engine.volume(&data).await?, engine.container(&web).await?));
    let before = foreign().await?;
    let body = json!({
        "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): {} } },
        "HostConfig": { "Mounts": [{ "Type": "volume", "Source": data, "Target": "/data" }] }
    });
    let conflicts = match refusal(engine.converge(&stated(echoing(&project, "web"), &body)?).await)? {
        DockerError::Conflict(conflicts) => conflicts.into_iter().map(|conflict| (conflict.name, conflict.owner)).sorted_by(|(one, _), (other, _)| one.cmp(other)).collect::<Vec<_>>(),
        other => return Err(other.into()),
    };
    let after = foreign().await?;
    assert_eq!(after, before);
    let (joined, _, taken) = after;
    let owners = [(network, ConflictOwner::Network(joined.and_then(|held| held.id))), (data, ConflictOwner::Volume), (web, ConflictOwner::Container(taken.and_then(|held| held.id)))];
    assert_eq!(conflicts, owners);
    Ok(())
}

#[tokio::test]
async fn what_a_session_of_the_same_project_holds_names_that_session() -> Outcome<()> {
    let (engine, project) = (engine()?, project("held")?);
    let owner = Owner { home: "ours".to_owned(), session: "shop".to_owned(), engine: "1.4.2".to_owned() };
    let joining = json!({
        "NetworkingConfig": { "EndpointsConfig": { (project.network().name): {} } },
        "HostConfig": { "Mounts": [{ "Type": "volume", "Source": project.container_name("data"), "Target": "/data" }] }
    });
    let web = |owned: &Project| stated(echoing(owned, "web"), &joining);
    engine.converge(&web(&project.clone().owned_by(owner.clone()))?).await.map_err(shown)?;
    for next in [project.clone(), project.clone().owned_by(Owner { engine: "1.5.0".to_owned(), ..owner.clone() })] {
        let refused = refusal(engine.converge(&web(&next)?).await)?;
        assert_matches!(&refused, DockerError::Conflict(conflicts) if conflicts.iter().all(|conflict| conflict.owner == ConflictOwner::Session(owner.clone())) && conflicts.len().get() == 3,
            "{refused}");
    }
    Ok(())
}

#[tokio::test]
async fn a_port_that_a_container_or_a_process_holds_is_named_by_the_refusal() -> Outcome<()> {
    let (engine, project, listener) = (engine()?, project("ports")?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?);
    let publishing = |name: &str, port: &str| stated(echoing(&project, name), &json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": port }] } } }));
    let holder = engine.converge(&publishing("holder", "")?).await.map_err(shown)?;
    for (name, taken) in [("beside-container", port(&engine, &holder).await?), ("beside-process", listener.local_addr()?.port())] {
        let refused = refusal(engine.converge(&publishing(name, &taken.to_string())?).await)?;
        assert_matches!(refused, DockerError::PortAllocated { port, .. } if port.get() == taken, "{name}");
    }
    Ok(())
}
