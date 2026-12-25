use core::error::Error;
use std::collections::BTreeSet;
use std::sync::Arc;

use hyper::Method;
use serde_json::{Value, json};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_faults::Line;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::Report;
use crate::support::machine::{Machine, app, with};

// --- [VALUES] --------------------------------------------------------------------------

const MIGRATION: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table greeting as select 'migrated' as word""#;
const READER: &str = r#"exec /nix/store/*-perl-5*[0-9]/bin/perl -MIO::Socket::INET -e '
    my $listener = IO::Socket::INET->new(LocalPort => 8080, Listen => 16, ReuseAddr => 1) or die $!;
    while (my $client = $listener->accept) {
        while (<$client>) { last if /^\r?\n$/ }
        my $rows = `psql "\$ZIRBANA_DB_POOL_URL" -XAtc "select word from greeting"`;
        print $client "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: ", length($rows), "\r\n\r\n", $rows;
        close $client;
    }'"#;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_apply_brings_up_a_whole_backend_over_ssh_and_a_second_changes_nothing() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("journey").await?;
    let processes = json!({
        "serve": { "entry": ["sh", "-c", READER], "port": 8080, "keep": { "ready": { "http": "/" } } },
        "migrate": { "entry": ["sh", "-c", MIGRATION], "run": "release" }
    });
    let web = json!({ "id": "app:web", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": {} } }, "processes": processes });
    let environment = with(machine.routed("app:web/process:serve"), &json!({ "daemons": [{ "id": "daemon:agent", "command": ["sleep", "infinity"] }] }));
    machine.define(
        &Value::from(vec![web, app("notes", &json!({}), &json!({ "serve": { "entry": ["httpd", "-f", "-p", "8080"], "keep": { "ready": { "tcp": 8080 }, "stop": { "signal": "KILL" } } } }))]),
        &environment,
    )?;
    let unit = format!("{}agent.service", service_prefix(&machine.project));
    let daemon = || machine.exec(&["systemctl", "show", "--property=ActiveState,MainPID,NRestarts", &unit]);

    let ((), made) = machine.changes(machine.converge()).await?;
    let (running, supervised) = (machine.running().await?, daemon()?);
    assert_eq!(machine.served("example.org").await?.trim_end(), "migrated", "the route answers with what the app reads from its database");
    assert!(supervised.contains("ActiveState=active"), "{supervised}");
    assert!(running.values().any(|id| made.iter().any(|event| event.starts_with(&format!("start {id}")))), "no start among the events Docker still holds: {made:?}");

    let line = Arc::new(Line::intact());
    machine.through(&line, |method, uri| {
        *method != Method::GET && *method != Method::HEAD && !uri.path().contains("/exec/") && (!uri.path().contains("/containers/") || uri.path().ends_with("/containers/create"))
    })?;
    let ((), changed) = machine.changes(machine.converge()).await?;
    assert_eq!((machine.running().await?, daemon()?), (running, supervised), "a second apply leaves every container and the daemon alone");
    assert_eq!((changed, line.met()), (Vec::new(), 0), "it touches no container of the project, starts no helper and writes no image, network or volume");
    Ok(())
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
