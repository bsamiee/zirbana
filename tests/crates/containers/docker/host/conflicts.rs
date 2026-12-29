use core::{assert_matches, net::Ipv4Addr, slice};
use std::net::TcpListener;

use itertools::Itertools;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use zirbana_docker::containers::{is_running, temporary::IMAGES};
use zirbana_docker::projects::{plan::Plan, removal::Scope};
use zirbana_docker::{Conflict, ConflictOwner, DockerError, Label, Owner, Project, networks::SharedNetwork};
use zirbana_docker_tests::{Object, docker, own};

use super::{BOUND, Outcome, PORT, echoing, engine, mounted_web, port, project, refusal, shown, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn all_foreign_name_conflicts_are_reported_before_any_changes() -> Outcome<()> {
    let (engine, project) = (engine()?, project("conflicts")?);
    let (network, data, web) = (project.network().name, project.container_name("data"), project.container_name("web"));
    own(None, &[network.as_str(), &data, &web].map(Object::Named))?;
    docker(&["network", "create", &network], "")?;
    docker(&["volume", "create", &data], "")?;
    docker(&["create", "--name", &web, &IMAGES.curl.reference.whole()], "")?;
    let foreign = async || Outcome::Ok((engine.network(&network).await?, engine.volume(&data).await?, engine.container(&web).await?));
    let before = foreign().await?;
    let conflicts = match refusal(engine.converge(&mounted_web(&project)?).await)? {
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
async fn an_empty_plan_leaves_a_stranger_its_name_and_the_network_it_is_on() -> Outcome<()> {
    let (engine, project) = (engine()?, project("conflicts")?);
    let (network, web) = (project.network().name, project.container_name("web"));
    engine.ensure_network(&project.namespace, project.network()).await?;
    own(None, &[Object::Named(&web)])?;
    docker(&["run", "--detach", "--name", &web, "--network", &network, "--entrypoint", "sleep", &IMAGES.curl.reference.whole(), "600"], "")?;
    let left = async || Outcome::Ok((engine.network(&network).await?, engine.container(&web).await?));
    let before = left().await?;
    let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
    engine.apply_plan(&project, Plan::new(&project, &[], &[], &observed)?, BOUND).await.map_err(shown)?;
    assert_eq!(left().await?, before);
    Ok(())
}

#[tokio::test]
async fn conflicts_identify_the_session_that_owns_the_resources() -> Outcome<()> {
    let (engine, project) = (engine()?, project("held")?);
    let owner = Owner { home: "ours".to_owned(), session: "shop".to_owned(), engine: "1.4.2".to_owned() };
    engine.converge(&mounted_web(&project.clone().owned_by(owner.clone()))?).await.map_err(shown)?;
    for next in [project.clone(), project.owned_by(Owner { engine: "1.5.0".to_owned(), ..owner.clone() })] {
        let refused = refusal(engine.converge(&mounted_web(&next)?).await)?;
        assert_matches!(&refused, DockerError::Conflict(conflicts) if conflicts.iter().all(|conflict| conflict.owner == ConflictOwner::Session(owner.clone())) && conflicts.len().get() == 3,
            "{refused}");
    }
    Ok(())
}

#[tokio::test]
async fn running_containers_of_two_projects_join_and_leave_the_network_one_shares_with_the_other() -> Outcome<()> {
    let (engine, owner) = (engine()?, project("sharing")?);
    let peer = Project { name: "reports".to_owned(), ..owner.clone() };
    own(None, &[Object::Labelled(&peer.namespace.key(Label::Project), &peer.name)])?;
    let shared = SharedNetwork { owner: owner.name.clone(), peer: peer.name.clone() };
    let on_its_network = |project: &Project, name: &str| {
        let network = project.network().name;
        with_settings(echoing(project, name), json!({ "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): {} } }, "HostConfig": { "NetworkMode": network } }))
    };
    let (server, private, reader) = (on_its_network(&owner, "server")?, on_its_network(&owner, "private")?, on_its_network(&peer, "reader")?);
    engine.converge(&private).await.map_err(shown)?;
    let ids = [engine.converge(&server).await.map_err(shown)?, engine.converge(&reader).await.map_err(shown)?];
    let reached = || [&server, &private].map(|spec| docker(&["exec", &ids[1], "nc", "-z", "-w", "2", &spec.name, &PORT.to_string()], "").is_ok());
    let sharing = [&server, &reader].map(|spec| spec.clone().sharing([shared.clone()]));
    for ([served, reading], want) in [(&sharing, [true, false]), (&sharing, [true, false]), (&[server.clone(), reader.clone()], [false, false])] {
        assert_eq!([engine.converge(served).await.map_err(shown)?, engine.converge(reading).await.map_err(shown)?], ids);
        assert_eq!(reached(), want, "{:?}", served.shared);
    }
    let observed = engine.observe_project(&owner, BOUND).await.map_err(shown)?;
    engine.apply_plan(&owner, Plan::new(&owner, &[server, private], &[], &observed)?, BOUND).await.map_err(shown)?;
    assert_eq!(engine.network(&shared.name(&owner.namespace)).await?, None, "the shared network after both left it");
    Ok(())
}

#[tokio::test]
async fn sessions_of_one_engine_join_a_network_that_the_plans_of_its_project_alone_change() -> Outcome<()> {
    let (engine, project) = (engine()?, project("shared")?);
    let owner = |session: &str| Owner { home: "ours".to_owned(), session: session.to_owned(), engine: "1.4.2".to_owned() };
    let servers = project.owned_by(owner("servers"));
    let network = servers.network().name;
    let app = Project { name: format!("{servers}-app"), external_network: Some(network.clone()), ..servers.clone() }.owned_by(owner("app"));
    own(None, &[Object::Labelled(&app.namespace.key(Label::Project), &app.name)])?;
    let (server, joined) = (mounted_web(&servers)?, mounted_web(&app)?);
    engine.converge(&server).await.map_err(shown)?;
    let beside = engine.converge(&joined).await.map_err(shown)?;
    let created = engine.network(&network).await?.and_then(|held| held.id);
    let changed = with_settings(server, json!({ "Env": ["ROUND=2"] }))?;
    engine.converge(&changed).await.map_err(shown)?;
    assert_eq!(engine.converge(&joined).await.map_err(shown)?, beside, "the container on the network of the other project");
    let observed = engine.observe_project(&app, BOUND).await.map_err(shown)?;
    engine.apply_plan(&app, Plan::new(&app, &[], &[], &observed)?, BOUND).await.map_err(shown)?;
    engine.remove_scope(Scope { namespace: &app.namespace, home: "ours", engine: "1.4.2", session: Some("app") }, BOUND).await.map_err(shown)?;
    assert_eq!(engine.container(&beside).await?, None);
    assert_eq!(engine.network(&network).await?.and_then(|held| held.id), created, "the network after an empty plan and the end of the session beside it");
    Ok(())
}

#[rstest]
#[case::different_session(|project: Project| project.owned_by(Owner { home: "ours".to_owned(), session: "other".to_owned(), engine: "1.4.2".to_owned() }), "export")]
#[case::different_name(core::convert::identity, "report")]
#[case::different_project(|project: Project| Project::helper(project.namespace), "export")]
#[tokio::test]
async fn only_an_owned_invocation_can_share_the_project_network_across_apply(#[case] holder: fn(Project) -> Project, #[case] label: &str) -> Outcome<()> {
    let (engine, project) = (engine()?, project("invocation")?);
    let web = mounted_web(&project)?;
    engine.converge(&web).await.map_err(shown)?;
    let launch = async |owner: &Project, task: &str, recorded: &str| {
        let invocation = |name: &str| format!("{}.run.{name}", owner.namespace);
        let name = invocation(task);
        let labels = Some([(owner.namespace.key(Label::Invocation), invocation(recorded))].into());
        let spec = echoing(owner, &name);
        let body = bollard::models::ContainerCreateBody { networking_config: web.body.networking_config.clone(), labels, ..spec.body };
        let command = zirbana_docker::ContainerSpec { name, body, ..spec };
        let id = engine.create(&command).await?;
        engine.launch(&id).await?;
        Outcome::Ok(id)
    };
    let report = launch(&project, "report", "report").await?;
    let observed = engine.observe_project(&project, BOUND).await.map_err(shown)?;
    let plan = Plan::new(&project, slice::from_ref(&web), &[], &observed)?;
    engine.apply_plan(&project, plan, BOUND).await.map_err(shown)?;
    assert_matches!(engine.container(&report).await?, Some(held) if is_running(&held));
    let owner = ConflictOwner::ForeignEndpoint(launch(&holder(project.clone()), "export", label).await?);
    let refused = refusal(engine.converge(&web).await)?;
    assert_matches!(refused, DockerError::Conflict(conflicts) if conflicts == nev![Conflict { name: project.network().name, owner }]);
    Ok(())
}

#[tokio::test]
async fn allocation_errors_identify_ports_held_by_containers_or_processes() -> Outcome<()> {
    let (engine, project, listener) = (engine()?, project("ports")?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?);
    let publishing = |name: &str, port: &str| with_settings(echoing(&project, name), json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": port }] } } }));
    let holder = engine.converge(&publishing("holder", "")?).await.map_err(shown)?;
    for (name, taken) in [("beside-container", port(&engine, &holder).await?), ("beside-process", listener.local_addr()?.port())] {
        let refused = refusal(engine.converge(&publishing(name, &taken.to_string())?).await)?;
        assert_matches!(refused, DockerError::PortAllocated { port, .. } if port.get() == taken, "{name}");
    }
    Ok(())
}
