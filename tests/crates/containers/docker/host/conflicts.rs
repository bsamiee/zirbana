use core::{assert_matches, net::Ipv4Addr};
use std::{collections::BTreeMap, net::TcpListener};

use nonempty_collections::nev;
use serde_json::json;
use zirbana_docker::containers::temporary::IMAGES;
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ConflictReason, DockerError, Label, Project, Resource, SharedNetwork};
use zirbana_docker_tests::{Object, docker, own};

use super::{BOUND, Outcome, PORT, echoing, engine, mounted_web, port, project, refusal, service, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn what_somebody_else_has_under_the_names_of_a_project_is_refused_and_stays_as_it_is() -> Outcome<()> {
    let engine = project("conflicts")?;
    let project = &engine.project;
    let (network, data, web) = (project.network().name, project.container_name("data"), project.container_name("web"));
    own(None, &[network.as_str(), &data, &web].map(Object::Named))?;
    for made in [["network", "create", network.as_str()].as_slice(), &["volume", "create", &data], &["create", "--name", &web, &IMAGES.curl.reference.whole()]] {
        docker(made, "")?;
    }
    let foreign = async || Outcome::Ok((engine.network(&network).await?, engine.volume(&data).await?, engine.container(&web).await?));
    let before = foreign().await?;
    let DockerError::Conflict(conflicts) = refusal(engine.install(&mounted_web(project)?).await)? else { return Err("nobody noticed what somebody else has".into()) };
    assert_eq!(foreign().await?, before);
    let (joined, _, taken) = before;
    let reasons = conflicts.into_iter().map(|conflict| (conflict.resource, conflict.reason)).collect::<BTreeMap<_, _>>();
    let ids = [(Resource::Network(network), joined.and_then(|held| held.id)), (Resource::Volume(data), None), (Resource::Container(web), taken.map(|held| held.id))];
    assert_eq!(reasons, ids.map(|(resource, id)| (resource, ConflictReason::Outside(id))).into());
    Ok(())
}

#[tokio::test]
async fn running_containers_of_two_projects_join_and_leave_the_network_one_shares_with_the_other() -> Outcome<()> {
    let (engine, owner) = (engine()?, project("sharing")?.project);
    let peer = Project { name: "reports".to_owned(), ..owner.clone() };
    own(None, &[Object::Labelled(&peer.namespace.key(Label::Project), &peer.name)])?;
    let shared = SharedNetwork { owner: owner.name.clone(), peer: peer.name.clone() };
    let (server, private, reader) = (service(&owner, "server", json!({}))?, service(&owner, "private", json!({}))?, service(&peer, "reader", json!({}))?);
    let [engine, reading_engine] = [&owner, &peer].map(|project| engine.project(project, BOUND));
    engine.install(&private).await?;
    let ids = [engine.install(&server).await?, reading_engine.install(&reader).await?];
    let reached = || [&server, &private].map(|spec| docker(&["exec", &ids[1], "nc", "-z", "-w", "2", &spec.name, &PORT.to_string()], "").is_ok());
    let sharing = [(&server, &owner), (&reader, &peer)].map(|(spec, project)| spec.clone().sharing(project, [shared.clone()]));
    for ([served, reading], want) in [(&sharing, [true, false]), (&sharing, [true, false]), (&[server.clone(), reader.clone()], [false, false])] {
        assert_eq!([engine.install(served).await?, reading_engine.install(reading).await?], ids);
        assert_eq!(reached(), want, "{:?}", served.shared);
    }
    engine.converge(&Desired { containers: vec![nev![server], nev![private]], .. }).await?;
    assert_eq!(engine.network(&shared.name(&owner.namespace)).await?, None, "the shared network after both left it");
    Ok(())
}

#[tokio::test]
async fn a_taken_port_is_named_and_one_that_nobody_chose_stays_until_somebody_takes_it() -> Outcome<()> {
    let (engine, listener) = (project("ports")?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?);
    let publishing = |name: &str, port: &str| with_settings(echoing(&engine.project, name), json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": port }] } } }));
    let holder = engine.install(&publishing("holder", "")?).await?;
    let taken = port(&engine, &holder).await?;
    for (name, taken) in [("beside-container", taken), ("beside-process", listener.local_addr()?.port())] {
        let refused = refusal(engine.install(&publishing(name, &taken.to_string())?).await)?;
        assert_matches!(refused, DockerError::PortAllocated { port, .. } if port.get() == taken, "{name}");
    }

    engine.stop(&holder).await?;
    assert!(engine.occupied_ports().await?.iter().any(|port| port.get() == taken), "port {taken} of the stopped container is free for others");
    assert_eq!((engine.install(&publishing("holder", "")?).await?, port(&engine, &holder).await?), (holder.clone(), taken), "the container keeps the port nobody chose");
    engine.stop(&holder).await?;
    let _program = TcpListener::bind((Ipv4Addr::LOCALHOST, taken))?;
    let moved = engine.install(&publishing("holder", "")?).await?;
    assert_ne!(port(&engine, &moved).await?, taken, "a container that chose no port starts again on another one");
    Ok(())
}
