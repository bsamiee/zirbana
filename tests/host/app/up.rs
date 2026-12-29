use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};

use bollard::models::ExecConfig;
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use url::Url;
use uuid::Uuid;
use zirbana::reference::{Address, Segment};
use zirbana_deployment::host::ownership::{Component, NAMESPACE, checkout, checkout_name};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, Phase, Session};
use zirbana_docker::DockerError;
use zirbana_docker_tests::Object;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::{POOLER_PORT, PORT};
use zirbana_telemetry::storage::{BatchFilter, Page, Query, Trace};
use zirbana_telemetry::{ServiceIdentity, Signal, TelemetryStore};

use crate::support::checkout::{Checkout, Up, serving, whole};
use crate::support::endpoint::local_docker;
use crate::support::services::recorded_port;
use crate::support::{BUSYBOX, own, own_project, session_on, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const HANGS: &str = "exec sleep 600";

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

const START: &str = "exec httpd -f -p 8080 -h /shop";

const WITHIN: Duration = Duration::from_secs(30);

const WORKER: &str = "app:worker/process:web";

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn site(trial: &Checkout, page: &str) -> Result<Value, Box<dyn Error>> {
    own(&trial.docker, &[Object::Image(&format!("{NAMESPACE}/{}/*", trial.project))])?;
    let public = trial.root.path().join("public");
    fs_err::create_dir(&public)?;
    fs_err::write(public.join("index.html"), page)?;
    Command::new("git").args(["init", "--quiet"]).arg(trial.root.path()).status()?.exit_ok()?;
    Ok(json!({ "id": "app:site", "source": { "files": { "folder": "public" } } }))
}

fn httpd() -> Value { json!({ "entry": ["httpd", "-f", "-p", "8080", "-h", "/srv"], "port": 8080, "keep": { "stop": { "signal": "KILL" } } }) }

pub(super) fn printing(name: &str, page: &str) -> Value {
    json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "files": { "/srv/index.html": page }, "processes": { "web": httpd() } })
}

fn with(app: &Value, fields: &Value) -> Value { [app, fields].into_iter().filter_map(Value::as_object).flatten().map(|(name, value)| (name.clone(), value.clone())).collect() }

fn compiling(trial: &Checkout, files: &[(&str, &str)]) -> Result<Value, Box<dyn Error>> {
    own(&trial.docker, &[Object::Image(&format!("{NAMESPACE}/{}/*", trial.project))])?;
    let recipe = format!("FROM {BUSYBOX}\nCOPY . /shop\nRUN sh /shop/build.sh\nCMD [\"sh\", \"/shop/start.sh\"]\n");
    fs_err::create_dir(trial.root.path().join("shop"))?;
    let common = [("Dockerfile", recipe.as_str()), ("build.sh", "echo first > /shop/index.html"), ("start.sh", START)];
    common.iter().chain(files).try_for_each(|(name, text)| write(trial, &format!("shop/{name}"), text))?;
    let web = json!({ "port": 8080, "keep": { "ready": { "http": "/", "within": "3s" }, "stop": { "signal": "KILL" } } });
    Ok(json!({ "id": "app:shop", "source": { "dockerfile": { "path": "shop/Dockerfile" } }, "processes": { "web": web } }))
}

fn write(trial: &Checkout, file: &str, text: &str) -> std::io::Result<()> { fs_err::write(trial.root.path().join(file), text) }

fn update<'session>(session: &'session Session, component: &Address) -> Option<&'session Phase> { session.components.get(component)?.update.as_ref() }

pub(super) async fn page(session: &Session, process: &str) -> Result<String, Box<dyn Error>> {
    let port = serving(session, process)?.ports.first().ok_or("the process serves no port")?;
    Ok(reqwest::get(format!("http://{}/", port.host)).await?.error_for_status()?.text().await?)
}

async fn components(trial: &Checkout) -> Result<BTreeSet<Address>, DockerError> {
    let containers = trial.docker.project_containers(&trial.project).await?;
    Ok(containers.iter().filter_map(|container| Component::read(container.labels.as_ref())).map(|component| Address::from(&component)).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ACCOUNTS]

#[rstest]
#[case::suppliers_of_a_cached_image(|trial: &Checkout, sealed: &Value| Ok(json!({ "apps": [printing("site", trial.backend.as_ref())], "secrets": { "suppliers": sealed } })))]
#[case::application_of_a_static_site(|trial: &Checkout, sealed: &Value| {
    let telemetry = json!({ "endpoint": "http://collector.example:4318", "headers": { "authorization": "COLLECTOR_LOGIN" } });
    Ok(json!({ "apps": [site(trial, trial.backend.as_ref())?], "secrets": { "application": sealed }, "telemetry": telemetry }))
})]
#[tokio::test]
async fn an_app_starts_without_the_account_it_takes_nothing_from(#[case] declare: fn(&Checkout, &Value) -> Result<Value, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "accounts")?;
    trial.define(&declare(&trial, &json!({ "sealedFile": { "file": "absent.age", "identity": { "file": "absent.identity" } } }))?)?;
    let up = trial.up().await?;
    whole(&up.session)?;
    assert_eq!(page(&up.session, SITE).await?, trial.backend.as_ref());
    up.interrupted().await
}

