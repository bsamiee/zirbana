use core::net::Ipv4Addr;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::Path;

use bollard::models::ContainerSummary;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rcgen::generate_simple_self_signed;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
use tokio::time::timeout;
use url::Url;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{
    App, Binding, ExternalEndpoint, ExternalEndpointFields, Postgres, Process, ProcessRun, ResourceKind, SchemaAuthority, app, cache, image, instance, kv, local, node, override_, postgres, secret,
};
use zirbana_deployment::host::ownership::{Component, checkout_name};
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

use crate::support::checkout::{Checkout, Up, container, module, page, served, whole};
use crate::support::fixtures::{settles, until};
use crate::support::programs::{file_server, idle, kill_on_stop, site};
use crate::support::services::{credential, database_server, recorded_port};
use crate::support::stores::login;
use crate::support::{BUSYBOX, Invocation};

// --- [VALUES] --------------------------------------------------------------------------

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

const TABLE: &str = "CREATE TABLE notes (id bigint PRIMARY KEY);";

const WITHIN: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

struct Ledger {
    _checkout: Checkout,
    place: String,
    url: String,
}

impl Ledger {
    async fn of_another_team() -> Outcome<Self> {
        let checkout = Checkout::new("staging").await?;
        checkout.declare(&checkout.backend().apps(app("ledger", node("./ledger")).resources("db", postgres())))?;
        checkout.converge().await?;
        let state = checkout.state().await?;
        let server = database_server(&state)?;
        let place = format!("127.0.0.1:{}/ledger_db", recorded_port(server, PORT)?);
        let url = format!("postgresql://ledger_db:{}@{place}", credential(server, "ledger_db", Generated::Password)?.expose_secret());
        Ok(Self { _checkout: checkout, place, url })
    }

