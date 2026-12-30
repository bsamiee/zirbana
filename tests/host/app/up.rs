use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::Path;
use std::process::Stdio;

use bollard::models::{ContainerSummary, ExecConfig};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rcgen::generate_simple_self_signed;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_deployment::host::ownership::{Component, NAMESPACE, checkout_name};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, External, Session};
use zirbana_deployment::requests::workloads::{Status, WorkloadHistory, WorkloadRun};
use zirbana_deployment::state::checkouts::{self, BranchedDatabase};
use zirbana_deployment::state::copies::{CopiedResource, CopySource, DataCopy, PublishedCopy};
use zirbana_docker::containers::names;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_postgres::installation::{POOLER_PORT, PORT};
use zirbana_state_tests::holder;
use zirbana_telemetry::storage::{BatchFilter, Page, Query, Trace};
use zirbana_telemetry::{ServiceIdentity, Signal, TelemetryStore};
use zirbana_valkey::container::{Certificate, Container, ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Engine, Login, Scope, TLS_PORT, key_prefix};

use crate::support::checkout::{Checkout, Up, httpd, page, printing, serving, whole, with};
use crate::support::endpoint::local_docker;
use crate::support::fixtures::until;
use crate::support::services::{credential, database_server, postgres, recorded_port};
use crate::support::stores::login;
use crate::support::{BUSYBOX, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const NOTES: &str = "app:notes/process:web";

const REPORTING: &str = r#"trap 'echo closing; exit' TERM
echo opening
attributes=$(echo "service.name=$OTEL_SERVICE_NAME,$OTEL_RESOURCE_ATTRIBUTES" | sed 's/\([^,=]*\)=\([^,]*\)/{"key":"\1","value":{"stringValue":"\2"}}/g')
now=$(date +%s)000000000
exception='{"name":"exception","timeUnixNano":"'$now'","attributes":[{"key":"exception.type","value":{"stringValue":"OutOfPaper"}}]}'
span='{"traceId":"5b8aa5a2d2c872e8321cf37308d69df2","spanId":"051581bf3cb55c13","name":"print","startTimeUnixNano":"'$now'","endTimeUnixNano":"'$now'","status":{"code":2},"events":['$exception']}'
batch='{"resourceSpans":[{"resource":{"attributes":['$attributes']},"scopeSpans":[{"spans":['$span']}]}]}'
wget -q -O /dev/null --header 'Content-Type: application/json' --post-data "$batch" "$OTEL_EXPORTER_OTLP_ENDPOINT/v1/traces"
httpd -f -p 8080 -h /srv & wait
"#;

const SEED: &str = r#"psql "$DATABASE_URL" -X --set=ON_ERROR_STOP=1 -c "insert into greeting values ('indigo')""#;

const SHOP: &str = "app:shop/process:web";

const SITE: &str = "app:site/process:web";

const WITHIN: Duration = Duration::from_secs(30);

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TERMINALS]