// --- [SHARING]

#[tokio::test]
async fn exec_from_an_app_folder_reuses_the_database_of_an_up_at_the_project_root() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "up")?;
    let notes = json!({
        "id": "app:notes", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": { "structure": "./schema" } } },
        "processes": { "seed": { "entry": ["sh", "-c", SEED], "run": { "seed": "db" }, "env": { "DATABASE_URL": { "output": { "from": "app:notes/database:db", "field": "poolUrl" } } } } }
    });
    trial.define(&json!({ "apps": [site(&trial, "served")?, notes] }))?;
    fs_err::create_dir(trial.root.path().join("schema"))?;
    write(&trial, "schema/greeting.sql", "create table greeting (word text);")?;
    let (definition, evaluations) = (trial.root.path().join("backend.ts"), trial.home.path().join("evaluations"));
    let counting = format!("import {{ appendFileSync }} from 'node:fs';\nappendFileSync({}, '.');\n{}", json!(evaluations), fs_err::read_to_string(&definition)?);
    fs_err::write(definition, counting)?;
    let held = async || Ok::<_, DockerError>(docker.project_containers(&trial.project).await?.into_iter().filter_map(|container| container.id).collect::<BTreeSet<_>>());

    let mut session = session_on(trial.home.path(), &docker, false).await?;
    let up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    assert_eq!((page(&up.session, SITE).await?.as_str(), fs_err::read_to_string(evaluations)?.as_str()), ("served", "."), "the built site, and evaluations of the definition");
    let serving = held().await?;
    let services = trial.state().await?.services;
    let server = services.instances.values().filter(|node| node.ports.contains_key(&PORT)).exactly_one().map_err(|servers| format!("expected one PostgreSQL server, found {}", servers.count()))?;

    let printed = succeeded(
        trial.engine(&["exec", "app:notes", "--", "sh", "-c", r#"pwd -P && printf '%s\n' "$ZIRBANA_DB_URL" "$ZIRBANA_DB_POOL_URL""#])?.current_dir(trial.root.path().join("public")).output().await?,
    )?;
    let [folder, direct, pooled] = printed.lines().collect_array().ok_or("exec must report its working directory and both database URLs")?;
    assert_eq!(Path::new(folder), fs_err::canonicalize(trial.root.path())?, "an image runs from the definition's directory");
    let (direct, pooled) = (direct.parse::<PgConnectOptions>()?, pooled.parse::<PgConnectOptions>()?);
    assert_eq!([direct.get_port(), pooled.get_port()], [recorded_port(server, PORT)?.get(), recorded_port(server, POOLER_PORT)?.get()], "exec uses both ports opened by up");
    let mut writer = PgConnection::connect_with(&direct).await?;
    let mut reader = PgConnection::connect_with(&pooled).await?;
    let original = sqlx::query_scalar::<_, String>("SELECT word FROM greeting").fetch_all(&mut writer).await?;
    sqlx::query("INSERT INTO greeting VALUES ('nested')").execute(&mut writer).await?;
    let shared = sqlx::query_scalar::<_, String>("SELECT word FROM greeting ORDER BY word").fetch_all(&mut reader).await?;
    assert_eq!(original, ["indigo"], "the seed inserted one row after the declared table was there");
    assert_eq!(shared, ["indigo", "nested"], "the pool sees the seed and the write through the direct connection");
    let (closed_writer, closed_reader) = tokio::join!(writer.close(), reader.close());
    closed_writer.and(closed_reader)?;
    assert_eq!((held().await?, page(&up.session, SITE).await?.as_str()), (serving, "served"), "the session goes on as before `exec`");

    up.interrupted().await?;
    timeout(WITHIN, session.wait()).await??.exit_ok()?;
    let left = docker.observe_project(&trial.project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    let networks = left.networks.iter().filter(|network| trial.project.owns(network.labels.as_ref())).count();
    assert_eq!((left.containers.len(), networks, left.volumes.len()), (0, 0, 1), "containers, networks and the database's volume");
    assert!(left.volumes.iter().all(|volume| trial.project.owns_volume(volume, None)), "the checkout owns the database volume between sessions");
    Ok(())
}

#[tokio::test]
async fn sessions_of_two_terminals_start_what_each_needs_and_share_its_server() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "selected")?;
    let [site, worker] = ["site", "worker"].map(|name| with(&printing(name, name), &json!({ "resources": { "carts": { "kv": {} } } })));
    let shared = json!({ "instances": [{ "service": "kv", "id": "instance:carts" }] });
    trial.define(&json!({ "apps": [site, worker, printing("notes", "idle")], "local": shared }))?;
    let _session = session_on(trial.home.path(), &trial.docker, false).await?;
    let processes = [SITE.parse::<Address>()?, WORKER.parse()?, NOTES.parse()?];
    let present = async || {
        let components = components(&trial).await?;
        let servers = components.iter().filter(|component| matches!(component.root(), Segment::Instance(_))).count();
        Ok::<_, DockerError>((processes.each_ref().map(|process| components.contains(process)), servers))
    };

    let first = Up::start(&mut trial.engine(&["up", "app:site"])?).await?;
    let second = Up::start(&mut trial.engine(&["up", "app:worker"])?).await?;
    whole(&first.session)?;
    whole(&second.session)?;
    assert_eq!(present().await?, ([true, true, false], 1), "processes and servers of both");
    assert_eq!((page(&first.session, SITE).await?.as_str(), page(&second.session, WORKER).await?.as_str()), ("site", "worker"));

    first.interrupted().await?;
    let leaving = async {
        while present().await?.0[0] {
            sleep(Duration::from_millis(100)).await;
        }
        present().await
    };
    assert_eq!(timeout(WITHIN, leaving).await??, ([false, true, false], 1), "processes and servers after the first ended");
    assert_eq!(page(&second.session, WORKER).await?, "worker");
    second.interrupted().await
}

