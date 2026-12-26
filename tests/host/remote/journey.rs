use core::error::Error;
use core::future::ready;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, TryStreamExt};
use hyper::Method;
use itertools::Itertools;
use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana::reference::ProcessReference;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_docker::containers::helpers::HelperContainer;
use zirbana_faults::Line;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::machine::{Machine, app, with};
use crate::support::{BUSYBOX, Report};

// --- [VALUES] --------------------------------------------------------------------------

const MIGRATION: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table greeting as select 'migrated' as word""#;
const READER: &str = r#"exec /nix/store/*-perl-5*[0-9]/bin/perl -MIO::Socket::INET -e '
    my $listener = IO::Socket::INET->new(LocalPort => 8080, Listen => 16, ReuseAddr => 1) or die $!;
    while (my $client = $listener->accept) {
        while (<$client>) { last if /^\r?\n$/ }
        my ($local, $peer) = ($client->sockhost, $client->peerhost);
        my $page = "$local " . `psql "\$ZIRBANA_DB_POOL_URL" -XAtc "select word from greeting"`;
        my $status = $? ? "503 Service Unavailable" : "200 OK";
        print $client "HTTP/1.1 $status\r\nConnection: close\r\nContent-Length: ", length($page), "\r\n\r\n", $page;
        close $client;
        print STDERR "$peer $local $status\n";
    }'"#;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_unchanged_deployment_keeps_its_backend_and_its_route_survives_new_container_addresses() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("journey").await?;
    let processes = json!({
        "serve": { "entry": ["sh", "-c", READER], "port": 8080, "keep": { "ready": { "http": "/" } } },
        "migrate": { "entry": ["sh", "-c", MIGRATION], "run": "release" }
    });
    let web = json!({ "id": "app:web", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": {} } }, "processes": processes });
    let process = "app:web/process:serve".parse::<ProcessReference>()?;
    let environment = with(machine.routed(&process.to_string()), &json!({ "daemons": [{ "id": "daemon:agent", "command": ["sleep", "infinity"] }] }));
    machine.define(
        &Value::from(vec![web, app("notes", &json!({}), &json!({ "serve": { "entry": ["httpd", "-f", "-p", "8080"], "keep": { "ready": { "tcp": 8080 }, "stop": { "signal": "KILL" } } } }))]),
        &environment,
    )?;
    let unit = format!("{}agent.service", service_prefix(&machine.project));
    let daemon = || machine.exec(&["systemctl", "show", "--property=ActiveState,MainPID,NRestarts", &unit]);

    let ((), made) = machine.changes(machine.converge()).await?;
    let (running, supervised) = (machine.running().await?, daemon()?);
    let network = machine.project.network().name;
    let alias = process.hostname().to_string();
    let prefix = format!("app.{alias}.");
    let [first, second] = running.iter().filter_map(|(name, id)| name.starts_with(&prefix).then_some(id)).collect_array().ok_or("expected two routed replicas")?;
    let endpoint = async |id: &str| -> Result<_, Box<dyn Error>> {
        let held = machine.docker.api().inspect_container(id, None).await?;
        let attached = held.network_settings.and_then(|settings| settings.networks?.remove(&network)).ok_or_else(|| format!("{id} has no endpoint on {network}"))?;
        Ok((attached.ip_address.ok_or_else(|| format!("{id} has no address on {network}"))?, attached.aliases.unwrap_or_default()))
    };
    let (proxy, _) = endpoint(running.get("ingress.proxy").ok_or("the deployed proxy")?).await?;
    let address = async |id: &str| -> Result<_, Box<dyn Error>> {
        let (ip, aliases) = endpoint(id).await?;
        assert!(aliases.contains(&alias), "{id} must keep the shared process hostname {alias} on {network}: {aliases:?}");
        Ok(ip)
    };
    let pages = async || {
        let responses: [_; 2] = tokio::join!(machine.served("example.org"), machine.served("example.org")).into();
        responses.into_iter().collect::<Result<BTreeSet<_>, _>>()
    };
    let expected = |addresses: &[String; 2]| BTreeSet::from(addresses.each_ref().map(|ip| format!("{ip} migrated\n")));
    let original = [address(first).await?, address(second).await?];
    assert_eq!(pages().await?, expected(&original), "both replicas read the release task's row through the published route");
    assert!(supervised.contains("ActiveState=active"), "{supervised}");
    assert!(running.values().any(|id| made.iter().any(|event| event.starts_with(&format!("start {id}")))), "no start among the events Docker still holds: {made:?}");

    let line = Arc::new(Line::intact());
    let writes = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::clone(&writes);
    machine.through(&line, move |method, uri| {
        let counted = *method != Method::GET && *method != Method::HEAD && !uri.path().contains("/exec/") && (!uri.path().contains("/containers/") || uri.path().ends_with("/containers/create"));
        if counted {
            requests.lock().push(format!("{method} {uri}"));
        }
        counted
    })?;
    let ((), changed) = machine.changes(machine.converge()).await?;
    assert_eq!((&machine.running().await?, daemon()?), (&running, supervised), "a second apply leaves every container and the daemon alone");
    assert_eq!((changed, line.met()), (Vec::new(), 0), "it touches no container of the project, starts no helper and writes no image, network or volume: {:?}", writes.lock());

    let (stopped_first, stopped_second) = tokio::join!(machine.docker.stop(first), machine.docker.stop(second));
    stopped_first.and(stopped_second)?;
    let occupy = || {
        let host = HostConfig { network_mode: Some(network.clone()), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(BUSYBOX.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        HelperContainer::start(&machine.docker, &machine.project.namespace, body, None)
    };
    let (left, right) = tokio::join!(occupy(), occupy());
    let (left, right) = (left?, right?);
    let (started_first, started_second) = tokio::join!(machine.docker.launch(first), machine.docker.launch(second));
    started_first.and(started_second)?;
    let moved = [address(first).await?, address(second).await?];
    assert!(moved.iter().all(|ip| !original.contains(ip)), "Docker must relocate both replicas: {original:?} -> {moved:?}");
    let visited = async |id: &str, ip: &str| -> Result<(), Box<dyn Error>> {
        let hit = format!("{proxy} {ip} 200 OK\n");
        let logs = machine.docker.api().logs(id, Some(LogsOptions { follow: true, stderr: true, ..LogsOptions::default() }));
        let health = logs.try_filter(|entry| ready(entry.as_ref() == hit.as_bytes())).take(2).try_collect::<Vec<_>>();
        let seen = timeout(Duration::from_secs(30), health).await.map_err(|error| format!("the proxy never returned to {ip}: {error}"))??;
        assert_eq!(seen.len(), 2, "the replica at {ip} ended before the proxy returned");
        Ok(())
    };
    let (visited_first, visited_second) = tokio::join!(visited(first, &moved[0]), visited(second, &moved[1]));
    visited_first.and(visited_second)?;
    assert_eq!(pages().await?, expected(&moved), "the same proxy serves both new addresses without another apply");
    let (closed_left, closed_right) = tokio::join!(left.close(), right.close());
    Ok(closed_left.and(closed_right)?)
}

#[tokio::test]
async fn an_app_that_asks_for_sign_in_is_held_back_alone() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("sign-in").await?;
    let serving = json!({ "serve": { "entry": ["httpd", "-f", "-p", "8080"], "port": 8080 } });
    let routes = json!({ "routes": [{ "target": "app:notes/process:serve", "visibility": "private" }, { "target": "identity", "visibility": "private" }] });
    let apps = vec![app("desk", &json!({ "login": { "identity": {} } }), &serving), app("notes", &json!({}), &serving)];
    machine.define(&Value::from(apps), &with(machine.routed("app:notes/process:serve"), &routes))?;
    let Report { withheld, failures, .. } = machine.apply().await?;
    let started = machine.running().await?.into_keys().filter(|name| name.starts_with("app.")).collect::<BTreeSet<_>>();
    assert_eq!(started, BTreeSet::from(["app.notes.serve.1", "app.notes.serve.2"].map(str::to_owned)), "{failures:?} hold back {withheld:?}");
    let is_held = |owner: &str| withheld.keys().any(|address| address.starts_with(owner));
    assert_eq!((is_held("app:desk/process:serve"), is_held("app:notes")), (true, false), "{failures:?} hold back {withheld:?}");
    Ok(())
}
