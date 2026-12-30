use core::{iter, net::Ipv4Addr, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bollard::models::{RestartPolicy, RestartPolicyNameEnum};
use futures::future::OptionFuture;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use zirbana_docker::{ContainerSpec, Label, containers::health::Returned};
use zirbana_faults::{Failpoint, Fault};

use super::{ENDING, Outcome, PORT, at_each_write, cut, echoed, echoing, engine, port, printing, project, run_program, shell, shown, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_drain_ends_with_the_last_client_from_outside_and_names_those_that_stay() -> Outcome<()> {
    let (engine, project) = (engine()?, project("connections")?);
    let web = with_settings(echoing(&project, "web"), json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1" }] } } }))?;
    let id = engine.converge(&web).await.map_err(shown)?;
    assert_eq!(engine.tcp_peers(&id).await?, BTreeSet::new(), "nobody is connected");

    let _own = printing(&engine, &id, &format!("(echo; sleep 600) | nc 127.0.0.1 {PORT}")).await?;
    let peers = engine.tcp_peers(&id).await?;
    assert!(peers.len() == 2 && peers.iter().all(|peer| peer.ip().is_loopback()) && peers.iter().any(|peer| peer.port() == PORT.get()), "both ends inside the container: {peers:?}");
    assert_eq!(engine.connections(&project.namespace, &id).await?, BTreeSet::new(), "a program of the container is no client");

    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port(&engine, &id).await?)).await?;
    echoed(&mut client).await?;
    let connected = engine.connections(&project.namespace, &id).await?;
    assert_eq!(connected.iter().map(|connection| (connection.port, connection.peer.ip().is_loopback())).collect::<Vec<_>>(), [(PORT, false)], "{connected:?}");
    assert_eq!(engine.drain(&project.namespace, &id, Duration::from_secs(1)).await?, connected, "a client that outlasts the drain");
    drop(client);
    assert_eq!(timeout(ENDING, engine.drain(&project.namespace, &id, 4 * ENDING)).await??, BTreeSet::new(), "the last client left");
    engine.stop(&id).await?;
    assert_eq!(timeout(ENDING, engine.drain(&project.namespace, &id, 4 * ENDING)).await??, BTreeSet::new(), "the container stopped");
    Ok(())
}

#[tokio::test]
async fn a_stop_waits_for_open_connections_no_longer_than_its_limit() -> Outcome<()> {
    let (engine, project) = (engine()?, project("connections")?);
    let published = json!({ "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1" }] } } });
    let web = with_settings(ContainerSpec { drain: 20 * ENDING, ..echoing(&project, "web") }, published)?;
    let id = engine.converge(&web).await.map_err(shown)?;
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port(&engine, &id).await?)).await?;
    echoed(&mut client).await?;
    timeout(ENDING, engine.drain_and_stop(&project, &id, Duration::from_secs(1))).await??;
    assert_eq!(engine.container(&id).await?.map(|web| web.is_running()), Some(false));
    Ok(())
}