#[tokio::test]
async fn a_command_with_nothing_to_start_leaves_docker_alone_and_names_the_address_its_peer_gets_later() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "peer")?;
    let caller = with(&printing("caller", "idle"), &json!({ "env": { "NOTES_URL": { "output": { "from": NOTES, "field": "url" } } } }));
    trial.define(&json!({ "apps": [caller, printing("notes", "idle")] }))?;
    let stopped = format!("unix://{}", trial.home.path().join("stopped.sock").display());
    let mut exec = trial.engine(&["exec", "app:caller", "--", "sh", "-c", r#"echo "$NOTES_URL"; cat"#])?.env("DOCKER_HOST", stopped).stdin(Stdio::piped()).spawn()?;
    let mut printed = BufReader::new(exec.stdout.take().ok_or("`exec` has no output")?).lines();
    let url = timeout(WITHIN, printed.next_line()).await??.ok_or("`exec` ended before its command ran")?.parse::<Url>()?;

    let port = url.port().ok_or("the address names no port")?;
    let called = timeout(Duration::from_secs(5), TcpStream::connect((url.host_str().ok_or("the address names no host")?, port))).await?;
    assert_eq!(called.err().map(|failure| failure.kind()), Some(ErrorKind::ConnectionRefused), "{url}");
    let up = trial.up().await?;
    assert_eq!(serving(&up.session, NOTES)?.ports.first().map(|published| published.host.port()), Some(port), "{url}");
    drop(exec.stdin.take());
    exec.wait().await?.exit_ok()?;
    up.interrupted().await
}

#[tokio::test]
async fn settings_of_the_youngest_shell_hold_in_every_terminal_until_the_last_session_ends() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "settings")?;
    let [title, color] = ["TITLE", "COLOR"].map(|name| json!({ "secret": { "name": name } }));
    let site = with(&printing("site", ""), &json!({ "files": { "/srv/index.html": { "content": title } }, "env": { "TITLE": title, "COLOR": color } }));
    trial.define(&json!({ "apps": [site] }))?;
    let settings = EngineHome::User(trial.home.path()).path(Location::Settings { project: &trial.project.name });
    let printed = async |shell: &[(&str, &str)]| succeeded(trial.engine(&["exec", "app:site", "--", "sh", "-c", r#"echo "$TITLE $COLOR""#])?.envs(shell.iter().copied()).output().await?);

    let mut session = session_on(trial.home.path(), &trial.docker, false).await?;
    let older = Up::start(trial.engine(&["up"])?.env("TITLE", "first").env("COLOR", "red")).await?;
    assert_eq!((page(&older.session, SITE).await?.as_str(), printed(&[]).await?.as_str()), ("first", "first red\n"));
    let younger = Up::start(trial.engine(&["up"])?.env("TITLE", "second")).await?;
    whole(&younger.session)?;
    assert_eq!((page(&younger.session, SITE).await?.as_str(), printed(&[]).await?.as_str()), ("second", "second red\n"), "a shell that sets one of both");
    assert_eq!((printed(&[("TITLE", "own")]).await?.as_str(), printed(&[]).await?.as_str()), ("own red\n", "second red\n"), "a command that sets its own, and the next one");

    assert!(fs_err::exists(&settings)?);
    younger.interrupted().await?;
    older.interrupted().await?;
    timeout(WITHIN, session.wait()).await??.exit_ok()?;
    assert!(!fs_err::exists(&settings)?, "the settings outlast the last session");
    Ok(())
}

#[tokio::test]
async fn a_killed_up_takes_its_containers_and_network_along_and_leaves_the_session_beside_it() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "killed")?;
    let beside = trial.beside()?;
    trial.define(&json!({ "apps": [printing("site", "killed")] }))?;
    beside.define(&json!({ "apps": [printing("site", "beside")] }))?;
    let _session = session_on(trial.home.path(), &trial.docker, false).await?;
    let (up, other) = (trial.up().await?, beside.up().await?);
    up.killed().await?;
    let left = async {
        loop {
            let left = trial.docker.observe_project(&trial.project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
            match (left.containers.as_slice(), left.networks.iter().filter(|network| trial.project.owns(network.labels.as_ref())).count()) {
                ([], 0) => break Ok::<_, Box<dyn Error>>(()),
                _ => sleep(Duration::from_millis(100)).await,
            }
        }
    };
    timeout(WITHIN, left).await??;
    assert_eq!(page(&other.session, SITE).await?, "beside");
    other.interrupted().await
}

// --- [BUILDS]

#[tokio::test]
async fn the_first_build_of_a_checkout_reads_the_address_its_program_is_served_at() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "builds")?;
    let source = json!({ "dockerfile": { "path": "Dockerfile", "env": { "ORIGIN": { "output": { "from": "app:site/process:web", "field": "publicUrl" } } } } });
    let app = json!({ "id": site(&trial, "unread")?.get("id"), "source": source, "processes": { "web": { "port": 8080 } } });
    let recipe = format!("FROM {BUSYBOX}\nARG ORIGIN\nRUN mkdir /www && printf %s \"$ORIGIN\" > /www/index.html\nCMD [\"httpd\", \"-f\", \"-p\", \"8080\", \"-h\", \"/www\"]\n");
    fs_err::write(trial.root.path().join("Dockerfile"), recipe)?;
    trial.define(&json!({ "apps": [app] }))?;

    let up = trial.up().await?;
    let origin = reqwest::get(format!("http://{}/", up.address)).await?.error_for_status()?.text().await?;
    assert_eq!(origin.parse::<Url>()?.port(), Some(up.address.port()), "{origin}");
    up.interrupted().await
}