#[tokio::test]
async fn sessions_of_two_terminals_share_what_both_start_and_leave_nothing_but_data_once_the_last_is_killed() -> Result<(), Box<dyn Error>> {
    const CARTS: &str = "instance:carts";
    const WORKER: &str = "app:worker/process:web";
    let trial = Checkout::new(&local_docker().await?, "terminals")?;
    let apps = ["site", "notes", "worker"].map(|name| with(printing(name, name), &json!({ "resources": { "carts": { "kv": {} } } })));
    trial.define(&json!({ "apps": apps, "local": { "instances": [{ "service": "kv", "id": CARTS }] } }))?;
    let running = async || Ok::<_, Box<dyn Error>>(trial.components().await?.into_keys().collect::<Vec<_>>());
    let mut session = trial.session_process().await?;

    let first = Up::start(&mut trial.engine(&["up", "app:site", "app:notes"])?).await?;
    whole(&first.session)?;
    assert_eq!(running().await?, [NOTES, SITE, CARTS], "what one terminal named, with its server");
    let second = Up::start(&mut trial.engine(&["up", "app:site", "app:worker"])?).await?;
    whole(&second.session)?;
    assert_eq!(running().await?, [NOTES, SITE, WORKER, CARTS], "beside a terminal that uses the same server");

    first.killed().await?;
    assert_eq!(until(&running, |now| *now == [SITE, WORKER, CARTS]).await?, [SITE, WORKER, CARTS], "what the terminal that is left uses");
    assert_eq!(page(&second.session, SITE).await?, "site");
    second.killed().await?;
    trial.closed().await?;
    let left = trial.docker.observe_project(&trial.project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    let networks = left.networks.into_iter().filter(|network| trial.project.owns(network.labels.as_ref())).filter_map(|network| network.name);
    let objects = left.listed.iter().flat_map(names).map(str::to_owned).chain(networks).chain(left.volumes.into_iter().map(|volume| volume.name));
    assert_eq!(objects.collect::<Vec<_>>(), [trial.project.container_name("carts")], "containers, networks and volumes, of which the data stays");
    timeout(WITHIN, session.wait()).await.map_err(|_| "the session process outlives its last session")??.exit_ok()?;
    Ok(())
}

#[tokio::test]
async fn sessions_of_two_terminals_take_one_edit_without_a_crash() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "edit")?;
    trial.define(&json!({ "apps": [printing("site", "first")] }))?;
    let mut first = Up::start(&mut trial.engine(&["up"])?).await?;
    let mut second = Up::start(&mut trial.engine(&["up"])?).await?;
    let process = SITE.parse::<Address>()?;
    let has_crashed = |session: &Session| matches!(session.components.get(&process).map(|component| &component.current), Some(Current::Exited { .. }));
    let followed = async |up: &mut Up| {
        let session = up.reports.until(|session| has_crashed(session) || session.settled && session.revision != up.session.revision).await?;
        whole(&session)?;
        page(&session, SITE).await
    };
    trial.define(&json!({ "apps": [printing("site", "second")] }))?;
    let (one, other) = tokio::join!(followed(&mut first), followed(&mut second));
    assert_eq!([one?, other?], ["second", "second"]);
    first.interrupted().await?;
    second.interrupted().await
}

#[tokio::test]
async fn settings_of_the_youngest_shell_hold_in_every_terminal_until_the_last_session_ends() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "settings")?;
    let [title, color] = ["TITLE", "COLOR"].map(|name| json!({ "secret": { "name": name } }));
    let site = with(printing("site", ""), &json!({ "files": { "/srv/index.html": { "content": title } }, "env": { "TITLE": title, "COLOR": color } }));
    trial.define(&json!({ "apps": [site] }))?;
    let recorded = EngineHome::User(trial.home.path()).path(Location::Settings { project: &trial.project.name });
    let printed = async |shell: &[(&str, &str)]| succeeded(trial.engine(&["exec", "app:site", "--", "sh", "-c", r#"echo "$TITLE $COLOR""#])?.envs(shell.iter().copied()).output().await?);

    let _session = trial.session_process().await?;
    let older = Up::start(trial.engine(&["up"])?.env("TITLE", "first").env("COLOR", "red")).await?;
    whole(&older.session)?;
    assert_eq!(page(&older.session, SITE).await?, "first");
    assert_eq!(printed(&[]).await?, "first red\n");
    let younger = Up::start(trial.engine(&["up"])?.env("TITLE", "second")).await?;
    whole(&younger.session)?;
    assert_eq!(page(&younger.session, SITE).await?, "second");
    assert_eq!(printed(&[]).await?, "second red\n", "a shell that sets one of both");
    assert_eq!(printed(&[("TITLE", "own")]).await?, "own red\n", "a command that sets its own");
    assert_eq!(printed(&[]).await?, "second red\n", "the command after it");
    let cleared = trial.engine(&["exec", "app:site", "--", "true"])?.env("TITLE", "").output().await?;
    assert_eq!(ExitCode::try_from(cleared.status), Ok(ExitCode::DataErr), "a command whose shell clears it: {cleared:?}");

    younger.interrupted().await?;
    assert!(fs_err::exists(&recorded)?, "the settings go with one of two sessions");
    older.interrupted().await?;
    trial.closed().await?;
    assert!(!fs_err::exists(&recorded)?, "the settings outlast the last session");
    Ok(())
}

#[tokio::test]
async fn up_started_again_within_the_grace_period_goes_on_with_the_containers_of_the_one_before() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "again")?;
    trial.define(&json!({ "apps": [printing("site", "open")] }))?;
    let first = trial.up().await?;
    whole(&first.session)?;
    let running = trial.components().await?;
    first.interrupted().await?;
    let second = trial.up().await?;
    whole(&second.session)?;
    assert_eq!(trial.components().await?, running, "containers after `up` ended and started again");
    assert_eq!(page(&second.session, SITE).await?, "open");
    second.interrupted().await
}

