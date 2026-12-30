use core::error::Error;
use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use itertools::Itertools;
use serde_json::json;
use zirbana::reference::Address;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_faults::Failpoint;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, answering, app, eventually, unrouted};
use crate::support::machines::Machine;

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "example.org";

const SERVE: &str = "app:web/process:serve";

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

async fn answers(web: &Machine, copies: [Ipv4Addr; 2]) -> Result<(), Box<dyn Error>> {
    let expected = BTreeSet::from(copies.map(|address| format!("{address} migrated\n")));
    let pages = eventually(async || {
        let pages = join_all([web.served(HOST), web.served(HOST)]).await.into_iter().collect::<Result<BTreeSet<_>, _>>()?;
        (pages == expected || !pages.is_subset(&expected)).then(|| pages.clone()).ok_or_else(|| format!("two visitors reach one copy alone: {pages:?}").into())
    });
    assert_eq!(pages.await?, expected, "every page comes from a copy of the routed app");
    Ok(())
}

fn first_of(running: BTreeMap<Address, String>) -> Result<BTreeMap<Address, String>, Box<dyn Error>> {
    let first = format!("{SERVE}/replica:1").parse::<Address>()?;
    Ok(running.into_iter().filter(|(address, _)| *address == first).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_whole_backend_starts_on_a_new_machine_rests_until_it_changes_and_answers_from_new_addresses() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::bare("journey").await?;
    let [web] = &shop.machines;
    let processes = json!({
        "serve": { "entry": ["sh", "-c", READER], "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "signal": "KILL" } } },
        "migrate": { "entry": ["sh", "-c", MIGRATION], "run": "release" }
    });
    let reader = json!({ "id": "app:web", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": {} } }, "processes": processes });
    let apps = json!([reader, app("notes", &json!({}), &json!({ "serve": unrouted("notes") }))]);
    let daemon = json!({ "daemons": [{ "id": "daemon:agent", "command": ["tail", "-f", "/dev/null"] }] });
    shop.define(&apps, &with(shop.routed(SERVE), &daemon))?;
    shop.converge().await?;

    let agent = || web.exec(&["systemctl", "show", "--property=ActiveState,MainPID", &format!("{}agent.service", service_prefix(&shop.project))]);
    let (running, supervised) = (web.components().await?, agent()?);
    assert!(supervised.contains("ActiveState=active"), "{supervised}");
    let copies = ["app:web/process:serve/replica:1", "app:web/process:serve/replica:2", "app:notes/process:serve/replica:1"].iter();
    let copies = copies.filter_map(|copy| running.get(&copy.parse::<Address>().ok()?).cloned()).collect_array();
    let [first, second, notes] = copies.ok_or_else(|| format!("a copy is missing: {running:?}"))?;
    let network = shop.project.network().name;
    let address = async |copy: &str| -> Result<Ipv4Addr, Box<dyn Error>> {
        let attached = web.docker.api().inspect_container(copy, None).await?.network_settings.and_then(|settings| settings.networks?.remove(&network)?.ip_address);
        Ok(attached.ok_or_else(|| format!("{copy} has no address on {network}"))?.parse()?)
    };
    let addresses = async || -> Result<[Ipv4Addr; 3], Box<dyn Error>> { Ok([address(&first).await?, address(&second).await?, address(&notes).await?]) };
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
async fn the_proxy_and_its_certificates_leave_with_the_last_route() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("unrouted").await?;
    let [web] = &shop.machines;
    let define = |environment| shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]), &environment);
    define(shop.routed(SERVE))?;
    shop.converge().await?;
    let running = web.components().await?;
    let is_proxied = running.contains_key(&"ingress".parse::<Address>()?);
    assert_eq!((is_proxied, web.volumes().await?.len()), (true, 1), "a proxy with a volume of its own serves the route");

    define(json!({}))?;
    shop.converge().await?;
    let left = web.components().await?;
    assert_eq!((left, web.volumes().await?), (first_of(running)?, BTreeSet::new()), "the first of both copies runs on alone, in the container it had");
    Ok(())
}

#[tokio::test]
async fn the_port_of_an_app_still_answers_when_its_count_falls() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("fewer").await?;
    let [web] = &shop.machines;
    let define = |replicas: usize| {
        let place = json!([{ "workload": SERVE, "on": "machine:web", "replicas": replicas }]);
        shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]), &json!({ "place": place }))
    };
    let dial = || web.exec(&["timeout", "5", "bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/8080"]);
    define(2)?;
    shop.converge().await?;
    let running = web.components().await?;
    dial()?;

    define(1)?;
    shop.converge().await?;
    assert_eq!(web.components().await?, first_of(running)?, "the first of both copies runs on alone, in the container it had");
    dial()?;
    Ok(())
}