// --- [EDITS]

#[tokio::test]
async fn an_edit_replaces_its_own_app_alone_and_an_undone_one_brings_back_what_served() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "edits")?;
    trial.define(&json!({ "apps": [site(&trial, "first")?, printing("notes", "beside")] }))?;
    let write = |text: &str| write(&trial, "public/index.html", text);
    let mut up = trial.up().await?;
    whole(&up.session)?;

    write("second")?;
    let second = up.reports.edited(&up.session).await?;
    assert_eq!(page(&second, SITE).await?, "second");
    write("third")?;
    let third = up.reports.edited(&second).await?;
    assert_eq!(page(&third, SITE).await?, "third");

    let process = SITE.parse()?;
    write("fourth")?;
    up.reports.until(|session| update(session, &process).is_some()).await?;
    write("third")?;
    let undone = up.reports.until(|session| session.settled && session.revision == third.revision).await?;
    whole(&undone)?;
    assert_eq!(page(&undone, SITE).await?, "third", "after an edit that was undone while its container started");

    let beside = serving(&undone, NOTES)?;
    assert_eq!(beside, serving(&up.session, NOTES)?);
    assert!(trial.running().await?.values().any(|id| Some(id) == beside.container.as_ref()), "the app beside it: {beside:?}");
    up.interrupted().await
}

