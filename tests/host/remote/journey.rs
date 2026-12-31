use core::net::Ipv4Addr;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Environment, Process, ProcessRun, Ready, app, daemon, image, place, postgres};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_faults::Failpoint;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::BUSYBOX;
use crate::support::deployment::{Deployment, eventually};
use crate::support::machines::Machine;
use crate::support::programs::{httpd, kill_on_stop};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "example.org";

const MIGRATION: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table greeting as select 'migrated' as word""#;

const READER: &str = r#"exec /nix/store/*-perl-5*[0-9]/bin/perl -MIO::Socket::INET -e '
    my $listener = IO::Socket::INET->new(LocalPort => 8080, Listen => 16, ReuseAddr => 1) or die $!;
    while (my $client = $listener->accept) {
        while (<$client>) { last if /^\r?\n$/ }
        my $page = $client->sockhost . " " . `psql "\$ZIRBANA_DB_POOL_URL" -XAtc "select word from greeting"`;
        my $status = $? ? "503 Service Unavailable" : "200 OK";
        print $client "HTTP/1.1 $status\r\nConnection: close\r\nContent-Length: ", length($page), "\r\n\r\n", $page;
        close $client;
    }'"#;

async fn answers(web: &Machine, copies: [Ipv4Addr; 2]) -> Outcome {
    let expected = BTreeSet::from(copies.map(|address| format!("{address} migrated\n")));
    let pages = eventually(async || {
        let pages = join_all([web.served(HOST), web.served(HOST)]).await.into_iter().collect::<Result<BTreeSet<_>, _>>()?;
        (pages == expected || !pages.is_subset(&expected)).then(|| pages.clone()).ok_or_else(|| format!("two visitors reach one copy alone: {pages:?}").into())
    });
    assert_eq!(pages.await?, expected, "every page comes from a copy of the routed app");
    Ok(())
}

fn copy(app: &App, number: u8) -> Outcome<Address> { Ok(format!("{}/replica:{number}", app.select("serve").address()).parse()?) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_whole_backend_starts_on_a_new_machine_rests_until_it_changes_and_answers_from_new_addresses() -> Outcome {
    let shop = Deployment::bare("journey").await?;
    let [web] = &shop.machines;
    let reader = app("web", image(ServiceEngine::Postgres.image().to_string()))
        .resources("db", postgres())
        .processes("serve", Process::new().entry(["sh", "-c", READER]).port(8080).keep(kill_on_stop().ready(Ready::http("/"))))
        .processes("migrate", Process::new().entry(["sh", "-c", MIGRATION]).run(ProcessRun::release()));
    let notes = app("notes", image(BUSYBOX)).processes("serve", httpd("notes"));
    let production = shop.serving(reader.select("serve"), web).daemons(daemon("agent", ["tail", "-f", "/dev/null"]));
    shop.declare(&shop.backend().apps([&reader, &notes]).environments(production))?;
    shop.converge().await?;

    let agent = || web.exec(&["systemctl", "show", "--property=ActiveState,MainPID", &format!("{}agent.service", service_prefix(&shop.project))]);
    let (running, supervised) = (web.components().await?, agent()?);
    assert!(supervised.contains("ActiveState=active"), "{supervised}");
    let copies = [copy(&reader, 1)?, copy(&reader, 2)?, copy(&notes, 1)?];
    let [first, second, notes] = copies.try_map(|copy| running.get(&copy).cloned().ok_or_else(|| format!("{copy} is missing: {running:?}")))?;
    let network = shop.project.network().name;
    let address = async |copy: &str| -> Outcome<Ipv4Addr> {
        let attached = web.docker.api().inspect_container(copy, None).await?.network_settings.and_then(|settings| settings.networks?.remove(&network)?.ip_address);
        Ok(attached.ok_or_else(|| format!("{copy} has no address on {network}"))?.parse()?)
    };
    let addresses = async || -> Outcome<[Ipv4Addr; 3]> { Ok([address(&first).await?, address(&second).await?, address(&notes).await?]) };
    let [one, other, beside] = addresses().await?;
    answers(web, [one, other]).await?;

    let writes = Arc::new(Mutex::new(Vec::new()));
    let written = Arc::clone(&writes);
    let docker = web.intercept(&Failpoint::off(), move |method, uri| {
        let path = uri.path();
        let is_in_a_container = path.contains("/containers/") && !path.ends_with("/containers/create");
        if !(method.is_safe() || is_in_a_container || path.contains("/exec/")) {
            written.lock().push(format!("{method} {uri}"));
        }
        false
    })?;
    let ((), events) = web.changes(shop.converge()).await?;
    drop(docker);
    assert_eq!(events, Vec::<String>::new(), "a second apply changes no container");
    assert_eq!(*writes.lock(), Vec::<String>::new(), "a second apply makes no helper, image, network or volume");
    assert_eq!(agent()?, supervised, "a second apply leaves the daemon alone");

    let mut copies = [(one, &first), (other, &second), (beside, &notes)];
    copies.sort_unstable();
    join_all(copies.map(|(_, copy)| web.docker.stop(copy))).await.into_iter().collect::<Result<(), _>>()?;
    copies.rotate_left(1);
    for (_, copy) in copies {
        web.docker.launch(copy).await?;
    }
    let [moved, moved_other, taken] = addresses().await?;
    assert!(moved != one && moved_other != other && [one, other].contains(&taken), "another app has to take an address of the routed one, and it has {taken} after {copies:?}");
    answers(web, [moved, moved_other]).await
}

#[tokio::test]
async fn the_proxy_leaves_with_the_last_route_and_the_port_of_an_app_still_answers_when_its_count_falls() -> Outcome {
    let (shop, page) = (Deployment::start("fewer").await?, app("web", image(BUSYBOX)).processes("serve", httpd("page").port(8080)));
    let [web] = &shop.machines;
    let deploy = async |environment: Environment| -> Outcome {
        shop.declare(&shop.backend().apps(&page).environments(environment))?;
        shop.converge().await
    };
    let placed = |replicas: u16| shop.production().place(place(&page).on(web).replicas(replicas));
    let dial = || web.exec(&["timeout", "5", "bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/8080"]);
    deploy(placed(2)).await?;
    let mut copies = web.components().await?;
    dial()?;

    deploy(placed(1)).await?;
    let first = copy(&page, 1)?;
    copies.retain(|address, _| *address == first);
    assert_eq!(web.components().await?, copies, "the first of both copies runs on alone, in the container it had");
    dial()?;

    deploy(shop.serving(&page, web)).await?;
    let mut routed = web.components().await?;
    let proxy = routed.remove(&"ingress".parse()?);
    assert_eq!((proxy.is_some(), web.volumes().await?.len()), (true, 1), "a proxy with a volume of its own serves the route");

    deploy(placed(2)).await?;
    assert_eq!((web.components().await?, web.volumes().await?), (routed, BTreeSet::new()), "both copies run on without the proxy, in the containers they had");
    Ok(())
}
