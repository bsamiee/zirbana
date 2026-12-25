use core::error::Error;
use std::time::SystemTime;

use serde_json::{Value, json};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::machine::{Machine, answering, app, routed};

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
    let mut environment = routed("app:web/process:serve");
    environment["daemons"] = json!([{ "id": "daemon:agent", "command": ["sleep", "infinity"] }]);
    machine.define(&Value::from(vec![web, app("notes", &json!({}), &json!({ "serve": answering("notes") }))]), &environment)?;
    let unit = format!("{}agent.service", service_prefix(&machine.project));
    let daemon = || machine.exec(&["systemctl", "show", "--property=ActiveState,MainPID,NRestarts", &unit]);

    machine.converge().await?;
    let (running, supervised) = (machine.running().await?, daemon()?);
    assert_eq!(machine.served("example.org").await?.trim_end(), "migrated", "the route answers with what the app reads from its database");
    assert!(supervised.contains("ActiveState=active"), "{supervised}");

    let settled = SystemTime::now();
    machine.converge().await?;
    assert_eq!((machine.running().await?, daemon()?, machine.changes(settled)?), (running, supervised, String::new()), "a second apply leaves every container and the daemon alone");
    Ok(())
}