#[tokio::test]
async fn up_follows_its_definition_and_keeps_what_serves_beside_one_it_refuses() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "definition")?;
    let renamed = unique("renamed").parse()?;
    let other = checkout(&renamed, &fs_err::canonicalize(trial.root.path())?);
    own_project(&trial.docker, &other.name)?;
    let (site, notes) = (printing("site", "first"), printing("notes", "beside"));
    trial.define(&json!({ "apps": [site, notes] }))?;
    let mut up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    let before = trial.running().await?;

    write(&trial, "backend.ts", "export default {")?;
    let refused = up.reports.until(|session| session.settled && session.failure.is_some()).await?;
    assert_eq!((trial.running().await?, page(&refused, SITE).await?.as_str()), (before.clone(), "first"), "beside {:?}", refused.failure);
    trial.define(&json!({ "backend": renamed, "apps": [site, notes] }))?;
    up.reports.until(|session| !session.settled).await?;
    let moved = up.reports.until(|session| session.settled).await?;
    assert_eq!((trial.running().await?, trial.docker.project_containers(&other).await?), (before.clone(), Vec::new()), "beside {:?}", moved.failure);

    trial.define(&json!({ "apps": [site] }))?;
    let alone = up.reports.until(|session| session.settled && session.failure.is_none()).await?;
    assert_eq!((serving(&alone, NOTES).ok(), trial.running().await?.len()), (None, before.len() - 1), "an app that left the definition");
    trial.define(&json!({ "apps": [printing("site", "second"), notes] }))?;
    let both = up.reports.edited(&alone).await?;
    whole(&both)?;
    assert_eq!((page(&both, SITE).await?.as_str(), page(&both, NOTES).await?.as_str()), ("second", "beside"), "an app that came back");
    up.interrupted().await
}

#[tokio::test]
async fn a_process_and_a_container_go_with_their_declaration_while_their_app_stays() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "leaving")?;
    let site = printing("site", "open");
    let extra = json!({ "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } });
    let wider = with(&site, &json!({ "processes": { "web": httpd(), "extra": extra } }));
    let search = json!({ "id": "container:search", "image": BUSYBOX, "command": ["httpd", "-f"], "keep": { "stop": { "signal": "KILL" } } });
    trial.define(&json!({ "apps": [wider], "local": { "containers": [search] } }))?;
    let mut up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    let before = trial.running().await?;

    trial.define(&json!({ "apps": [site] }))?;
    let left = up.reports.edited(&up.session).await?;
    whole(&left)?;
    let gone = ["app:site/process:extra", "container:search"].map(|workload| serving(&left, workload).is_err());
    assert_eq!((gone, before.len() - trial.running().await?.len()), ([true; 2], 2), "in the session, and containers fewer than {before:?}");
    assert_eq!((page(&left, SITE).await?.as_str(), serving(&left, SITE)?), ("open", serving(&up.session, SITE)?));
    up.interrupted().await
}

#[tokio::test]
async fn a_repaired_file_outside_git_ends_the_failure_it_caused() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "ignored")?;
    trial.define(&json!({ "apps": [printing("site", "<title>")] }))?;
    let definition = fs_err::read_to_string(trial.root.path().join("backend.ts"))?.replace(r#""<title>""#, "title");
    let reading = "import { readFileSync } from 'node:fs';\nconst title = readFileSync('title.txt', 'utf8');\nif (title === '') throw new Error('no title');\n";
    [(".gitignore", "title.txt\n"), ("title.txt", "open"), ("backend.ts", &format!("{reading}{definition}"))].into_iter().try_for_each(|(file, text)| write(&trial, file, text))?;
    Command::new("git").args(["init", "--quiet"]).arg(trial.root.path()).status()?.exit_ok()?;
    let mut up = Up::start(&mut trial.engine(&["up"])?).await?;

    write(&trial, "title.txt", "")?;
    let broken = up.reports.until(|session| session.settled && session.failure.is_some()).await?;
    assert_eq!(page(&broken, SITE).await?, "open", "beside {:?}", broken.failure);
    write(&trial, "title.txt", "open")?;
    let repaired = up.reports.until(|session| session.settled && session.failure.is_none()).await?;
    whole(&repaired)?;
    assert_eq!(page(&repaired, SITE).await?, "open");
    up.interrupted().await
}

