use std::collections::BTreeSet;

use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Environment, Process, ProcessRun, Ready, app, image, place, postgres};
use zirbana_docker_tests::Call;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::deployment::{Deployment, HOST};
use crate::support::fixtures::eventually;
use crate::support::programs::{idle_daemon, kill_on_stop, site};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_whole_backend_starts_on_a_new_machine_rests_until_it_changes_and_answers_from_new_addresses() -> Outcome {
    const MIGRATION: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table greeting as select 'migrated' as word""#;
    const READER: &str = r#"exec /nix/store/*-perl-5*[0-9]/bin/perl -MIO::Socket::INET -e '
    my $listener = IO::Socket::INET->new(LocalPort => 8080, Listen => 16, ReuseAddr => 1) or die $!;
    while (my $client = $listener->accept) {
        while (<$client>) { last if /^\r?\n$/ }
        my $page = `psql "\$ZIRBANA_DB_POOL_URL" -XAtc "select word from greeting"`;
        my $status = $? ? "503 Service Unavailable" : "200 OK";
        print $client "HTTP/1.1 $status\r\nConnection: close\r\nContent-Length: ", length($page), "\r\n\r\n", $page;
        close $client;
    }'"#;
    const MOVE: &str = r#"addresses() { docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$@"; }
        image=$(docker inspect --format '{{.Image}}' "$1")
        former=$(addresses "$@")
        docker stop "$@"
        for copy do docker run --detach --network "$0" --entrypoint sleep "$image" infinity; done
        docker start "$@"
        ! addresses "$@" | grep -Fx "$former""#;
    let shop = Deployment::bare("journey").await?;
    let [web] = &shop.machines;
    let reader = app("web", image(ServiceEngine::Postgres.image().to_string()))
        .resources("db", postgres())
        .processes("serve", Process::new().entry(["sh", "-c", READER]).port(8080).keep(kill_on_stop().ready(Ready::http("/"))))
        .processes("migrate", Process::new().entry(["sh", "-c", MIGRATION]).run(ProcessRun::release()));
    shop.deploy(&shop.backend().apps(&reader).environments(shop.serving(&reader.select("serve"), web).daemons(idle_daemon("agent")))).await?;
    let answers = async || -> Outcome { Ok((web.served(HOST).await? == "migrated\n").ok_or("a visitor gets another page")?) };
    answers().await?;

    let agent = || web.state_of(&shop.unit("agent"), "MainPID");
    let supervised = agent()?;
    assert_ne!(supervised, "0", "the daemon runs");
    let asks_inside = |call: &Call| call.is_exec() || matches!(call, Call::Other { path, .. } if path.starts_with("/exec/"));
    let (_docker, writes) = web.record(move |call| call.is_write() && !asks_inside(call))?;
    let ((), events) = web.changes(shop.converge()).await?;
    assert_eq!((events, agent()?), (Vec::new(), supervised), "a second apply changes no container and no daemon");
    assert_eq!(*writes.lock(), Vec::<Call>::new(), "a second apply makes no helper, image, network or volume");

    let (served, network) = (reader.select("serve").address().parse::<Address>()?, shop.project.network().name);
    let copies = web.components().await?.into_iter().filter(|(component, _)| served.contains(component)).map(|(_, id)| id).collect::<Vec<_>>();
    web.exec(&["sh", "-ec", MOVE, network.as_str()].into_iter().chain(copies.iter().map(String::as_str)).collect::<Vec<_>>())?;
    eventually(answers).await.map_err(|failure| format!("others have the addresses at which {copies:?} answered: {failure}").into())
}

#[tokio::test]
async fn the_proxy_leaves_with_the_last_route_and_the_port_of_an_app_still_answers_when_its_count_falls() -> Outcome {
    let (shop, page) = (Deployment::start("fewer").await?, site("web", "page"));
    let [web] = &shop.machines;
    let deploy = async |environment: Environment| shop.deploy(&shop.backend().apps(&page).environments(environment)).await;
    let placed = |replicas: u16| shop.production().place(place(&page).on(web).replicas(replicas));
    deploy(placed(2)).await?;
    let mut copies = web.components().await?;
    assert!(web.reaches("127.0.0.1:8080"), "nobody answers at the port of the app");

    deploy(placed(1)).await?;
    let first = format!("{}/replica:1", page.select("web").address()).parse::<Address>()?;
    copies.retain(|address, _| *address == first);
    assert_eq!(web.components().await?, copies, "the first of both copies runs on alone, in the container it had");
    assert!(web.reaches("127.0.0.1:8080"), "nobody answers at the port of the app once a copy has left");

    deploy(shop.serving(&page.select("web"), web)).await?;
    let mut routed = web.components().await?;
    let proxy = routed.remove(&"ingress".parse()?);
    assert_eq!((proxy.is_some(), web.volumes().await?.len()), (true, 1), "a proxy with a volume of its own serves the route");

    deploy(placed(2)).await?;
    assert_eq!((web.components().await?, web.volumes().await?), (routed, BTreeSet::new()), "both copies run on without the proxy, in the containers they had");
    Ok(())
}