#[tokio::test]
async fn an_address_moves_when_another_program_took_its_port_meanwhile_and_its_callers_follow() -> Result<(), Box<dyn Error>> {
    const CARTS: &str = "site_carts";
    let trial = Checkout::new(&local_docker().await?, "taken")?;
    let site = with(printing("site", "open"), &json!({ "resources": { "carts": { "kv": {} } } }));
    let calling = json!({ "entry": ["tail", "-f", "/dev/null"], "env": { "SITE_URL": { "output": { "from": SITE, "field": "url" } } }, "keep": { "stop": { "signal": "KILL" } } });
    let notes = json!({ "id": "app:notes", "source": { "image": { "reference": BUSYBOX } }, "processes": { "web": calling } });
    trial.define(&json!({ "apps": [site, notes] }))?;
    let _session = trial.session_process().await?;
    let ports = async |session: &Session| {
        let state = trial.state().await?;
        let server = state.services.instances.values().exactly_one().map_err(|held| format!("{} servers for one store", held.count()))?;
        let port = recorded_port(server, zirbana_valkey::PORT)?;
        login(port, CARTS, credential(server, CARTS, Generated::Password)?).await?;
        let site = serving(session, SITE)?.ports.first().ok_or("the process serves no port")?.host.port();
        Ok::<_, Box<dyn Error>>([site, port.get()])
    };
    let first = trial.up().await?;
    whole(&first.session)?;
    let former = ports(&first.session).await?;
    first.interrupted().await?;
    trial.closed().await?;

    let taken = until(async || Ok(former.map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())), |taken| taken.iter().all(Option::is_some)).await?;
    let second = trial.up().await?;
    whole(&second.session)?;
    let kept = iter::zip(former, ports(&second.session).await?).filter(|(former, port)| former == port).collect::<Vec<_>>();
    assert_eq!(kept, [], "ports that a process and a server share with another program: {taken:?}");
    assert_eq!(page(&second.session, SITE).await?, "open", "at the new port");
    let caller = serving(&second.session, NOTES)?.container.as_deref().ok_or("the session names no container")?;
    let asking = ["sh", "-c", r#"wget -q -T 5 -O - "$SITE_URL""#].map(str::to_owned);
    let asked = trial.docker.output(caller, ExecConfig { cmd: Some(asking.into()), ..ExecConfig::default() }).await?;
    assert_eq!(String::from_utf8(asked)?, "open", "to a peer that calls the process by its URL");
    second.interrupted().await
}

// --- [COMMANDS]