#[tokio::test]
async fn sessions_of_two_terminals_take_one_edit_without_a_crash() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "terminals")?;
    trial.define(&json!({ "apps": [printing("site", "first")] }))?;
    let mut first = Up::start(&mut trial.engine(&["up"])?).await?;
    let mut second = Up::start(&mut trial.engine(&["up"])?).await?;
    trial.define(&json!({ "apps": [printing("site", "second")] }))?;
    let process = SITE.parse::<Address>()?;
    let has_crashed = |session: &Session| matches!(session.components.get(&process).map(|component| &component.current), Some(Current::Exited { .. }));
    let followed = async |up: &mut Up| {
        let session = up.reports.until(|session| has_crashed(session) || session.settled && session.revision != up.session.revision).await?;
        whole(&session)?;
        Ok::<_, Box<dyn Error>>((has_crashed(&session), page(&session, SITE).await?))
    };
    let (one, other) = tokio::join!(followed(&mut first), followed(&mut second));
    assert_eq!([one?, other?], [(false, "second".to_owned()), (false, "second".to_owned())], "a crash, and the page");
    first.interrupted().await?;
    second.interrupted().await
}

#[tokio::test]
async fn an_app_with_a_wrong_build_argument_keeps_serving_and_holds_back_no_edit_beside_it() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "argument")?;
    let (shop, site) = (compiling(&trial, &[])?, site(&trial, "first")?);
    let define = |shop: &Value| trial.define(&json!({ "apps": [shop, site, printing("notes", "idle")] }));
    define(&shop)?;
    let mut up = Up::start(&mut trial.engine(&["up", "app:shop", "app:site"])?).await?;
    whole(&up.session)?;

    let origin = json!({ "output": { "from": NOTES, "field": "publicUrl" } });
    define(&with(&shop, &json!({ "source": { "dockerfile": { "path": "shop/Dockerfile", "env": { "ORIGIN": origin } } } })))?;
    let artifacts = "app:shop/artifacts".parse()?;
    let wrong = up.reports.edited(&up.session).await?;
    assert_matches!((&wrong.failure, update(&wrong, &artifacts)), (None, Some(Phase::Failed { .. })), "{wrong:?}");
    write(&trial, "public/index.html", "second")?;
    let beside = up.reports.edited(&wrong).await?;
    assert_eq!((page(&beside, SITE).await?.as_str(), page(&beside, SHOP).await?.as_str()), ("second", "first\n"));
    assert_eq!(serving(&beside, SHOP)?, serving(&up.session, SHOP)?, "the last version of the app with the argument");
    up.interrupted().await
}

#[tokio::test]
async fn an_edit_arrives_in_a_folder_that_an_identical_one_replaced() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "replaced")?;
    trial.define(&json!({ "apps": [printing("site", "open")] }))?;
    let notes = trial.root.path().join("notes");
    fs_err::create_dir(&notes)?;
    write(&trial, "notes/today.txt", "first")?;
    let mut up = trial.up().await?;

    fs_err::rename(&notes, trial.home.path().join("aside"))?;
    fs_err::create_dir(&notes)?;
    write(&trial, "notes/today.txt", "first")?;
    sleep(Duration::from_secs(1)).await;
    write(&trial, "notes/today.txt", "second")?;
    whole(&up.reports.edited(&up.session).await?)?;
    up.interrupted().await
}

#[rstest]
#[case::a_build_that_never_ends("build.sh", "echo second > /shop/index.html", "app:shop/artifacts", |phase: &Phase| matches!(phase, Phase::Preparing))]
#[case::a_program_that_never_answers("start.sh", "echo second > /shop/index.html; exec httpd -f -p 8080 -h /shop", "app:shop/process:web", |phase: &Phase| matches!(phase, Phase::Failed { .. }))]
#[tokio::test]
async fn a_version_that_cannot_serve_leaves_the_earlier_one_and_gives_way_to_the_next_edit(
    #[case] script: &str,
    #[case] repaired: &str,
    #[case] component: Address,
    #[case] is_stuck: fn(&Phase) -> bool,
) -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "stuck")?;
    trial.define(&json!({ "apps": [compiling(&trial, &[])?] }))?;
    let script = format!("shop/{script}");
    let mut up = trial.up().await?;
    whole(&up.session)?;

    write(&trial, &script, HANGS)?;
    let stuck = up.reports.until(|session| session.revision != up.session.revision && update(session, &component).is_some_and(is_stuck)).await?;
    assert_eq!((serving(&stuck, SHOP)?, page(&stuck, SHOP).await?.as_str()), (serving(&up.session, SHOP)?, "first\n"));
    write(&trial, &script, repaired)?;
    let next = up.reports.edited(&stuck).await?;
    whole(&next)?;
    assert_eq!(page(&next, SHOP).await?, "second\n");

    write(&trial, "shop/build.sh", HANGS)?;
    let artifacts = "app:shop/artifacts".parse()?;
    up.reports.until(|session| matches!(update(session, &artifacts), Some(Phase::Preparing))).await?;
    up.interrupted().await
}

