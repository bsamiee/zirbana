use core::{cell::RefCell, iter, net::Ipv4Addr, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::{net::TcpListener, sync::Arc};

use bollard::models::{EndpointSettings, HostConfig, NetworkingConfig, RestartPolicyNameEnum};
use nonempty_collections::nev;
use rstest::rstest;
use tokio::{io::AsyncReadExt, time::timeout};
use zirbana_docker::containers::health::Probe;
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, Label, Project, SharedNetwork};
use zirbana_docker_tests::{Call, Object, docker, own};
use zirbana_faults::{Failpoint, Fault};

use super::{ENDING, Outcome, PORT, Shop, at_each_write, check, on, publishing, restarting, shell};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[tokio::test]
async fn a_drain_ends_with_the_last_client_from_outside_and_a_stop_outwaits_nobody_past_its_limit() -> Outcome<()> {
    let shop = Shop::open("connections")?;
    let id = shop.install(&ContainerSpec { drain: 20 * ENDING, ..shop.service("web", None, publishing(None)) }).await?;
    let mut own = shop.commands(&id).open(shell(&format!("(echo; sleep 600) | nc 127.0.0.1 {PORT}"))).await?;
    timeout(ENDING, own.read_u8()).await??;
    let (running, network) = (shop.container(&id).await?.ok_or("the server is gone")?, shop.project.network().name);
    assert_eq!(shop.drain(&id, Duration::ZERO).await?, BTreeSet::new(), "a program of the container is no client");
    assert_eq!(shop.drain_network(&running, &network, Duration::ZERO).await?, BTreeSet::new(), "nor is it a peer on the network");

    let leaving = shop.client(&id).await?;
    let connected = shop.drain(&id, Duration::ZERO).await?;
    assert_eq!(connected.iter().map(|connection| (connection.port, connection.peer.ip().is_loopback())).collect::<Vec<_>>(), [(PORT, false)], "{connected:?}");
    assert_eq!(shop.drain_network(&running, &network, Duration::ZERO).await?, connected.iter().map(|connection| connection.peer).collect(), "peers on the network");
    assert_eq!(shop.drain(&id, Duration::from_secs(1)).await?, connected, "a client that outlasts the drain");
    drop(leaving);
    assert_eq!(timeout(ENDING, shop.drain(&id, 4 * ENDING)).await??, BTreeSet::new(), "the last client left");

    let _staying = shop.client(&id).await?;
    timeout(ENDING, shop.drain_and_stop(&id, Duration::from_secs(1))).await??;
    assert_eq!(shop.container(&id).await?.map(|web| web.is_running()), Some(false));
    assert_eq!(timeout(ENDING, shop.drain(&id, 4 * ENDING)).await??, BTreeSet::new(), "a stopped container has no clients");
    Ok(())
}

#[rstest]
#[case::and_ends_by_itself("trap 'exit 3' TERM", 20 * ENDING, false, 3)]
#[case::until_nobody_uses_it("trap '' TERM", 20 * ENDING, true, 137)]
#[case::until_its_limit("trap '' TERM", Duration::from_secs(1), false, 137)]
#[tokio::test]
async fn a_proxy_that_is_terminated_finishes_its_open_requests(#[case] trap: &str, #[case] within: Duration, #[case] is_idle: bool, #[case] status: u32) -> Outcome<()> {
    let shop = Shop::open("termination")?;
    let proxy = shop.program("proxy", &format!("{trap}; touch /tmp/serving; while :; do sleep 0.1; done"), HostConfig::default());
    let id = shop.install(&ContainerSpec { probe: Probe { check: Some(check("test -e /tmp/serving")), within: ENDING, .. }, ..proxy }).await?;
    timeout(ENDING, shop.terminate(&id, within, async || is_idle)).await??;
    assert_eq!(shop.container(&id).await?.and_then(|proxy| Some(proxy.exit()?.status)), Some(status));
    Ok(())
}