#[tokio::test]
async fn up_finishes_a_requested_run_whose_caller_is_gone_and_keeps_its_outcome() -> Result<(), Box<dyn Error>> {
    const EXPORT: &str = "app:shop/process:export";
    let trial = Checkout::new(&local_docker().await?, "requested")?;
    let export = json!({ "entry": ["sh", "-c", "mkfifo /gate && echo exported && read _ < /gate; exit 3"], "run": "manual" });
    trial.define(&json!({ "apps": [with(printing("shop", "open"), &json!({ "processes": { "web": httpd(), "export": export } }))] }))?;
    let _session = trial.session_process().await?;
    let up = trial.up().await?;
    whole(&up.session)?;

    let id = Uuid::new_v4();
    let mut caller = trial.engine(&["workload", "run", EXPORT, "--id", &id.to_string()])?.spawn()?;
    let exporting = |held: &ContainerSummary| trial.project.owns(held.labels.as_ref()) && Component::read(held.labels.as_ref()).is_some_and(|read| Address::from(&read).to_string() == EXPORT);
    let started = async || Ok::<_, Box<dyn Error>>(trial.docker.running_containers().await?.into_iter().find(exporting).and_then(|held| held.id));
    let container = until(started, Option::is_some).await?.ok_or("the requested run never started")?;
    caller.kill().await?;
    let finishing = ["sh", "-c", "until test -p /gate; do sleep 0.05; done; echo > /gate"].map(str::to_owned);
    trial.docker.output(&container, ExecConfig { cmd: Some(finishing.into()), ..ExecConfig::default() }).await?;
    assert_eq!(until(async || Ok(trial.docker.container(&container).await?), Option::is_none).await?, None, "the container of a run that has ended");
    let told = succeeded(trial.engine(&["workload", "runs", EXPORT, "--json"])?.output().await?)?;
    let WorkloadHistory { runs, .. } = zirbana::decoding::read(told.as_bytes())?;
    assert_matches!(
        runs.as_slice(),
        [WorkloadRun { id: requested, due: None, status: Status::Exited { code: Some(3), output: Some(output), .. }, .. }] if *requested == id && output.trim_end() == "exported",
        "{runs:?}"
    );
    up.interrupted().await
}

#[tokio::test]
async fn a_command_with_nothing_to_start_needs_no_docker_and_names_the_address_its_peer_gets_later() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "peer")?;
    let caller = with(printing("caller", "idle"), &json!({ "env": { "SITE_URL": { "output": { "from": SITE, "field": "url" } } } }));
    trial.define(&json!({ "apps": [caller, printing("site", "served")] }))?;
    let stopped = format!("unix://{}", trial.home.path().join("stopped.sock").display());
    let mut exec = trial.engine(&["exec", "app:caller", "--", "sh", "-c", r#"echo "$SITE_URL"; cat"#])?.env("DOCKER_HOST", stopped).stdin(Stdio::piped()).spawn()?;
    let mut printed = BufReader::new(exec.stdout.take().ok_or("`exec` has no output")?).lines();
    let url = timeout(WITHIN, printed.next_line()).await??.ok_or("`exec` ended before its command ran")?.parse::<Url>()?;
    let address = (url.host_str().ok_or("the address names no host")?, url.port().ok_or("the address names no port")?);
    let refused = timeout(WITHIN, TcpStream::connect(address)).await?.err().map(|failure| failure.kind());
    assert_eq!(refused, Some(ErrorKind::ConnectionRefused), "{url} before anything serves there");

    let up = trial.up().await?;
    whole(&up.session)?;
    assert_eq!(serving(&up.session, SITE)?.ports.first().map(|published| published.host.port()), url.port(), "{url}");
    drop(exec.stdin.take());
    exec.wait().await?.exit_ok()?;
    up.interrupted().await
}

#[tokio::test]
async fn a_command_from_a_folder_of_the_project_works_in_the_seeded_database_of_the_session_and_changes_nothing_that_runs() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "database")?;
    let notes = json!({
        "id": "app:notes", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": { "structure": "./schema" } } },
        "processes": { "seed": { "entry": ["sh", "-c", SEED], "run": { "seed": "db" }, "env": { "DATABASE_URL": { "output": { "from": "app:notes/database:db", "field": "poolUrl" } } } } }
    });
    trial.define(&json!({ "apps": [printing("site", "served"), notes] }))?;
    trial.write("schema/greeting.sql", "create table greeting (word text);")?;
    let (definition, evaluations) = (fs_err::read_to_string(trial.root.path().join("backend.ts"))?, trial.home.path().join("evaluations"));
    trial.write("backend.ts", &format!("import {{ appendFileSync }} from 'node:fs';\nappendFileSync({}, '.');\n{definition}", json!(evaluations)))?;

    let up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    assert_eq!(fs_err::read_to_string(evaluations)?, ".", "evaluations of the definition");
    let (running, state) = (trial.components().await?, trial.state().await?);
    let server = database_server(&state)?;

    let script = r#"pwd -P && printf '%s\n' "$ZIRBANA_DB_URL" "$ZIRBANA_DB_POOL_URL""#;
    let printed = succeeded(trial.engine(&["exec", "app:notes", "--", "sh", "-c", script])?.current_dir(trial.root.path().join("schema")).output().await?)?;
    let [folder, direct, pooled] = printed.lines().collect_array().ok_or_else(|| format!("a working directory and two URLs, not {printed}"))?;
    assert_eq!(Path::new(folder), fs_err::canonicalize(trial.root.path())?, "an image runs from the definition's directory");
    let (direct, pooled) = (direct.parse::<PgConnectOptions>()?, pooled.parse::<PgConnectOptions>()?);
    assert_eq!([direct.get_port(), pooled.get_port()], [recorded_port(server, PORT)?.get(), recorded_port(server, POOLER_PORT)?.get()], "the ports of the server and its pooler");
    let (mut writer, mut reader) = (PgConnection::connect_with(&direct).await?, PgConnection::connect_with(&pooled).await?);
    sqlx::query("INSERT INTO greeting VALUES ('nested')").execute(&mut writer).await?;
    let words = sqlx::query_scalar::<_, String>("SELECT word FROM greeting ORDER BY word").fetch_all(&mut reader).await?;
    assert_eq!(words, ["indigo", "nested"], "the row of the seed, which ran once in the declared table, and the one the command wrote");
    let (closed_writer, closed_reader) = tokio::join!(writer.close(), reader.close());
    closed_writer.and(closed_reader)?;
    assert_eq!(trial.components().await?, running, "the session after the command");
    up.interrupted().await
}