#[tokio::test]
async fn a_release_task_runs_again_for_an_edit_of_its_own_inputs_alone() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "inputs")?;
    let web = json!({ "entry": ["httpd", "-f", "-p", "8080", "-h", "/runs"], "port": 8080, "mounts": { "/runs": "volume:runs" } });
    let migrate = json!({ "entry": ["sh", "-c", "echo ran >> /runs/index.html"], "run": "release", "inputs": ["migrations"], "mounts": { "/runs": "volume:runs" } });
    let shop = json!({ "id": "app:shop", "source": { "image": { "reference": BUSYBOX } }, "processes": { "web": web, "migrate": migrate } });
    trial.define(&json!({ "apps": [shop], "local": { "volumes": [{ "id": "volume:runs" }] } }))?;
    fs_err::create_dir(trial.root.path().join("migrations"))?;
    write(&trial, "migrations/1.sql", "select 1;")?;
    let mut up = trial.up().await?;
    assert_eq!(page(&up.session, SHOP).await?, "ran\n");

    write(&trial, "notes.txt", "beside")?;
    let beside = up.reports.edited(&up.session).await?;
    assert_eq!(page(&beside, SHOP).await?, "ran\n", "after an edit beside its inputs");
    write(&trial, "migrations/2.sql", "select 2;")?;
    let migrated = up.reports.edited(&beside).await?;
    whole(&migrated)?;
    assert_eq!(page(&migrated, SHOP).await?, "ran\nran\n");
    up.interrupted().await
}

// --- [FAILURES]

#[tokio::test]
async fn an_app_waits_for_one_that_does_not_build_and_starts_once_it_does() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "waiting")?;
    let caller = with(&printing("caller", "called"), &json!({ "processes": { "web": with(&httpd(), &json!({ "after": [SHOP] })) } }));
    trial.define(&json!({ "apps": [compiling(&trial, &[("build.sh", "exit 1")])?, caller, printing("notes", "beside")] }))?;
    let [artifacts, waiting] = ["app:shop/artifacts".parse()?, "app:caller/process:web".parse()?];
    let mut up = trial.up().await?;
    assert_matches!((update(&up.session, &artifacts), update(&up.session, &waiting)), (Some(Phase::Failed { .. }), Some(Phase::Withheld { needs })) if needs.len() == 1, "{:?}", up.session);
    assert_eq!(page(&up.session, NOTES).await?, "beside");

    write(&trial, "shop/build.sh", "echo repaired > /shop/index.html")?;
    let repaired = up.reports.edited(&up.session).await?;
    whole(&repaired)?;
    assert_eq!((page(&repaired, SHOP).await?.as_str(), page(&repaired, "app:caller/process:web").await?.as_str()), ("repaired\n", "called"));
    up.interrupted().await
}

#[tokio::test]
async fn a_process_that_ends_is_reported_with_its_last_lines_and_serves_again_at_its_address() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "crash")?;
    let entry = ["sh", "-c", "trap 'echo out of paper; exit 3' TERM; httpd -f -p 8080 -h /srv & wait"];
    let processes = json!({ "web": { "entry": entry, "port": 8080 }, "migrate": { "entry": ["true"], "run": "release", "inputs": ["migrations"] } });
    let shop = with(&printing("shop", "open"), &json!({ "processes": processes }));
    trial.define(&json!({ "apps": [shop] }))?;
    fs_err::create_dir(trial.root.path().join("migrations"))?;
    write(&trial, "migrations/1.sql", "select 1;")?;
    let mut up = trial.up().await?;
    let (first, process) = (serving(&up.session, SHOP)?, SHOP.parse::<Address>()?);
    let container = first.container.as_deref().ok_or("the session names no container")?;
    let has_ended = |session: &Session| matches!(session.components.get(&process).map(|component| &component.current), Some(Current::Exited { output, .. }) if !output.is_empty());

    let crash = ["sh", "-c", "(sleep 0.2; kill 1) > /dev/null 2>&1 &"].map(str::to_owned);
    trial.docker.output(container, ExecConfig { cmd: Some(crash.into()), ..ExecConfig::default() }).await?;
    let crashed = up.reports.until(has_ended).await?;
    assert_matches!(
        crashed.components.get(&process).map(|component| (&component.current, &component.update)),
        Some((Current::Exited { status: Some(3), output, .. }, None)) if output.last().is_some_and(|line| line == "out of paper"),
        "{crashed:?}"
    );
    let returned = up.reports.until(|session| serving(session, SHOP).is_ok_and(|serving| serving.restarts == 1)).await?;
    assert_eq!((serving(&returned, SHOP)?.ports.as_slice(), page(&returned, SHOP).await?.as_str()), (first.ports.as_slice(), "open"), "after Docker started it again");

    trial.docker.stop(container).await?;
    let stopped = up.reports.until(has_ended).await?;
    write(&trial, "migrations/2.sql", "select 2;")?;
    let edited = up.reports.edited(&stopped).await?;
    whole(&edited)?;
    assert_eq!((serving(&edited, SHOP)?.ports.as_slice(), page(&edited, SHOP).await?.as_str()), (first.ports.as_slice(), "open"), "after an edit that found it stopped");

    let current = serving(&edited, SHOP)?.container.as_deref().ok_or("the session names no container")?;
    trial.docker.remove(current).await?;
    let replaced = up.reports.until(|session| session.settled && serving(session, SHOP).is_ok_and(|serving| serving.container.as_deref() != Some(current))).await?;
    assert_eq!((serving(&replaced, SHOP)?.ports.as_slice(), page(&replaced, SHOP).await?.as_str()), (first.ports.as_slice(), "open"), "after someone else removed it");
    up.interrupted().await
}

