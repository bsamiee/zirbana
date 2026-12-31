use core::{cell::RefCell, iter, net::Ipv4Addr, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bollard::models::{RestartPolicy, RestartPolicyNameEnum};
use futures::future::OptionFuture;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::timeout;
use zirbana_docker::{ContainerSpec, Label, containers::health::Returned};
use zirbana_faults::{Failpoint, Fault};

use super::{ENDING, Outcome, PORT, at_each_write, client, cut, echoing, port, printing, project, published, run_program, shell, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_drain_ends_with_the_last_client_from_outside_and_a_stop_outwaits_nobody_past_its_limit() -> Outcome<()> {
    let engine = project("connections")?;
    let web = with_settings(ContainerSpec { drain: 20 * ENDING, ..echoing(&engine.project, "web") }, json!({ "HostConfig": { "PortBindings": published() } }))?;
    let id = engine.install(&web).await?;
    assert_eq!(engine.tcp_peers(&id).await?, BTreeSet::new(), "nobody is connected");

    let _own = printing(&engine, &id, &format!("(echo; sleep 600) | nc 127.0.0.1 {PORT}")).await?;
    let peers = engine.tcp_peers(&id).await?;
    assert!(peers.len() == 2 && peers.iter().all(|peer| peer.ip().is_loopback()) && peers.iter().any(|peer| peer.port() == PORT.get()), "both ends inside the container: {peers:?}");
    assert_eq!(engine.connections(&id).await?, BTreeSet::new(), "a program of the container is no client");

    let leaving = client(&engine, &id).await?;
    let connected = engine.connections(&id).await?;
    assert_eq!(connected.iter().map(|connection| (connection.port, connection.peer.ip().is_loopback())).collect::<Vec<_>>(), [(PORT, false)], "{connected:?}");
    assert_eq!(engine.drain(&id, Duration::from_secs(1)).await?, connected, "a client that outlasts the drain");
    drop(leaving);
    assert_eq!(timeout(ENDING, engine.drain(&id, 4 * ENDING)).await??, BTreeSet::new(), "the last client left");

    let _staying = client(&engine, &id).await?;
    timeout(ENDING, engine.drain_and_stop(&id, Duration::from_secs(1))).await??;
    assert_eq!(engine.container(&id).await?.map(|web| web.is_running()), Some(false));
    assert_eq!(timeout(ENDING, engine.drain(&id, 4 * ENDING)).await??, BTreeSet::new(), "a stopped container has no clients");
    Ok(())
}

#[rstest]
#[case::on_its_network(None, false)]
#[case::beside_another_network(Some("reports"), false)]
#[case::whose_port_somebody_takes(None, true)]
#[tokio::test]
async fn a_container_that_leaves_and_returns_answers_to_its_name_wherever_that_was_interrupted(#[case] beside: Option<&str>, #[case] loses_port: bool) -> Outcome<()> {
    at_each_write(Fault::CrashAfter, async |point: &Arc<Failpoint>| {
        let engine = project("connections")?;
        let network = engine.project.network().name;
        let named = |name: &str, aliases: &[&str], beside: Option<&str>| {
            let others = beside.map(|other| (format!("{network}.{other}"), json!({})));
            let endpoints = iter::once((network.clone(), json!({ "Aliases": aliases }))).chain(others).collect::<Value>();
            with_settings(echoing(&engine.project, name), json!({ "NetworkingConfig": { "EndpointsConfig": endpoints }, "HostConfig": { "PortBindings": published() } }))
        };
        let neighbor = engine.install(&named("neighbor", &[], None)?).await?;
        let web = engine.install(&named("web", &["shop"], beside)?).await?;
        let (drawn, taken) = (port(&engine, &web).await?, RefCell::new(None));
        let restart = RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() };

        let (docker, _wire) = cut(&engine, point)?;
        let returning = async {
            docker.drain_and_stop(&web, ENDING).await?;
            let program = OptionFuture::from(loses_port.then(|| TcpListener::bind((Ipv4Addr::LOCALHOST, drawn)))).await.transpose()?;
            taken.replace(program);
            Outcome::Ok(docker.start_again(&web, Some(&restart), ENDING).await?)
        };
        drop(run_program(point, returning).await?);
        let is_taken = taken.borrow().is_some();
        let Returned { container, refusal } = engine.start_again(&web, Some(&restart), ENDING).await.map_err(|failure| format!("after {point}: {failure:?}"))?;
        assert_eq!((refusal, container.id == web, port(&engine, &container.id).await? == drawn), (None, !is_taken, !is_taken), "the container and its port after {point}");
        timeout(ENDING, engine.output(&neighbor, shell(&format!("until nc -z -w 1 shop {PORT}; do sleep 0.1; done")))).await.map_err(|_| format!("no answer by name after {point}"))??;
        let policy = engine.container(&container.id).await?.and_then(|web| web.inspection.host_config?.restart_policy?.name);
        assert_eq!(policy, restart.name, "its restart policy after {point}");

        let current = engine.current(&web).await?.map(|current| current.id);
        assert_eq!(current.as_ref(), Some(&container.id), "who learns the container that runs in place of {web}");
        let held = engine.summaries().await?.into_iter().filter_map(|held| held.id).collect::<BTreeSet<_>>();
        assert_eq!(held, BTreeSet::from([neighbor, container.id]), "containers after {point}");
        let begun = HashMap::from([("label".to_owned(), vec![engine.project.namespace.key(Label::Endpoint)])]);
        assert_eq!(engine.volume_inventory(begun).await?.0, [], "changes of networks that nobody finished after {point}");
        Ok(())
    })
    .await
}