// --- [TELEMETRY]

#[tokio::test]
async fn what_an_app_raises_and_prints_is_found_during_its_session_and_once_after_it_unless_it_reports_elsewhere() -> Result<(), Box<dyn Error>> {
    const COLLECTOR: &str = "http://collector.example:4318";
    const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
    let long = "a".repeat(40_000);
    let trial = Checkout::new(&local_docker().await?, "telemetry")?;
    let web = json!({ "entry": ["sh", "/srv/report.sh"], "port": 8080 });
    let till = json!({ "entry": ["sh", "-c", format!("head -c {} /dev/zero | tr '\\0' a; echo; exec tail -f /dev/null", long.len())], "keep": { "stop": { "signal": "KILL" } } });
    let shop = with(printing("shop", ""), &json!({ "files": { "/srv/report.sh": REPORTING }, "processes": { "web": web, "till": till } }));
    let notes = with(printing("notes", "open"), &json!({ "env": { (ENDPOINT): COLLECTOR } }));
    trial.define(&json!({ "apps": [shop, notes] }))?;
    let _session = trial.session_process().await?;
    let mut up = trial.up().await?;
    whole(&up.session)?;

    let process = SHOP.parse::<Address>()?;
    let trace = |session: &Session| session.components.get(&process)?.exception.as_ref()?.trace.clone();
    let link = match trace(&up.session) {
        Some(link) => link,
        None => trace(&up.reports.until(|session| trace(session).is_some()).await?).ok_or("the exception names no trace")?,
    };
    let id = link.query_pairs().find_map(|(name, value)| (name == "trace").then(|| value.parse::<Uuid>())).ok_or("the link names no trace")??;
    let traces = reqwest::get(link.join(&format!("/query/traces?trace={}", id.simple()))?).await?.error_for_status()?.json::<Page<Trace>>().await?;
    let spans = traces.records.into_iter().flat_map(|trace| trace.spans).map(|span| (span.name, span.failed, span.service.name, span.service.process)).collect::<Vec<_>>();
    assert_eq!(spans, [("print".to_owned(), true, Some("shop".to_owned()), Some("web".to_owned()))], "spans at {link}");

    let container = serving(&up.session, NOTES)?.container.as_deref().ok_or("the session names no container")?;
    let env = trial.docker.container(container).await?.and_then(|held| held.inspection.config?.env).unwrap_or_default();
    let exporting = env.iter().filter_map(|entry| entry.split_once('=')).filter(|(name, _)| name.starts_with("OTEL_")).collect::<BTreeMap<_, _>>();
    let names = exporting.keys().copied().collect::<Vec<_>>();
    assert_eq!((names, exporting.get(ENDPOINT).copied()), (vec![ENDPOINT, "OTEL_RESOURCE_ATTRIBUTES", "OTEL_SERVICE_NAME"], Some(COLLECTOR)), "an app with a destination of its own: {env:?}");

    let expected = [format!("machine:local/app:shop/process:till {long}"), "machine:local/app:shop/process:web opening".to_owned()];
    let logs = async || Ok::<_, Box<dyn Error>>(succeeded(trial.engine(&["logs", "app:shop"])?.output().await?)?.lines().sorted().map(str::to_owned).collect::<Vec<_>>());
    assert_eq!(until(logs, |now| *now == expected).await?, expected, "`logs` during the session");

    let revision = up.session.revision.clone();
    up.interrupted().await?;
    trial.closed().await?;
    let store = TelemetryStore::new(&trial.home.path().join(".zirbana/store/observations.sqlite3"));
    let batches = store.read(&Query::from(BatchFilter { signal: Some(Signal::Logs), ..BatchFilter::default() }), Timestamp::now()).await?.records;
    let records = batches.iter().flat_map(|stored| stored.batch.log_records()).map(|(resource, record)| (json!(record.body), ServiceIdentity::read(resource)));
    let printed = records.filter(|(_, service)| service.name.as_deref() == Some("shop")).collect::<Vec<_>>();
    let checkout = Some(checkout_name(&trial.project));
    let is_placed = |service: &ServiceIdentity| {
        let has_origin = service.checkout.as_deref() == checkout && service.session.is_some() && service.container.is_some();
        has_origin && service.version == revision && service.deployment == revision
    };
    let misplaced = printed.iter().filter(|(_, service)| !is_placed(service)).collect::<Vec<_>>();
    assert!(misplaced.is_empty(), "lines that lack their checkout, session, container or revision: {misplaced:?}");
    let lines = printed.iter().map(|(body, service)| (body.pointer("/stringValue").and_then(Value::as_str), service.process.as_deref()));
    let expected = [(long.as_str(), "till"), ("closing", "web"), ("opening", "web")].map(|(line, process)| (Some(line), Some(process)));
    assert_eq!(lines.sorted().collect::<Vec<_>>(), expected, "each printed line once");
    Ok(())
}

