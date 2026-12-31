use core::cell::Cell;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::TryFutureExt;
use futures::future::join_all;
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use zirbana_k3s::Members;
use zirbana_k3s_tests::{Hosts, NEWER, OLDER, converge, policy, tokens};
use zirbana_kubernetes::program::{Exposure, Listener, Program};
use zirbana_kubernetes_tests::{deadline, get_page, project, start, web};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn visitors_are_answered_while_three_servers_move_to_the_next_minor_release() -> Result<(), Box<dyn Error + Send + Sync>> {
    const SERVERS: [&str; 3] = ["a", "b", "c"];
    let (hosts, policy) = (Hosts::launch(SERVERS, &[OLDER, NEWER]).await?, policy());
    let (current, next) = (hosts.topology(&SERVERS, OLDER, None)?, hosts.topology(&SERVERS, NEWER, None)?);
    let members = Members { topology: &current, tokens: &tokens("first")?, machines: &hosts.machines, policy: &policy, .. };
    converge(members).await?;

    let cluster = members.connect().await?;
    let namespace = cluster.namespace("shop", project("shop")?);
    namespace.create(deadline()).await?;
    let (version, program) = (namespace.version("web", "r1"), web(&hosts.busybox("a")?, "page"));
    let listener = program.listener.map(|listener| Listener { exposure: Exposure::Nodes, drain: Duration::from_secs(5), ..listener });
    start(&version, version.workload(&Program { listener, ..program }), 3).await?;
    let entrances = version.backends().await?.ok_or("the version has no service")?.nodes;
    let silent = async || {
        let visits = entrances.iter().flat_map(|(node, sockets)| sockets.iter().map(move |socket| (node, *socket)));
        let visits = visits.map(async |(node, socket)| {
            let page = timeout(Duration::from_secs(2), TcpStream::connect(socket).and_then(get_page)).await;
            (node.clone(), matches!(page, Ok(Ok(page)) if page == "page"))
        });
        join_all(visits).await.into_iter().filter(|(_, is_answered)| !is_answered).map(|(node, _)| node).collect::<BTreeSet<_>>()
    };
    let ready = async {
        while !silent().await.is_empty() {
            sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(Duration::from_secs(30), ready).await?;

    let is_upgraded = Cell::new(false);
    let upgrading = async {
        let upgraded = converge(Members { topology: &next, ..members }).await;
        is_upgraded.set(true);
        upgraded
    };
    let visiting = async {
        let mut rounds = Vec::new();
        while !is_upgraded.get() {
            rounds.push(silent().await);
            sleep(Duration::from_millis(100)).await;
        }
        rounds
    };
    let (upgraded, rounds) = tokio::join!(upgrading, visiting);
    upgraded?;
    let outages = rounds.into_iter().filter(|silent| silent.len() > 1).collect::<Vec<_>>();
    assert_eq!(outages, Vec::<BTreeSet<_>>::new(), "at most the server in its turn may miss a visitor");

    let nodes = cluster.nodes().await?.into_iter().map(|node| (node.name, node.system.kubelet_version, node.is_schedulable)).collect::<Vec<_>>();
    assert_eq!(nodes, SERVERS.map(|server| (server.to_owned(), NEWER.to_string(), true)));
    assert_eq!(version.observe().await?.map(|rollout| rollout.available), Some(3));
    Ok(())
}