#[rstest]
#[case::on_its_network(None, false)]
#[case::beside_another_network(Some("reports"), false)]
#[case::whose_port_somebody_takes(None, true)]
#[tokio::test]
async fn a_container_that_leaves_and_returns_answers_to_its_name_wherever_that_was_interrupted(#[case] beside: Option<&str>, #[case] loses_port: bool) -> Outcome<()> {
    at_each_write(Fault::CrashAfter, async |point: &Arc<Failpoint>| {
        let shop = Shop::open("connections")?;
        let network = shop.project.network().name;
        let named = |name: &str, alias: Option<&str>, beside: Option<&str>| {
            let endpoint = EndpointSettings { aliases: alias.map(|alias| vec![alias.to_owned()]), ..EndpointSettings::default() };
            let others = beside.map(|other| (format!("{network}.{other}"), EndpointSettings::default()));
            let mut spec = on(shop.echoing(name), publishing(None));
            spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(iter::once((network.clone(), endpoint)).chain(others).collect()) });
            spec
        };
        let neighbor = shop.install(&named("neighbor", None, None)).await?;
        let web = shop.install(&named("web", Some("shop"), beside)).await?;
        let (drawn, taken, restart) = (shop.port(&web).await?, RefCell::new(None), restarting(RestartPolicyNameEnum::UNLESS_STOPPED).restart_policy);

        let cut = shop.cut(point, Call::is_write)?;
        let returning = async {
            cut.drain_and_stop(&web, ENDING).await?;
            taken.replace(loses_port.then(|| TcpListener::bind((Ipv4Addr::LOCALHOST, drawn))).transpose()?);
            Outcome::Ok(cut.start_again(&web, restart.as_ref(), ENDING).await?)
        };
        drop(cut.run(returning).await?);
        let is_taken = taken.borrow().is_some();
        let (container, refusal) = shop.start_again(&web, restart.as_ref(), ENDING).await.map_err(|failure| format!("after {point}: {failure:?}"))?;
        assert_eq!((refusal, container.id == web, shop.port(&container.id).await? == drawn), (None, !is_taken, !is_taken), "the container and its port after {point}");
        timeout(ENDING, shop.commands(&neighbor).exec(shell(&format!("until nc -z -w 1 shop {PORT}; do sleep 0.1; done")))).await.map_err(|_| format!("no answer by name after {point}"))??;
        let policy = shop.container(&container.id).await?.and_then(|web| web.inspection.host_config?.restart_policy?.name);
        assert_eq!(policy, Some(RestartPolicyNameEnum::UNLESS_STOPPED), "its restart policy after {point}");

        let current = shop.current(&web).await?.map(|current| current.id);
        assert_eq!(current.as_ref(), Some(&container.id), "who learns the container that runs in place of {web}");
        let held = shop.summaries().await?.into_iter().filter_map(|held| held.id).collect::<BTreeSet<_>>();
        assert_eq!(held, BTreeSet::from([neighbor, container.id]), "containers after {point}");
        let begun = HashMap::from([("label".to_owned(), vec![shop.project.namespace.key(Label::Endpoint)])]);
        assert_eq!(shop.volume_inventory(begun).await?.0, [], "changes of networks that nobody finished after {point}");
        Ok(())
    })
    .await
}

// --- [NETWORKS_AND_PORTS]

#[tokio::test]
async fn running_containers_of_two_projects_join_and_leave_the_network_one_shares_with_the_other() -> Outcome<()> {
    let shop = Shop::open("sharing")?;
    let reports = shop.of(&Project { name: "reports".to_owned(), ..shop.project.clone() });
    own(None, &[Object::Labelled(&reports.project.namespace.key(Label::Project), &reports.project.name)])?;
    let shared = SharedNetwork { owner: shop.project.name.clone(), peer: reports.project.name.clone() };
    let serving = |shop: &Shop, name| shop.service(name, None, HostConfig::default());
    let (server, private, reader) = (serving(&shop, "server"), serving(&shop, "private"), serving(&reports, "reader"));
    shop.install(&private).await?;
    let ids = [shop.install(&server).await?, reports.install(&reader).await?];
    let reached = || [&server, &private].map(|spec| docker(&["exec", &ids[1], "nc", "-z", "-w", "2", &spec.name, &PORT.to_string()], "").is_ok());
    let sharing = [(&server, &shop), (&reader, &reports)].map(|(spec, shop)| spec.clone().sharing(&shop.project, [shared.clone()]));
    for ([served, reading], want) in [(&sharing, [true, false]), (&sharing, [true, false]), (&[server.clone(), reader.clone()], [false, false])] {
        assert_eq!([shop.install(served).await?, reports.install(reading).await?], ids);
        assert_eq!(reached(), want, "{:?}", served.shared);
    }
    shop.converge(&Desired { containers: vec![nev![server], nev![private]], .. }).await?;
    assert_eq!(shop.network(&shared.name(&shop.project.namespace)).await?, None, "the shared network after both left it");
    Ok(())
}

#[tokio::test]
async fn a_taken_port_is_named_and_one_that_nobody_chose_stays_until_somebody_takes_it() -> Outcome<()> {
    let (shop, listener) = (Shop::open("ports")?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?);
    let holding = on(shop.echoing("holder"), publishing(None));
    let holder = shop.install(&holding).await?;
    let drawn = shop.port(&holder).await?;
    for (name, taken) in [("beside-container", drawn), ("beside-process", listener.local_addr()?.port())] {
        let refused = shop.install(&on(shop.echoing(name), publishing(Some(taken)))).await.err().ok_or("two servers got one port")?;
        assert_eq!(refused.allocated_port().map(u16::from), Some(taken), "{name}: {refused:?}");
    }

    shop.stop(&holder).await?;
    assert!(shop.occupied_ports().await?.iter().any(|port| port.get() == drawn), "port {drawn} of the stopped container is free for others");
    assert_eq!((shop.install(&holding).await?, shop.port(&holder).await?), (holder.clone(), drawn), "the container keeps the port nobody chose");
    shop.stop(&holder).await?;
    let _program = TcpListener::bind((Ipv4Addr::LOCALHOST, drawn))?;
    let moved = shop.install(&holding).await?;
    assert_ne!(shop.port(&moved).await?, drawn, "a container that chose no port starts again on another one");
    Ok(())
}