// --- [ENDPOINTS]

#[rstest]
#[case::read("read", &["app:api/process:fill", "app:api/process:migrate"], 0)]
#[case::reconcile("reconcile", &["app:api/process:fill"], 1)]
#[tokio::test]
async fn up_uses_a_database_of_another_team_and_changes_its_schema_only_where_the_definition_says_so(#[case] schema: &str, #[case] left_out: &[&str], #[case] made: i64) -> Result<(), Box<dyn Error>> {
    const TABLES: &str = "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'";
    let docker = local_docker().await?;
    let staging = Checkout::new(&docker, "staging")?;
    staging.define(&json!({ "apps": [{ "id": "app:ledger", "source": { "node": { "path": "./ledger" } }, "resources": { "db": { "postgres": {} } } }] }))?;
    staging.converge().await?;
    let state = staging.state().await?;
    let held = database_server(&state)?;
    let (port, password) = (recorded_port(held, PORT)?, credential(held, "ledger_db", Generated::Password)?.expose_secret());

    let trial = Checkout::new(&docker, "bound")?;
    trial.write("sql/notes.sql", "CREATE TABLE notes (id bigint PRIMARY KEY);")?;
    let endpoint = json!({ "fields": { "url": format!("postgresql://ledger_db:{password}@127.0.0.1:{port}/ledger_db") }, "owner": "ledger/staging", "schema": schema });
    let processes =
        json!({ "web": { "entry": ["httpd", "-f", "-p", "8080"], "port": 8080 }, "migrate": { "run": "release", "entry": ["true"] }, "fill": { "run": { "seed": "db" }, "entry": ["false"] } });
    trial.define(&json!({
        "apps": [{ "id": "app:api", "source": { "image": { "reference": BUSYBOX } }, "resources": { "db": { "postgres": { "structure": "./sql" } } }, "processes": processes }],
        "local": { "overrides": [{ "app": "app:api", "resources": { "db": { "endpoint": endpoint } } }] },
    }))?;
    let up = trial.up().await?;
    whole(&up.session)?;
    let database = up.session.components.get(&"app:api/database:db".parse()?).cloned().ok_or("the session does not name its database")?;
    let running = trial.components().await?.into_keys().collect::<Vec<_>>();
    up.interrupted().await?;

    let Current::External(External { endpoint, login, owner, refused, .. }) = database.current else { return Err(format!("{database:?} for a database elsewhere").into()) };
    assert_eq!((endpoint, login.as_deref(), owner.to_string().as_str()), (format!("127.0.0.1:{port}/ledger_db"), Some("ledger_db"), "ledger/staging"));
    let tasks = refused.keys().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(tasks, left_out, "tasks left out");
    assert_eq!(running, ["app:api/process:web"], "containers, without a server for the database");
    let tables = postgres(held)?.with_session("ledger_db", async |connection| Ok(sqlx::query_scalar::<_, i64>(TABLES).fetch_one(connection).await?)).await?;
    assert_eq!(tables, made, "tables in the database of the other team");
    Ok(())
}