#[rstest]
#[case::off_its_network(None, 0, true, false)]
#[case::back_without_its_name(None, 1, true, false)]
#[case::stopped(None, 2, false, false)]
#[case::beside_another_network_before_it_leaves(Some("reports"), 0, true, true)]
#[case::off_one_of_two_networks(Some("reports"), 1, true, false)]
#[case::back_on_both_networks(Some("reports"), 2, true, false)]
#[case::stopped_on_both_networks(Some("reports"), 4, false, false)]
#[tokio::test]
async fn a_container_that_left_answers_to_its_name_once_it_starts_again(#[case] beside: Option<&str>, #[case] writes: usize, #[case] runs_on: bool, #[case] is_named: bool) -> Outcome<()> {
    let (engine, project, home) = (engine()?, project("connections")?, TempDir::new_in("/tmp")?);
    let network = project.network().name;
    let joining = |aliases: &[&str], beside: Option<&str>| {
        let others = beside.map(|name| (format!("{network}.{name}"), json!({})));
        json!({ "NetworkingConfig": { "EndpointsConfig": iter::once((network.clone(), json!({ "Aliases": aliases }))).chain(others).collect::<Value>() } })
    };
    let neighbor = engine.converge(&with_settings(echoing(&project, "neighbor"), joining(&[], None))?).await.map_err(shown)?;
    let web = engine.converge(&with_settings(echoing(&project, "web"), joining(&["shop"], beside))?).await.map_err(shown)?;
    let point = Fault::CrashAfter.at(writes);
    let (docker, _wire) = cut(home.path(), &point)?;
    drop(run_program(&point, docker.drain_and_stop(&project, &web, ENDING)).await?);
    assert_eq!((point.is_reached(), engine.container(&web).await?.is_some_and(|left| left.is_running())), (true, runs_on), "where the program died: {point}");
    let answer = engine.output(&neighbor, shell(&format!("nc -z -w 1 shop {PORT}"))).await;
    assert_eq!(answer.is_ok(), is_named, "whether its neighbor reaches it by name after {point}: {answer:?}");

    let restart = RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() };
    assert_eq!(engine.start_again(&project, &web, Some(&restart), ENDING).await?.refusal, None);
    timeout(ENDING, engine.output(&neighbor, shell(&format!("until nc -z -w 1 shop {PORT}; do sleep 0.1; done")))).await.map_err(|_| "its neighbor cannot reach it by name")??;
    let policy = engine.container(&web).await?.and_then(|web| web.inspection.host_config?.restart_policy?.name);
    assert_eq!(policy, restart.name);
    Ok(())
}

#[rstest]
#[case::with_its_port(false)]
#[case::whose_port_somebody_took(true)]
#[tokio::test]
async fn a_start_interrupted_at_any_write_goes_on_with_the_container(#[case] is_taken: bool) -> Outcome<()> {
    at_each_write(Fault::CrashAfter, async |point: &Arc<Failpoint>| {
        let (engine, project, home) = (engine()?, project("connections")?, TempDir::new_in("/tmp")?);
        let joining = |aliases: &[&str]| json!({ "EndpointsConfig": { (project.network().name): { "Aliases": aliases } } });
        let neighbor = engine.converge(&with_settings(echoing(&project, "neighbor"), json!({ "NetworkingConfig": joining(&[]) }))?).await.map_err(shown)?;
        let published = json!({ "NetworkingConfig": joining(&["shop"]), "HostConfig": { "PortBindings": { "80/tcp": [{ "HostIp": "127.0.0.1" }] } } });
        let web = engine.converge(&with_settings(echoing(&project, "web"), published)?).await.map_err(shown)?;
        let drawn = port(&engine, &web).await?;
        engine.drain_and_stop(&project, &web, ENDING).await?;
        let _taken = OptionFuture::from(is_taken.then(|| TcpListener::bind((Ipv4Addr::LOCALHOST, drawn)))).await.transpose()?;

        let (docker, _wire) = cut(home.path(), point)?;
        drop(run_program(point, docker.start_again(&project, &web, None, ENDING)).await?);
        let Returned { container, refusal } = engine.start_again(&project, &web, None, ENDING).await.map_err(|failure| format!("after {point}: {failure:?}"))?;
        assert_eq!((refusal, container.id == web, port(&engine, &container.id).await? == drawn), (None, !is_taken, !is_taken), "the container and its port after {point}");
        timeout(ENDING, engine.output(&neighbor, shell(&format!("until nc -z -w 1 shop {PORT}; do sleep 0.1; done")))).await.map_err(|_| format!("no answer by name after {point}"))??;

        let renewed = engine.renewed(&project, &web).await?.map(|current| current.id);
        assert_eq!(renewed, is_taken.then(|| container.id.clone()), "who learns the container that runs in place of {web}");
        let held = engine.project_containers(&project).await?.into_iter().filter_map(|held| held.id).collect::<BTreeSet<_>>();
        assert_eq!(held, BTreeSet::from([neighbor, container.id]), "containers after {point}");
        let begun = HashMap::from([("label".to_owned(), vec![project.namespace.key(Label::Endpoint)])]);
        assert_eq!(engine.volume_inventory(begun).await?.0, [], "changes of networks that nobody finished after {point}");
        Ok(())
    })
    .await
}