// --- [TELEMETRY]

#[tokio::test]
async fn an_exception_leads_to_its_trace_and_each_printed_line_outlasts_the_session_once() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "telemetry")?;
    let reporting = json!({ "files": { "/srv/index.html": "open", "/srv/report.sh": REPORTING }, "processes": { "web": { "entry": ["sh", "/srv/report.sh"], "port": 8080 } } });
    let shop = with(&printing("shop", "open"), &reporting);
    trial.define(&json!({ "apps": [shop] }))?;
    let mut server = session_on(trial.home.path(), &trial.docker, false).await?;
    let mut up = trial.up().await?;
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

    let revision = up.session.revision.clone();
    up.interrupted().await?;
    timeout(WITHIN, server.wait()).await??.exit_ok()?;
    let store = TelemetryStore::new(&trial.home.path().join(".zirbana/store/observations.sqlite3"));
    let batches = store.read(&Query::from(BatchFilter { signal: Some(Signal::Logs), ..BatchFilter::default() }), Timestamp::now()).await?.records;
    let printed = batches.iter().flat_map(|stored| stored.batch.log_records()).map(|(resource, record)| (json!(record.body), ServiceIdentity::read(resource)));
    let printed = printed.filter(|(_, service)| service.name.as_deref() == Some("shop")).collect::<Vec<_>>();
    let checkout = Some(checkout_name(&trial.project));
    let lines = printed.iter().map(|(line, service)| {
        let is_placed = service.checkout.as_deref() == checkout && service.session.is_some() && service.process.as_deref() == Some("web") && service.container.is_some();
        (line.pointer("/stringValue").and_then(Value::as_str), is_placed && service.version == revision && service.deployment == revision)
    });
    assert_eq!(lines.collect::<BTreeSet<_>>(), BTreeSet::from([(Some("closing"), true), (Some("opening"), true)]), "{printed:?}");
    assert_eq!(printed.len(), 2, "{printed:?}");
    Ok(())
}

#[tokio::test]
async fn an_app_with_a_destination_of_its_own_gets_no_exporter_of_the_session() -> Result<(), Box<dyn Error>> {
    const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
    let trial = Checkout::new(&local_docker().await?, "exporter")?;
    let site = with(&printing("site", "open"), &json!({ "env": { (ENDPOINT): "http://collector.example:4318" } }));
    trial.define(&json!({ "apps": [site] }))?;
    let up = trial.up().await?;
    let container = serving(&up.session, SITE)?.container.as_deref().ok_or("the session names no container")?;
    let env = trial.docker.container(container).await?.and_then(|held| held.config?.env).unwrap_or_default();
    let exporting = env.iter().filter_map(|entry| entry.split_once('=')).filter(|(name, _)| name.starts_with("OTEL_")).collect::<Vec<_>>();
    let names = exporting.iter().map(|(name, _)| *name).collect::<BTreeSet<_>>();
    assert_eq!(names, BTreeSet::from([ENDPOINT, "OTEL_RESOURCE_ATTRIBUTES", "OTEL_SERVICE_NAME"]), "{env:?}");
    assert!(exporting.contains(&(ENDPOINT, "http://collector.example:4318")), "{env:?}");
    up.interrupted().await
}