#[tokio::test]
async fn a_checkout_on_a_branch_brings_its_schema_there_and_runs_no_server_of_its_own() -> Result<(), Box<dyn Error>> {
    const TABLES: &str = "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'";
    const ADDRESS: &str = r#"echo "$ZIRBANA_DB_URL""#;
    let docker = local_docker().await?;
    let shared = Checkout::new(&docker, "shared")?;
    shared.define(&json!({ "apps": [{ "id": "app:api", "source": { "node": { "path": "./api" } }, "resources": { "db": { "postgres": {} } } }] }))?;
    shared.converge().await?;
    let state = shared.state().await?;
    let held = database_server(&state)?;
    let (port, password) = (recorded_port(held, PORT)?, credential(held, "api_db", Generated::Password)?.expose_secret());

    let trial = Checkout::new(&docker, "branched")?;
    trial.write("sql/notes.sql", "CREATE TABLE notes (id bigint PRIMARY KEY);")?;
    let web = json!({ "entry": ["httpd", "-f", "-p", "8080"], "port": 8080 });
    trial.define(&json!({ "apps": [{
        "id": "app:api", "source": { "image": { "reference": BUSYBOX } }, "resources": { "db": { "postgres": { "structure": "./sql" } } }, "processes": { "web": web }
    }] }))?;
    let (database, production) = ("app:api/database:db".parse::<Address>()?, literal!(Name, "production"));
    let now = Timestamp::now();
    let branch =
        BranchedDatabase { url: format!("postgresql://api_db:{password}@127.0.0.1:{port}/api_db"), environment: production.clone().into(), expires: Some(now + SignedDuration::from_hours(1)) };
    let source = CopySource::Branch { name: production.into(), archive: Uuid::nil(), server: "old-sea-7/br-archive-2".to_owned() };
    let published = PublishedCopy { resources: [(database.clone(), CopiedResource { source, captured: now, cleared: None })].into(), schedules: None, expires: None };
    let claim = trial.store().open(&literal!(Name, "local"), zirbana_state::Scope::everything(), &holder("copy")).await?;
    let copying = claim.update(|state| {
        let (folder, databases) = (trial.root.path().into(), [(database.clone(), branch.clone())].into());
        state.checkout = Some(checkouts::Checkout { folder, disk: None, docker: None, guest: None, ports: BTreeMap::new(), databases, .. });
        state.copy = Some(DataCopy::Published(published.clone()));
        Ok::<_, Box<dyn Error>>(())
    });
    copying.await?;
    claim.release().await?;

    let up = trial.up().await?;
    whole(&up.session)?;
    let current = up.session.components.get(&database).cloned().ok_or("the session does not name its database")?.current;
    let running = trial.components().await?.into_keys().collect::<Vec<_>>();
    let printed = succeeded(trial.engine(&["exec", "app:api", "--", "sh", "-c", ADDRESS])?.output().await?)?;
    up.interrupted().await?;
    let Current::External(External { endpoint, owner, .. }) = current else { return Err(format!("{current:?} for a database on a branch").into()) };
    let stated = format!("127.0.0.1:{port}/api_db");
    assert_eq!((endpoint.as_str(), owner.to_string().ends_with("/production")), (stated.as_str(), true), "database that the session names");
    assert!(printed.contains(&stated), "address that a command of the app gets: {printed}");
    assert_eq!(running, ["app:api/process:web"], "containers, without a server for the database");
    let tables = postgres(held)?.with_session("api_db", async |connection| Ok(sqlx::query_scalar::<_, i64>(TABLES).fetch_one(connection).await?)).await?;
    assert_eq!(tables, 1, "tables on the branch");
    Ok(())
}

