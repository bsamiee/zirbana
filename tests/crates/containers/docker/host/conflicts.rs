use core::{assert_matches, net::Ipv4Addr, slice};
use std::net::TcpListener;

use itertools::Itertools;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use zirbana_docker::containers::{is_running, temporary::IMAGES};
use zirbana_docker::{Conflict, ConflictOwner, DockerError, Label, Owner, Project, projects::plan::Plan};
use zirbana_docker_tests::{Object, docker, own};

use crate::{BOUND, Outcome, echoing, engine, mounted_web, port, project, refusal, shown, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn all_foreign_name_conflicts_are_reported_before_any_changes() -> Outcome<()> {
    let (engine, project) = (engine()?, project("conflicts")?);
    let (network, data, web) = (project.network().name, project.container_name("data"), project.container_name("web"));
    own(None, &[network.as_str(), &data, &web].map(Object::Named))?;
    docker(&["network", "create", &network], "")?;
    docker(&["volume", "create", &data], "")?;
    docker(&["create", "--name", &web, &IMAGES.curl.reference], "")?;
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
