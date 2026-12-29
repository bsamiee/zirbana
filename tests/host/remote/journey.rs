use core::error::Error;
use core::future::ready;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana::names::Name;
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_docker::containers::temporary;
use zirbana_faults::Line;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::record::Record;

use crate::support::machine::{Machine, WITHIN, app, internet, with};
use crate::support::{Report, succeeded};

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

// --- [ROUTING]

#[tokio::test]
async fn an_unchanged_deployment_keeps_its_backend_and_its_route_survives_new_container_addresses() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("journey").await?;
    let processes = json!({
        "serve": { "entry": ["sh", "-c", READER], "port": 8080, "keep": { "ready": { "http": "/" } } },
        "migrate": { "entry": ["sh", "-c", MIGRATION], "run": "release" }
    });
    let web = json!({ "id": "app:web", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": {} } }, "processes": processes });
    let process = "app:web/process:serve".parse::<ProcessReference>()?;
    let agent = Name::try_new("agent")?;
    let unit = format!("{}{agent}.service", service_prefix(&machine.project));
    let owner = Address::from(Segment::Daemon(agent));
    let notes = app("notes", &json!({}), &json!({ "serve": { "entry": ["httpd", "-f", "-p", "8080"], "keep": { "ready": { "tcp": 8080 }, "stop": { "signal": "KILL" } } } }));
    let apps = Value::from(vec![web, notes]);
    let define = |program: &str| machine.define(&apps, &with(machine.routed(&process.to_string()), &json!({ "daemons": [{ "id": owner, "command": [program, "-f", "/dev/null"] }] })));
    define("tail")?;
    let daemon = || -> Result<core::num::NonZero<u32>, Box<dyn Error>> { Ok(machine.exec(&["systemctl", "show", "--property=MainPID", "--value", &unit])?.trim().parse()?) };

    let ((), made) = machine.changes(machine.converge()).await?;
    machine.exec(&["systemctl", "is-active", "--quiet", &unit])?;
    let (running, supervised) = (machine.running().await?, daemon()?);
    let network = machine.project.network().name;
    let alias = process.hostname().to_string();
    let prefix = format!("app.{alias}.");
    let [first, second] = running.iter().filter_map(|(name, id)| name.starts_with(&prefix).then_some(id)).collect_array().ok_or("expected two routed replicas")?;
    let mut starts = made.iter().filter_map(|event| event.strip_prefix("start ")?.split_once(' '));
    assert!(starts.any(|(id, _)| id == first || id == second), "no routed replica started among {made:?}");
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
    let addresses = async || {
        let (left, right) = tokio::join!(address(first), address(second));
        Ok::<_, Box<dyn Error>>([left?, right?])
    };
    let original = addresses().await?;
    assert_eq!(pages().await?, expected(&original), "both replicas read the release task's row through the published route");

    let line = Arc::new(Line::intact());
    machine.through(&line, |method, uri| {
        let path = uri.path();
        let existing_container = path.contains("/containers/") && !path.ends_with("/containers/create");
        !(method.is_safe() || existing_container || path.contains("/exec/"))
    })?;
    let ((), changed) = machine.changes(machine.converge()).await?;
    assert_eq!((&machine.running().await?, daemon()?), (&running, supervised), "a second apply leaves every container and the daemon alone");
    assert_eq!((changed, line.met()), (Vec::new(), 0), "it touches no container of the project, starts no helper and writes no image, network or volume");

    let (stopped_first, stopped_second) = tokio::join!(machine.docker.stop(first), machine.docker.stop(second));
    stopped_first.and(stopped_second)?;
    let occupy = || temporary::Container::in_network(&machine.docker, &machine.project.namespace, network.clone());
    match tokio::join!(occupy(), occupy()) {
        (Ok(left), Ok(right)) => {
            let (started_first, started_second) = tokio::join!(machine.docker.launch(first), machine.docker.launch(second));
            let (closed_left, closed_right) = tokio::join!(left.close(), right.close());
            started_first.and(started_second).and(closed_left).and(closed_right)
        }
        (Ok(held), Err(error)) | (Err(error), Ok(held)) => held.scoped(async move |_| Err(error)).await,
        (Err(error), Err(_)) => Err(error),
    }?;
    let moved = addresses().await?;
    assert!(moved.iter().all(|ip| !original.contains(ip)), "Docker must relocate both replicas: {original:?} -> {moved:?}");
    let visited = async |id: &str, ip: &str| -> Result<(), Box<dyn Error>> {
        let hit = format!("{proxy} {ip} 200 OK\n");
        let logs = machine.docker.api().logs(id, Some(LogsOptions { follow: true, stderr: true, ..LogsOptions::default() }));
        let health = logs.try_filter(|entry| ready(entry.as_ref() == hit.as_bytes())).take(2).try_collect::<Vec<_>>();
        let seen = timeout(Duration::from_secs(30), health).await.map_err(|error| format!("the proxy never returned to {ip}: {error}"))??;
        assert_eq!(seen.len(), 2, "the replica at {ip} ended before the proxy returned");
        Ok(())
    };
    let (left, right) = tokio::join!(visited(first, &moved[0]), visited(second, &moved[1]));
    left.and(right)?;
    assert_eq!(pages().await?, expected(&moved), "the same proxy serves both new addresses without another apply");

    let basis = async || Ok::<_, Box<dyn Error>>(machine.state().await?.record(&owner).and_then(Record::basis));
    let installed = basis().await?.ok_or("the deployed daemon has no standing record")?;
    define(machine.backend.as_ref())?;
    let mut selected = machine.engine(&["apply", "production", &process.app.to_string()]);
    succeeded(timeout(WITHIN, selected.envs(internet()).output()).await??)?;
    assert_eq!((daemon()?, basis().await?), (supervised, Some(installed)), "selecting the app leaves its host's unrelated daemon and record untouched");
    Ok(())
}

// --- [IDENTITY]

#[tokio::test]
async fn an_app_that_asks_for_sign_in_is_held_back_alone() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("sign-in").await?;
    let serving = json!({ "serve": { "entry": ["httpd", "-f", "-p", "8080"], "port": 8080 } });
    let notes = "app:notes/process:serve".parse::<ProcessReference>()?;
    let routes = json!({ "routes": [{ "target": notes, "visibility": "private" }, { "target": "identity", "visibility": "private" }] });
    let apps = vec![app("desk", &json!({ "login": { "identity": {} } }), &serving), app("notes", &json!({}), &serving)];
    let environment = with(machine.routed(&notes.to_string()), &routes);
    let replicas = environment.pointer("/place/0/replicas").and_then(Value::as_u64).ok_or("missing replica count")?;
    machine.define(&Value::from(apps), &environment)?;
    let Report { withheld, failures, .. } = machine.apply().await?;
    let started = machine.running().await?.into_keys().filter(|name| name.starts_with("app.")).collect::<BTreeSet<_>>();
    let expected = (1..=replicas).map(|replica| format!("app.{}.{replica}", notes.hostname())).collect::<BTreeSet<_>>();
    assert_eq!(started, expected, "{failures:?} hold back {withheld:?}");
    let blocked = withheld.keys().map(|address| address.parse::<Address>()).collect::<Result<BTreeSet<_>, _>>()?;
    assert!(blocked.contains(&"app:desk/process:serve".parse::<Address>()?), "{failures:?} hold back {withheld:?}");
    let app = Address::from(&notes.app);
    assert!(blocked.iter().all(|address| !app.contains(address)), "{failures:?} hold back {withheld:?}");
    Ok(())
}