#[tokio::test]
async fn programs_find_the_stated_authority_of_a_server_elsewhere_and_up_names_a_prefix_its_login_may_not_use() -> Result<(), Box<dyn Error>> {
    const SESSIONS: &str = r#"cat "$ZIRBANA_SESSIONS_AUTHORITY""#;
    let docker = local_docker().await?;
    let [staging, trial] = [Checkout::new(&docker, "staging")?, Checkout::new(&docker, "trusted")?];
    let issued = generate_simple_self_signed(["127.0.0.1".to_owned()])?;
    let (authority, key) = (issued.cert.pem(), SecretString::from(issued.signing_key.serialize_pem()));
    let [root, password] = ["root", "password"].map(SecretString::from);
    let administrator = Login { user: ADMINISTRATOR, password: &root };
    let engine = Engine::Valkey;
    let config = ServerConfig { engine, storage: Storage::Memory, administrator, certificate: Some(Certificate { chain: &authority, key: &key }), .. };
    let spec = config.container(&staging.project, "keys", zirbana_docker_tests::image(&engine.to_string())?.parse()?, None)?;
    let id = Box::pin(docker.converge(&spec)).await.map_err(|failures| format!("{failures:?}"))?;
    let server = Container { docker: &docker, namespace: &NAMESPACE, name: &id, engine };
    let scope = Scope::Namespace { name: "shop", access: Access::Write };
    server.issue(administrator, Login { user: "shop", password: &password }, scope, WITHIN).await.map_err(|failures| format!("{failures:?}"))?;
    let port = docker.container(&id).await?.and_then(|container| container.endpoint(TLS_PORT, |_| true)).ok_or("Docker published no port for TLS")?.port();

    let fields = json!({ "url": format!("rediss://shop:password@127.0.0.1:{port}"), "authority": authority });
    let bound = |fields: Value| json!({ "endpoint": { "owner": "shop/staging", "fields": fields } });
    let web = json!({ "entry": ["sh", "-c", format!("{SESSIONS} > /tmp/index.html && exec httpd -f -p 8080 -h /tmp")], "port": 8080, "keep": { "stop": { "signal": "KILL" } } });
    trial.define(&json!({
        "apps": [{ "id": "app:api", "source": { "image": { "reference": BUSYBOX } }, "resources": { "sessions": { "cache": {} }, "carts": { "kv": {} } }, "processes": { "web": web } }],
        "local": { "overrides": [{ "app": "app:api", "resources": { "sessions": bound(fields.clone()), "carts": bound(with(fields, &json!({ "prefix": key_prefix("shop") }))) } }] },
    }))?;
    let up = trial.up().await?;
    whole(&up.session)?;
    let printed = succeeded(trial.engine(&["exec", "app:api", "--", "sh", "-c", SESSIONS])?.output().await?)?;
    assert_eq!((page(&up.session, "app:api/process:web").await?, printed), (authority.clone(), authority), "certificates that a container and a command read");
    let denied = ["app:api/cache:sessions", "app:api/kv:carts"].try_map(|request| match up.session.components.get(&request.parse()?).map(|component| &component.current) {
        Some(Current::External(External { denied_prefix, .. })) => Ok::<_, Box<dyn Error>>(denied_prefix.clone()),
        current => Err(format!("{request} is {current:?}").into()),
    })?;
    assert_eq!(denied, [Some(String::new()), None], "every key, and the prefix the login has");
    up.interrupted().await
}