    async fn tables(&self) -> sqlx::Result<i64> { sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'").fetch_one(&mut PgConnection::connect(&self.url).await?).await }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn api(db: &Postgres) -> App {
    let task = |program: &str, run: ProcessRun| Process::new().entry([program]).run(run);
    site("api", "notes").resources("db", db).processes("migrate", task("true", ProcessRun::release())).processes("fill", task("false", ProcessRun::seed(db)))
}

fn external<'session>(session: &'session Session, request: &str) -> Outcome<&'session External> {
    match session.components.get(&request.parse()?).map(|component| &component.current) {
        Some(Current::External(external)) => Ok(external),
        current => Err(format!("{request} is {current:?}").into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TERMINALS]

#[tokio::test]
async fn sessions_of_two_terminals_share_what_both_start_take_one_edit_and_leave_nothing_but_data_once_killed() -> Outcome {
    let (trial, carts) = (Checkout::new("terminals").await?, instance(ResourceKind::Kv, "carts"));
    let [shared, notes, worker] = ["site", "notes", "worker"].map(|name| site(name, "first").resources("carts", kv()));
    let declare = |shared: &App| trial.declare(&trial.backend().apps([shared, &notes, &worker]).local(local().instances(&carts)));
    declare(&shared)?;
    let [process, beside, other] = [&shared, &notes, &worker].map(|app| app.select("web").address());
    let server = "instance:carts".to_owned();
    let mut session = trial.session_process().await?;
    let mut first = Up::start(&mut trial.engine(&["up", &shared.address(), &notes.address()])).await?;
    assert_eq!(trial.docker.addresses().await?, [&beside, &process, &server].map(String::clone), "what one terminal named, with its server");
    let mut second = Up::start(&mut trial.engine(&["up", &shared.address(), &worker.address()])).await?;
    assert_eq!(trial.docker.addresses().await?, [&beside, &process, &other, &server].map(String::clone), "beside a terminal that uses the same server");

    declare(&site("site", "second").resources("carts", kv()))?;
    let program = process.parse::<Address>()?;
    let has_crashed = |session: &Session| matches!(session.components.get(&program).map(|component| &component.current), Some(Current::Exited { .. }));
    let followed = async |up: &mut Up| -> Outcome<String> {
        let former = up.session.revision.clone();
        let session = up.until(|session| has_crashed(session) || session.settled && session.revision != former).await?;
        whole(&session)?;
        page(&session, &shared).await
    };
    let (here, there) = tokio::join!(followed(&mut first), followed(&mut second));
    assert_eq!([here?, there?], ["second", "second"], "what each terminal serves after one edit, without a crash in between");

    first.killed().await?;
    settles(async || trial.docker.addresses().await, [process, other, server], "what the terminal that is left uses").await?;
    assert_eq!(page(&second.session, &shared).await?, "second");
    second.killed().await?;
    trial.closed().await?;
    let left = trial.docker.observe().await?;
    let networks = left.networks.into_iter().filter(|network| trial.project.owns(network.labels.as_ref())).filter_map(|network| network.name);
    let objects = left.listed.iter().flat_map(names).map(str::to_owned).chain(networks).chain(left.volumes.into_iter().map(|volume| volume.name));
    assert_eq!(objects.collect::<Vec<_>>(), [trial.project.container_name("carts")], "containers, networks and volumes, of which the data stays");
    timeout(WITHIN, session.wait()).await.map_err(|_| "the session process outlives its last session")??.exit_ok()?;
    Ok(())
}

#[tokio::test]
async fn settings_of_the_youngest_shell_hold_in_every_terminal_until_the_last_session_ends() -> Outcome {
    let (trial, title) = (Checkout::new("settings").await?, secret("TITLE"));
    let site = app("site", image(BUSYBOX)).env("TITLE", &title).env("COLOR", secret("COLOR")).files("/srv/index.html", &title).processes("web", file_server("/srv"));
    trial.declare(&trial.backend().apps(&site))?;
    let recorded = EngineHome::User(trial.home.path()).path(Location::Settings { project: &trial.project.name });
    let printed = async |shell: &[(&str, &str)]| trial.engine(&["exec", &site.address(), "--", "sh", "-c", r#"echo "$TITLE $COLOR""#]).envs(shell.iter().copied()).text().await;

    let _session = trial.session_process().await?;
    let older = Up::start(trial.engine(&["up"]).env("TITLE", "first").env("COLOR", "red")).await?;
    assert_eq!((page(&older.session, &site).await?.as_str(), printed(&[]).await?.as_str()), ("first", "first red\n"));
    let younger = Up::start(trial.engine(&["up"]).env("TITLE", "second")).await?;
    assert_eq!((page(&younger.session, &site).await?.as_str(), printed(&[]).await?.as_str()), ("second", "second red\n"), "a shell that sets one of both");
    assert_eq!(printed(&[("TITLE", "own")]).await?, "own red\n", "a command that sets its own");
    assert_eq!(printed(&[]).await?, "second red\n", "the command after it");
    trial.engine(&["exec", &site.address(), "--", "true"]).env("TITLE", "").refused(ExitCode::DataErr).await.map_err(|failure| format!("a command whose shell clears it: {failure}"))?;

    younger.interrupted().await?;
    assert!(fs_err::exists(&recorded)?, "the settings go with one of two sessions");
    older.interrupted().await?;
    trial.closed().await?;
    assert!(!fs_err::exists(&recorded)?, "the settings outlast the last session");
    Ok(())
}

#[tokio::test]
async fn a_process_gets_the_address_a_command_named_before_and_moves_when_another_program_takes_its_port() -> Outcome {
    const CARTS: &str = "site_carts";
    let (trial, site) = (Checkout::new("taken").await?, site("site", "open").resources("carts", kv()));
    let notes = app("notes", image(BUSYBOX)).env("SITE_URL", site.select("web").url()).processes("web", idle());
    trial.declare(&trial.backend().apps([&site, &notes]))?;
    let named = trial.engine(&["exec", &notes.address(), "--", "sh", "-c", r#"echo "$SITE_URL""#]).through(&trial.path("stopped.sock")).text().await?.trim_end().parse::<Url>()?;

    let _session = trial.session_process().await?;
    let ports = async |session: &Session| -> Outcome<[u16; 2]> {
        let state = trial.state().await?;
        let server = state.services.instances.values().exactly_one().map_err(|held| format!("{} servers for one store", held.count()))?;
        let port = recorded_port(server, zirbana_valkey::PORT)?;
        login(port, CARTS, credential(server, CARTS, Generated::Password)?).await?;
        Ok([served(session, &site)?.port(), port.get()])
    };
    let first = trial.up().await?;
    let former = ports(&first.session).await?;
    assert_eq!(Some(former[0]), named.port(), "the address that a command got without Docker before anything ran");
    first.interrupted().await?;
    trial.closed().await?;

    let taken = until(async || Ok(former.map(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok())), |taken| taken.iter().all(Option::is_some)).await?;
    let second = trial.up().await?;
    let kept = iter::zip(former, ports(&second.session).await?).filter(|(former, port)| former == port).collect::<Vec<_>>();
    assert_eq!(kept, [], "ports that a process and a server share with another program: {taken:?}");
    assert_eq!(page(&second.session, &site).await?, "open", "at the new port");
    let asked = trial.docker.run(container(&second.session, &notes)?, &["sh", "-c", r#"wget -q -T 5 -O - "$SITE_URL""#]).await?;
    assert_eq!(asked, "open", "to a peer that calls the process by its URL");
    second.interrupted().await
}

// --- [COMMANDS]

#[tokio::test]
async fn up_finishes_a_requested_run_whose_caller_is_gone_and_keeps_its_outcome() -> Outcome {
    let trial = Checkout::new("requested").await?;
    let export = Process::new().entry(["sh", "-c", "mkfifo /gate && echo exported && read _ < /gate; exit 3"]).run(ProcessRun::manual());
    let shop = site("shop", "open").processes("export", export);
    trial.declare(&trial.backend().apps(&shop))?;
    let export = shop.select("export").address();
    let _session = trial.session_process().await?;
    let up = trial.up().await?;

    let id = Uuid::new_v4();
    let mut caller = trial.engine(&["workload", "run", &export, "--id", &id.to_string()]).spawn()?;
    let exporting = |held: &ContainerSummary| trial.project.owns(held.labels.as_ref()) && Component::read(held.labels.as_ref()).is_some_and(|read| Address::from(&read).to_string() == export);
    let started = async || -> Outcome<Option<String>> { Ok(trial.docker.running_containers().await?.into_iter().find(exporting).and_then(|held| held.id)) };
    let running = until(started, Option::is_some).await?.ok_or("the requested run never started")?;
    caller.kill().await?;
    trial.docker.run(&running, &["sh", "-c", "until test -p /gate; do sleep 0.05; done; echo > /gate"]).await?;
    settles(async || Ok(trial.docker.container(&running).await?.is_some()), false, "the container of a run that has ended still exists").await?;
    let WorkloadHistory { runs, .. } = trial.answer(&["workload", "runs", &export]).await?;
    assert_matches!(
        runs.as_slice(),
        [WorkloadRun { id: requested, due: None, status: Status::Exited { code: Some(3), output: Some(output), .. }, .. }] if *requested == id && output.trim_end() == "exported",
        "{runs:?}"
    );
    up.interrupted().await
}

#[tokio::test]
async fn a_command_from_a_folder_of_the_project_works_in_the_seeded_database_of_the_session_and_changes_nothing_that_runs() -> Outcome {
    const PRINT: &str = r#"pwd -P && printf '%s\n' "$ZIRBANA_DB_URL" "$ZIRBANA_DB_POOL_URL""#;
    let (trial, db) = (Checkout::new("database").await?, postgres().structure("./schema"));
    let seed = Process::new().entry(["sh", "-c", SEED]).run(ProcessRun::seed(&db)).env("DATABASE_URL", db.pool_url());
    let notes = app("notes", image(ServiceEngine::Postgres.image().to_string())).resources("db", &db).processes("seed", seed);
    let document = trial.backend().apps([&site("site", "served"), &notes]).document()?;
    let evaluations = trial.path("evaluations");
    trial.write("backend.ts", &format!("import {{ appendFileSync }} from 'node:fs';\nappendFileSync({}, '.');\n{}", json!(evaluations), module(&document)))?;
    trial.write("schema/greeting.sql", "create table greeting (word text);")?;

    let up = trial.up().await?;
    assert_eq!(fs_err::read_to_string(evaluations)?, ".", "evaluations of the definition");
    let (running, state) = (trial.docker.components().await?, trial.state().await?);
    let server = database_server(&state)?;

    let printed = trial.engine(&["exec", &notes.address(), "--", "sh", "-c", PRINT]).current_dir(trial.root.path().join("schema")).text().await?;
    let [folder, direct, pooled] = printed.lines().collect_array().ok_or_else(|| format!("a working directory and two URLs, not {printed}"))?;
    assert_eq!(Path::new(folder), fs_err::canonicalize(trial.root.path())?, "an image runs from the definition's directory");
    let [direct, pooled] = [direct, pooled].try_map(str::parse::<PgConnectOptions>)?;
    assert_eq!([direct.get_port(), pooled.get_port()], [recorded_port(server, PORT)?.get(), recorded_port(server, POOLER_PORT)?.get()], "the ports of the server and its pooler");
    sqlx::query("INSERT INTO greeting VALUES ('nested')").execute(&mut PgConnection::connect_with(&direct).await?).await?;
    let words = sqlx::query_scalar::<_, String>("SELECT word FROM greeting ORDER BY word").fetch_all(&mut PgConnection::connect_with(&pooled).await?).await?;
    assert_eq!(words, ["indigo", "nested"], "the row of the seed, which ran once in the declared table, and the one the command wrote");
    assert_eq!(trial.docker.components().await?, running, "the session after the command");
    up.interrupted().await
}

// --- [TELEMETRY]

#[tokio::test]
async fn what_an_app_raises_and_prints_is_found_during_its_session_and_once_after_it_unless_it_reports_elsewhere() -> Outcome {
    const COLLECTOR: &str = "http://collector.example:4318";
    const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
    let (trial, long) = (Checkout::new("telemetry").await?, "a".repeat(40_000));
    let till = format!("head -c {} /dev/zero | tr '\\0' a; echo; exec tail -f /dev/null", long.len());
    let shop = app("shop", image(BUSYBOX))
        .files("/srv/report.sh", REPORTING)
        .processes("web", Process::new().entry(["sh", "/srv/report.sh"]).port(8080))
        .processes("till", Process::new().entry(["sh", "-c", &till]).keep(kill_on_stop()));
    let notes = site("notes", "open").env(ENDPOINT, COLLECTOR);
    trial.declare(&trial.backend().apps([&shop, &notes]))?;
    let _session = trial.session_process().await?;
    let mut up = trial.up().await?;

    let [web, till] = ["web", "till"].map(|process| shop.select(process).address());
    let process = web.parse::<Address>()?;
    let trace = |session: &Session| session.components.get(&process)?.exception.as_ref()?.trace.clone();
    let link = match trace(&up.session) {
        Some(link) => link,
        None => trace(&up.until(|session| trace(session).is_some()).await?).ok_or("the exception names no trace")?,
    };
    let id = link.query_pairs().find_map(|(name, value)| (name == "trace").then(|| value.parse::<Uuid>())).ok_or("the link names no trace")??;
    let traces = reqwest::get(link.join(&format!("/query/traces?trace={}", id.simple()))?).await?.error_for_status()?.json::<Page<Trace>>().await?;
    let spans = traces.records.into_iter().flat_map(|trace| trace.spans).map(|span| (span.name, span.failed, span.service.name, span.service.process)).collect::<Vec<_>>();
    assert_eq!(spans, [("print".to_owned(), true, Some("shop".to_owned()), Some("web".to_owned()))], "spans at {link}");

    let env = trial.docker.container(container(&up.session, &notes)?).await?.and_then(|held| held.inspection.config?.env).unwrap_or_default();
    let exporting = env.iter().filter_map(|entry| entry.split_once('=')).filter(|(name, _)| name.starts_with("OTEL_")).collect::<BTreeMap<_, _>>();
    let names = exporting.keys().copied().collect::<Vec<_>>();
    assert_eq!((names, exporting.get(ENDPOINT).copied()), (vec![ENDPOINT, "OTEL_RESOURCE_ATTRIBUTES", "OTEL_SERVICE_NAME"], Some(COLLECTOR)), "an app with a destination of its own: {env:?}");

    let expected = [format!("machine:local/{till} {long}"), format!("machine:local/{web} opening")];
    settles(async || Ok(trial.engine(&["logs", &shop.address()]).text().await?.lines().sorted().map(str::to_owned).collect::<Vec<_>>()), expected, "`logs` during the session").await?;

    let revision = up.session.revision.clone();
    up.interrupted().await?;
    trial.closed().await?;
    let store = TelemetryStore::new(&trial.path(".zirbana/store/observations.sqlite3"));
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

#[tokio::test]
async fn up_uses_a_database_of_another_team_and_changes_its_schema_once_the_definition_says_so() -> Outcome {
    let (ledger, trial, db) = (Ledger::of_another_team().await?, Checkout::new("bound").await?, postgres().structure("./sql"));
    let api = api(&db);
    let (database, [fill, migrate, web]) = (api.select(&db).address()?, ["fill", "migrate", "web"].map(|process| api.select(process).address()));
    trial.write("sql/notes.sql", TABLE)?;
    let declare = |schema: SchemaAuthority| {
        let endpoint = ExternalEndpoint::new(ExternalEndpointFields::new().url(ledger.url.as_str()), "ledger/staging").schema(schema);
        trial.declare(&trial.backend().apps(&api).local(local().overrides(override_(&api).resources("db", Binding::endpoint(endpoint)))))
    };
    let left_out = |session: &Session| -> Outcome<Vec<String>> { Ok(external(session, &database)?.refused.keys().map(ToString::to_string).collect()) };
    declare(SchemaAuthority::Read)?;
    let mut up = trial.up().await?;
    let External { endpoint, login, owner, .. } = external(&up.session, &database)?;
    assert_eq!((endpoint, login.as_deref(), owner.to_string().as_str()), (&ledger.place, Some("ledger_db"), "ledger/staging"));
    assert_eq!((left_out(&up.session)?, ledger.tables().await?), (vec![fill.clone(), migrate], 0), "tasks left out, and tables of the other team, whose database the app only reads");

    declare(SchemaAuthority::Reconcile)?;
    let reconciled = up.edited().await?;
    assert_eq!((left_out(&reconciled)?, ledger.tables().await?), (vec![fill], 1), "once the app may change it");
    assert_eq!(trial.docker.addresses().await?, [web], "containers, without a server for the database");
    up.interrupted().await
}

#[tokio::test]
async fn a_checkout_on_a_branch_brings_its_schema_there_and_runs_no_server_of_its_own() -> Outcome {
    let (ledger, trial, db) = (Ledger::of_another_team().await?, Checkout::new("branched").await?, postgres().structure("./sql"));
    let api = api(&db);
    trial.write("sql/notes.sql", TABLE)?;
    trial.declare(&trial.backend().apps(&api))?;
    let address = api.select(&db).address()?;
    let (database, production, now) = (address.parse::<Address>()?, literal!(Name, "production"), Timestamp::now());
    let branch = BranchedDatabase { url: ledger.url.clone(), environment: production.clone().into(), expires: Some(now + SignedDuration::from_hours(1)) };
    let source = CopySource::Branch { name: production.into(), archive: Uuid::nil(), server: "old-sea-7/br-archive-2".to_owned() };
    let published = PublishedCopy { resources: [(database.clone(), CopiedResource { source, captured: now, .. })].into(), schedules: None, expires: None };
    let claim = trial.store.open(&literal!(Name, LOCAL), zirbana_state::Scope::everything(), &holder("copy")).await?;
    let copying = claim.update(|state| {
        let (folder, databases) = (trial.root.path().into(), [(database.clone(), branch.clone())].into());
        state.checkout = Some(checkouts::Checkout { folder, disk: None, docker: None, guest: None, databases, .. });
        state.copy = Some(DataCopy::Published(published.clone()));
        Outcome::Ok(())
    });
    copying.await?;
    claim.release().await?;

    let up = trial.up().await?;
    let External { endpoint, owner, .. } = external(&up.session, &address)?;
    assert_eq!((endpoint, owner.to_string().ends_with("/production")), (&ledger.place, true), "database that the session names");
    let printed = trial.engine(&["exec", &api.address(), "--", "printenv", "ZIRBANA_DB_URL"]).text().await?;
    assert!(printed.contains(&ledger.place), "address that a command of the app gets: {printed}");
    assert_eq!(trial.docker.addresses().await?, [api.select("web").address()], "containers, without a server for the database");
    assert_eq!(ledger.tables().await?, 1, "tables on the branch");
    up.interrupted().await
}

#[tokio::test]
async fn programs_find_the_stated_authority_of_a_server_elsewhere_and_up_names_a_prefix_its_login_may_not_use() -> Outcome {
    const SESSIONS: &str = r#"cat "$ZIRBANA_SESSIONS_AUTHORITY""#;
    let (staging, trial) = (Checkout::new("staging").await?, Checkout::new("trusted").await?);
    let issued = generate_simple_self_signed(["127.0.0.1".to_owned()])?;
    let (authority, key) = (issued.cert.pem(), SecretString::from(issued.signing_key.serialize_pem()));
    let [root, password] = ["root", "password"].map(SecretString::from);
    let administrator = Login { user: ADMINISTRATOR, password: &root };
    let (docker, engine) = (&staging.docker, Engine::Valkey);
    let config = ServerConfig { engine, storage: Storage::Memory, administrator, certificate: Some(Certificate { chain: &authority, key: &key }), .. };
    let spec = config.container(&staging.project, "keys", zirbana_docker_tests::image(&engine.to_string())?.parse()?, None)?;
    Box::pin(docker.install(&spec)).await?;
    let server = Container { docker, name: &spec.name, engine };
    let scope = Scope::Namespace { name: "shop", access: Access::Write };
    server.issue(administrator, Login { user: "shop", password: &password }, scope, WITHIN).await.map_err(|failures| format!("{failures:?}"))?;
    let port = docker.container(&spec.name).await?.and_then(|container| container.endpoint(TLS_PORT, |_| true)).ok_or("Docker published no port for TLS")?.port();

    let fields = ExternalEndpointFields::new().url(format!("rediss://shop:password@127.0.0.1:{port}")).authority(authority.as_str());
    let bound = |fields: ExternalEndpointFields| Binding::endpoint(ExternalEndpoint::new(fields, "shop/staging"));
    let web = Process::new().entry(["sh", "-c", &format!("{SESSIONS} > /tmp/index.html && exec httpd -f -p 8080 -h /tmp")]).port(8080).keep(kill_on_stop());
    let (sessions, carts) = (cache(), kv());
    let api = app("api", image(BUSYBOX)).resources("sessions", &sessions).resources("carts", &carts).processes("web", web);
    let elsewhere = override_(&api).resources("sessions", bound(fields.clone())).resources("carts", bound(fields.prefix(key_prefix("shop"))));
    trial.declare(&trial.backend().apps(&api).local(local().overrides(elsewhere)))?;
    let up = trial.up().await?;
    let printed = trial.engine(&["exec", &api.address(), "--", "sh", "-c", SESSIONS]).text().await?;
    assert_eq!((page(&up.session, &api).await?, printed), (authority.clone(), authority), "certificates that a container and a command read");
    let requests = [api.select(&sessions).address()?, api.select(&carts).address()?];
    let denied = requests.each_ref().try_map(|request| external(&up.session, request).map(|external| external.denied_prefix.as_deref()))?;
    assert_eq!(denied, [Some(""), None], "every key, and the prefix the login has");
    up.interrupted().await
}
