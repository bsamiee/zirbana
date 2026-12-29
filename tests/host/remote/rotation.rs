use core::assert_matches;
use core::error::Error;
use std::collections::BTreeSet;
use std::process::Stdio;
use std::sync::Arc;

use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use http::{Method, StatusCode, Uri};
use itertools::Itertools;
use redis::ErrorKind;
use rstest::rstest;
use russh::keys::agent::client::AgentClient;
use russh::keys::{PrivateKey, PublicKey};
use serde_json::{Map, Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::postgres::types::Oid;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::daemon::COLLECTOR;
use zirbana::decoding::read;
use zirbana::hosting::ResourceKind;
use zirbana::names::{Key, VariableName};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::resource::connection::Property;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::rotation::{Phase, Rotated};
use zirbana_docker::containers::is_running;
use zirbana_docker_tests::{Object, docker};
use zirbana_faults::{Fault, Line};
use zirbana_object_storage::{Endpoint, ObjectStorage};
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::resource_name;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_postgres_tests::options;

use crate::support::machine::{Machine, WITHIN, app, internet, object_server, unrouted, with};
use crate::support::services::{recorded_port, secret};
use crate::support::stores::login;
use crate::support::{BUSYBOX, own, succeeded, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

fn consumer(name: &str, resources: &Value) -> Value { app(name, resources, &json!({ "serve": { "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } } })) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn rotating_an_app_moves_all_named_bucket_consumers() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-bucket").await?;
    let files = "files".parse::<Key>()?;
    let (selected, peer) = ("web", "worker");
    let resources = json!({ (files.as_ref()): { "bucket": { "name": "media" } } });
    let apps = [selected, peer].map(|name| consumer(name, &resources));
    machine.define(&json!(apps), &json!({}))?;
    machine.converge().await?;
    let state = machine.state().await?;
    let server = object_server(&state)?;
    let port = server.ports.values().exactly_one().map_err(|_| "expected one object server port")?;
    let endpoint = format!("http://127.0.0.1:{port}");
    let variable = VariableName::from(&files);
    let client = async |name: &str| -> Result<_, Box<dyn Error>> {
        let unit = machine.project.container_name(format_args!("app.{name}.serve.1"));
        let held = machine.docker.container(&unit).await?.filter(is_running).ok_or_else(|| format!("{unit} is not running"))?;
        let env = held.config.and_then(|config| config.env).ok_or_else(|| format!("{unit} has no environment"))?;
        let value = |property: Property| {
            let prefix = format!("{variable}_{property}=");
            env.iter().find_map(|entry| entry.strip_prefix(&prefix)).ok_or_else(|| format!("{unit} has no {property}"))
        };
        let key = AccessKey { id: value(Property::AccessKeyId)?, secret: value(Property::SecretAccessKey)?, session_token: None };
        Ok((ObjectStorage::compatible(&Endpoint::compatible(&endpoint, value(Property::Region)?), key), value(Property::Bucket)?.to_owned()))
    };
    let (former, bucket) = client(selected).await?;
    let page = Uuid::new_v4();
    former.s3().put_object().bucket(&bucket).key("page").body(ByteStream::from(page.as_bytes().to_vec())).send().await?;
    succeeded(timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", &format!("app:{selected}")]).envs(internet()).output()).await??)?;
    let read = async |name: &str| -> Result<_, Box<dyn Error>> {
        let (storage, active_bucket) = client(name).await?;
        let object = storage.s3().get_object().bucket(active_bucket).key("page").send().await?;
        Ok(Uuid::from_slice(&object.body.collect().await?.into_bytes())?)
    };
    assert_eq!([read(selected).await?, read(peer).await?], [page; 2]);
    let old = former.s3().get_object().bucket(bucket).key("page").send().await;
    assert_matches!(old, Err(SdkError::ServiceError(error)) if error.raw().status().as_u16() == StatusCode::FORBIDDEN.as_u16());
    Ok(())
}

#[tokio::test]
async fn a_release_task_runs_once_when_the_logins_of_its_stores_are_rotated() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-task").await?;
    let processes = json!({ "serve": unrouted("shop"), "migrate": { "entry": ["true"], "run": "release" } });
    machine.define(&json!([app("web", &json!({ "cart": { "kv": {} }, "files": { "bucket": {} } }), &processes)]), &json!({}))?;
    let rotating = async {
        machine.converge().await?;
        for store in ["app:web/kv:cart", "app:web/bucket:files"] {
            let rotated = succeeded(timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", store, "--json"]).envs(internet()).output()).await??)?;
            assert_eq!(read::<Rotated>(rotated.as_bytes())?.phase, Phase::Complete, "{store}");
            machine.converge().await?;
        }
        Ok(())
    };
    let ((), changes) = machine.changes(rotating).await?;
    let runs = changes.iter().filter(|change| change.starts_with("start ") && change.contains(".app.web.migrate.")).count();
    assert_eq!(runs, 1, "{changes:?}");
    Ok(())
}

#[tokio::test]
async fn recovering_postgres_after_rotation_keeps_only_the_current_login() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-postgres").await?;
    let web = consumer("web", &json!({ "db": { "postgres": {} } }));
    machine.define(&json!([web]), &json!({}))?;
    machine.converge().await?;

    let writer = async || -> Result<_, Box<dyn Error>> {
        let state = machine.state().await?;
        let server = state.services.instances.values().find(|held| held.ports.contains_key(&PORT)).ok_or("no PostgreSQL server is recorded")?;
        let database = "web_db";
        let (user, password) = server.login(database).ok_or("the database has no writer login")?;
        Ok(options(recorded_port(server, PORT)?, user, password, database))
    };
    let rotate = async || -> Result<_, Box<dyn Error>> {
        succeeded(timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", "app:web/database:db"]).envs(internet()).output()).await??)?;
        writer().await
    };
    let active = rotate().await?;
    let mut session = PgConnection::connect_with(&active).await?;
    sqlx::query("CREATE TABLE kept AS SELECT oid AS writer FROM pg_roles WHERE rolname = session_user").execute(&mut session).await?;
    session.close().await?;

    fs_err::remove_dir_all(EngineHome::User(&machine.path("home")).path(Location::Store))?;
    machine.converge().await?;
    let recovered = writer().await?;
    let mut original = PgConnection::connect_with(&active.port(recovered.get_port())).await?;
    let roles = sqlx::query_as::<_, (Oid, Oid)>("SELECT writer, oid FROM kept JOIN pg_roles ON rolname = current_user");
    let (recorded_writer, principal) = roles.fetch_one(&mut original).await?;
    original.close().await?;
    assert_ne!(recorded_writer, principal);
    let mut current = PgConnection::connect_with(&recovered).await?;
    let restored = sqlx::query_scalar::<_, Oid>("SELECT oid FROM pg_roles WHERE rolname = session_user").fetch_one(&mut current).await?;
    current.close().await?;
    assert_eq!(restored, recorded_writer);

    let next = rotate().await?;
    let mut successor = PgConnection::connect_with(&next).await?;
    let enabled = sqlx::query_scalar::<_, Oid>("SELECT oid FROM pg_roles WHERE rolname = $1 AND rolcanlogin");
    assert_eq!(enabled.bind(recovered.get_username()).fetch_optional(&mut successor).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_rotation_without_engine_assets_waits_for_the_collector_and_ends_the_login_of_a_stopped_relay() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-collector").await?;
    let instance = "instance:rows".parse::<Id<{ Kind::Instance }>>()?;
    let runtime = Address::from(&instance).child(Segment::Runtime);
    let web = consumer("web", &json!({ "db": { "postgres": {} }, "jobs": { "queue": {} } }));
    machine.define(&json!([web]), &json!({ "instances": [{ "id": instance, "service": ResourceKind::Postgres }], "collection": {} }))?;
    machine.converge().await?;
    let state = machine.state().await?;
    let server = state.services.instances.get(instance.name()).ok_or("missing PostgreSQL server")?;
    let former = options(recorded_port(server, PORT)?, ADMINISTRATOR, secret(server, Generated::Password)?, ADMINISTRATOR);
    let unit = format!("{}{COLLECTOR}.service", service_prefix(&machine.project));
    let invocation = || -> Result<Uuid, Box<dyn Error>> { Ok(machine.exec(&["systemctl", "show", "--property=InvocationID", "--value", &unit])?.trim().parse()?) };
    let original = invocation()?;
    let path = EngineHome::System.path(Location::Store).join(machine.project.to_string()).join(format!("{COLLECTOR}.json"));
    let settings = path.to_str().ok_or("Docker needs a UTF-8 collector settings path")?;
    let displaced = format!("{settings}.unavailable");
    machine.exec(&["mv", settings, &displaced])?;
    let blocked = timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", &runtime.to_string(), "--json"]).output()).await??;
    let receipt: Rotated = read(&blocked.stdout)?;
    assert_eq!((blocked.status.success(), receipt.phase, invocation()?), (false, Phase::Moving, original), "{blocked:?}");
    let state = machine.state().await?;
    let (relay, _) = state.services.instances.get(instance.name()).and_then(|server| server.login("web_db_mover")).ok_or("the relay of the queue has no login")?;
    let mut administrator = PgConnection::connect_with(&former).await?;
    sqlx::query(AssertSqlSafe(format!("ALTER ROLE {relay} NOLOGIN"))).execute(&mut administrator).await?;
    administrator.close().await?;

    machine.exec(&["mv", &displaced, settings])?;
    let mut resume = machine.elsewhere(&["rotate", "production", "--apply", "--id", &receipt.id.to_string(), "--json"]);
    resume.env("ZIRBANA_ENGINE_ASSETS", machine.path("unstaged"));
    let finished: Rotated = read(succeeded(timeout(WITHIN, resume.output()).await??)?.as_bytes())?;
    assert_eq!((finished.id, finished.phase), (receipt.id, Phase::Complete));
    assert_ne!(invocation()?, original);
    Ok(())
}

#[tokio::test]
async fn a_rotation_interrupts_only_what_its_plan_names_and_the_caller_allows() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-plan").await?;
    let web = consumer("web", &json!({ "db": { "postgres": {} } }));
    let source = json!({ "output": { "from": "app:web/database:db", "field": "url" } });
    let importer = json!({
        "id": "container:importer", "image": BUSYBOX, "command": ["sleep", "infinity"], "mounts": { "/inbox": "volume:inbox" }, "env": { "SOURCE": source },
        "keep": { "stop": { "signal": "KILL" } }
    });
    let feed = json!({ "id": "daemon:feed", "command": ["sleep", "infinity"], "user": "nobody", "env": { "SOURCE": source } });
    machine.define(&json!([web]), &json!({ "volumes": [{ "id": "volume:inbox" }], "containers": [importer], "daemons": [feed] }))?;
    machine.converge().await?;
    let before = machine.state().await?.fingerprint()?;
    let rotate = async |options: &[&str]| timeout(WITHIN, machine.engine(&[&["rotate", "production", "app:web", "--json"], options].concat()).envs(internet()).output()).await;

    let shown = rotate(&[]).await??;
    let plan: Value = read(&shown.stdout)?;
    let (programs, refusals) = (plan.get("programs"), plan.get("refusals").and_then(Value::as_object).into_iter().flat_map(Map::keys).cloned().collect::<Vec<_>>());
    let expected = json!({ "app:web/process:serve": "connections", "container:importer": "service", "daemon:feed": "service" });
    assert_eq!((ExitCode::try_from(shown.status), programs, refusals), (Ok(ExitCode::DataErr), Some(&expected), vec!["container:importer".to_owned(), "daemon:feed".to_owned()]), "{shown:?}");
    let refused = rotate(&["--apply"]).await??;
    assert_eq!((ExitCode::try_from(refused.status), machine.state().await?.fingerprint()?), (Ok(ExitCode::DataErr), before), "{refused:?}");

    let login = || docker(&["exec", &machine.project.container_name("importer"), "printenv", "SOURCE"], "");
    let former = login()?;
    let finished: Rotated = read(succeeded(rotate(&["--interrupt", "--apply"]).await??)?.as_bytes())?;
    assert_eq!((finished.phase, finished.unsupported.len()), (Phase::Complete, 0));
    assert_ne!(login()?, former, "the container starts again with the new login");
    Ok(())
}

#[rstest]
#[case::first(false)]
#[case::after_another(true)]
#[tokio::test]
async fn a_rotation_given_up_returns_every_program_to_the_login_it_had(#[case] has_rotated: bool) -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-withdraw").await?;
    let instance = "instance:rows".parse::<Id<{ Kind::Instance }>>()?;
    machine.use_authorized_keys()?;
    let web = consumer("web", &json!({ "db": { "postgres": {} }, "jobs": { "queue": {} }, "cart": { "kv": {} }, "files": { "bucket": {} } }));
    machine.define(&json!([web]), &json!({ "instances": [{ "id": instance, "service": ResourceKind::Postgres }], "collection": {} }))?;
    machine.converge().await?;
    let rotate = async |options: &[&str]| -> Result<(bool, Rotated), Box<dyn Error>> {
        let output = timeout(WITHIN, machine.engine(&[&["rotate", "production", "--apply", "--json"], options].concat()).envs(internet()).output()).await??;
        Ok((output.status.success(), read(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?))
    };
    if has_rotated {
        let (is_whole, earlier) = rotate(&[]).await?;
        assert_eq!((is_whole, earlier.phase), (true, Phase::Complete), "{earlier}");
    }
    let settings = || -> Result<BTreeSet<String>, Box<dyn Error>> {
        let env = docker(&["exec", &machine.project.container_name("app.web.serve.1"), "env"], "")?;
        let is_connection = |line: &&str| ["DB", "JOBS", "CART", "FILES"].iter().any(|resource| line.starts_with(&format!("ZIRBANA_{resource}_")));
        Ok(env.lines().filter(is_connection).map(str::to_owned).collect())
    };
    let before = settings()?;

    let path = EngineHome::System.path(Location::Store).join(machine.project.to_string()).join(format!("{COLLECTOR}.json"));
    let collected = path.to_str().ok_or("Docker needs a UTF-8 collector settings path")?;
    let displaced = format!("{collected}.unavailable");
    machine.exec(&["mv", collected, &displaced])?;
    let (_, open) = rotate(&[]).await?;
    let moved = settings()?;
    assert_eq!((open.phase, moved == before), (Phase::Moving, false), "{open}");
    machine.exec(&["mv", &displaced, collected])?;
    let (is_whole, returned) = rotate(&["--withdraw"]).await?;
    assert_eq!((is_whole, returned.id, returned.phase), (true, open.id, Phase::Withdrawn), "{returned}");
    assert_eq!(settings()?, before, "the app has the logins it had before the rotation");

    let state = machine.state().await?;
    let server = state.services.instances.get(instance.name()).ok_or("missing PostgreSQL server")?;
    let port = recorded_port(server, PORT)?;
    let database = |settings: &BTreeSet<String>| -> Result<PgConnectOptions, Box<dyn Error>> {
        let url = settings.iter().find_map(|line| line.strip_prefix("ZIRBANA_DB_URL=")).ok_or("app:web has no database")?;
        Ok(url.parse::<PgConnectOptions>()?.host("127.0.0.1").port(port.get()))
    };
    PgConnection::connect_with(&database(&before)?).await?.close().await?;
    let ended = PgConnection::connect_with(&database(&moved)?).await;
    assert_matches!(ended, Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("28P01"));
    for role in [EngineRole::Reader, EngineRole::Migrator, EngineRole::Mover].map(|role| engine_role("web_db", role)) {
        if let Some((user, password)) = server.login(&role) {
            PgConnection::connect_with(&options(port, user, password, "web_db")).await.map_err(|error| format!("{role}: {error}"))?.close().await?;
        }
    }
    let (is_whole, next) = rotate(&[]).await?;
    assert_eq!((is_whole, next.phase, next.id == open.id), (true, Phase::Complete, false), "{next}");
    Ok(())
}

#[tokio::test]
async fn a_rotation_given_up_while_it_issues_logins_restarts_nothing() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-issuing").await?;
    machine.use_authorized_keys()?;
    let rows = json!({ "db": { "postgres": {} } });
    let store = json!({ "instances": [{ "id": "instance:ledger", "service": ResourceKind::Kv, "serves": ["app:web"] }] });
    machine.define(&json!([consumer("web", &with(rows.clone(), &json!({ "sessions": { "kv": {} } })))]), &store)?;
    machine.converge().await?;
    let kept = machine.volumes().await?;
    machine.define(&json!([consumer("web", &rows)]), &json!({}))?;
    machine.converge().await?;
    let serving = machine.running().await?;
    let mounted = serving.values().map(|id| docker(&["inspect", id, "--format", "{{range .Mounts}}{{.Name}} {{end}}"], "")).collect::<Result<String, _>>()?;
    let volume = kept.into_iter().filter(|volume| !mounted.contains(volume.as_str())).exactly_one().map_err(|_| "expected one volume that no container mounts")?;

    let writer = unique("writer");
    own(&machine.docker, &[Object::Named(&writer)])?;
    let id = docker(&["run", "--detach", "--name", &writer, "--volume", &format!("{volume}:/data"), BUSYBOX, "tail", "-f", "/dev/null"], "")?;
    let rotate = async |options: &[&str]| timeout(WITHIN, machine.engine(&[&["rotate", "production", "--apply", "--json"], options].concat()).envs(internet()).output()).await;
    let blocked = rotate(&[]).await??;
    let open: Rotated = read(&blocked.stdout)?;
    machine.docker.stop_and_remove(&id).await?;
    assert_eq!((blocked.status.success(), open.phase), (false, Phase::Issuing), "{blocked:?}");
    let returned: Rotated = read(succeeded(rotate(&["--withdraw"]).await??)?.as_bytes())?;
    assert_eq!((returned.id, returned.phase, machine.running().await?), (open.id, Phase::Withdrawn, serving), "nobody had taken a new login");
    let next: Rotated = read(succeeded(rotate(&[]).await??)?.as_bytes())?;
    assert_eq!(next.phase, Phase::Complete);
    Ok(())
}

#[tokio::test]
async fn a_rotation_given_up_never_stops_a_program_that_still_has_its_former_login() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-unmoved").await?;
    let web = consumer("web", &json!({ "db": { "postgres": {} } }));
    let source = json!({ "output": { "from": "app:web/database:db", "field": "url" } });
    let feed = json!({ "id": "daemon:feed", "command": ["sleep", "infinity"], "user": "nobody", "env": { "SOURCE": source }, "after": ["app:web/process:serve"] });
    machine.define(&json!([web]), &json!({ "daemons": [feed] }))?;
    machine.converge().await?;
    let unit = format!("{}feed.service", service_prefix(&machine.project));
    let invocation = || machine.exec(&["systemctl", "show", "--property=InvocationID", "--value", &unit]);
    let original = invocation()?;
    let rotate = |options: &[&str]| {
        let mut command = machine.engine(&[&["rotate", "production", "--json"], options].concat());
        command.envs(internet());
        command
    };

    let line = Arc::new(Line::new(Fault::KilledBefore, 0));
    machine.through(&line, |_, uri| uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".incoming.") && query.contains(".app.web.serve.")))?;
    let mut interrupted = rotate(&["--interrupt", "--apply"]).spawn()?;
    assert_eq!(timeout(WITHIN, line.until_killed(interrupted.wait())).await?.transpose()?, None);
    interrupted.kill().await?;
    machine.reconnect()?;

    let shown: Value = read(succeeded(timeout(WITHIN, rotate(&["--withdraw"]).output()).await??)?.as_bytes())?;
    let feed = shown.get("programs").and_then(|programs| programs.get("daemon:feed"));
    assert_eq!((shown.get("phase"), feed), (Some(&json!(Phase::Returning)), None), "{shown}");
    let returned: Rotated = read(succeeded(timeout(WITHIN, rotate(&["--withdraw", "--apply"]).output()).await??)?.as_bytes())?;
    assert_eq!((returned.phase, invocation()?), (Phase::Withdrawn, original), "{returned}");
    Ok(())
}

#[tokio::test]
async fn a_rotation_of_a_stopped_service_leaves_the_environment_free_to_start_it() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-down").await?;
    machine.define(&json!([consumer("web", &json!({ "cart": { "kv": {} } }))]), &json!({}))?;
    machine.converge().await?;
    let state = machine.state().await?;
    let store = state.services.instances.iter().find(|(_, server)| server.ports.contains_key(&zirbana_valkey::PORT)).ok_or("missing key-value store")?.0;
    docker(&["stop", &machine.project.container_name(store)], "")?;
    let refused = timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", "app:web", "--json"]).envs(internet()).output()).await??;
    assert_matches!((ExitCode::try_from(refused.status), refused.stdout.as_slice()), (Ok(ExitCode::DataErr), []), "{refused:?}");
    machine.converge().await
}

#[tokio::test]
async fn a_stopped_store_waits_for_other_writers_and_recovers_its_interrupted_rotation() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-stopped").await?;
    let instance = "instance:ledger".parse::<Id<{ Kind::Instance }>>()?;
    let runtime = Address::from(&instance).child(Segment::Runtime);
    let store = json!({ "instances": [{ "id": instance, "service": ResourceKind::Kv, "serves": ["app:web"] }] });
    let deploy = async |resources: &Value| -> Result<(), Box<dyn Error>> {
        let web = consumer("web", resources);
        machine.define(&json!([web]), &store)?;
        machine.converge().await
    };
    let cart = json!({ "cart": { "kv": {} } });
    deploy(&with(cart.clone(), &json!({ "sessions": { "kv": {} } }))).await?;
    let sessions = "app:web/kv:sessions".parse::<Address>()?;
    let rotate = async || timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", &sessions.to_string(), "--json"]).envs(internet()).output()).await;
    let active: Rotated = read(succeeded(rotate().await??)?.as_bytes())?;
    let state = machine.state().await?;
    let server = state.services.instances.get(instance.name()).ok_or("missing shared store")?;
    let port = recorded_port(server, zirbana_valkey::PORT)?;
    let (user, password) = server.login(&resource_name(&sessions, ResourceKind::Kv.into())).ok_or("missing rotated namespace")?;
    let (peer, key) = server.login("web_cart").ok_or("missing active namespace")?;
    drop(login(port, user, password).await?);
    deploy(&cart).await?;
    let refused = rotate().await??;
    assert_eq!((active.phase, active.addresses), (Phase::Complete, BTreeSet::from([sessions])));
    assert_matches!((ExitCode::try_from(refused.status), refused.stdout.as_slice()), (Ok(ExitCode::DataErr), []), "{refused:?}");
    assert_matches!(login(port, user, password).await, Err(error) if error.kind() == ErrorKind::AuthenticationFailed);
    drop(login(port, peer, key).await?);

    machine.define(&json!([]), &json!({}))?;
    machine.converge().await?;
    let volume = machine.volumes().await?.into_iter().exactly_one()?;
    let writer = unique("writer");
    own(&machine.docker, &[Object::Named(&writer)])?;
    let id = docker(&["run", "--detach", "--name", &writer, "--volume", &format!("{volume}:/data"), BUSYBOX, "tail", "-f", "/dev/null"], "")?;
    let starts = |method: &Method, uri: &Uri| *method == Method::POST && uri.path().contains("/containers/") && uri.path().ends_with("/start");
    let attempts = Arc::new(Line::intact());
    machine.through(&attempts, starts)?;
    let blocked = timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", &runtime.to_string(), "--json"]).output()).await??;
    let receipt: Rotated = read(&blocked.stdout)?;
    let consumers = machine.docker.volume_consumers(&volume).await?;
    machine.docker.stop_and_remove(&id).await?;
    assert_eq!((ExitCode::try_from(blocked.status), receipt.phase, attempts.met(), consumers), (Ok(ExitCode::DataErr), Phase::Issuing, 0, vec![(id, true)]), "{blocked:?}");

    let interrupted = Arc::new(Line::new(Fault::KilledAfter, 0));
    machine.through(&interrupted, starts)?;
    let resume = || machine.elsewhere(&["rotate", "production", "--apply", "--id", &receipt.id.to_string(), "--json"]);
    let mut attempt = resume().spawn()?;
    assert_eq!(timeout(WITHIN, interrupted.until_killed(attempt.wait())).await?.transpose()?, None);
    attempt.kill().await?;
    machine.reconnect()?;
    let helper = machine.docker.volume_consumers(&volume).await?;
    assert_matches!(helper.as_slice(), [(_, true)]);
    let finished: Rotated = read(succeeded(timeout(WITHIN, resume().output()).await??)?.as_bytes())?;
    assert_eq!((finished.id, finished.phase, finished.addresses), (receipt.id, Phase::Complete, BTreeSet::from([runtime])));
    assert_eq!((machine.docker.volume_consumers(&volume).await?, machine.volumes().await?), (Vec::new(), BTreeSet::from([volume])));
    Ok(())
}

#[tokio::test]
async fn a_former_agent_key_that_another_source_accepts_keeps_the_rotation_open() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-agent").await?;
    let (web, socket) = ("machine:web", machine.path("agent"));
    let mut agent = Command::new("ssh-agent").arg("-D").arg("-a").arg(&socket).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let announced = BufReader::new(agent.stdout.take().ok_or("the agent has an output")?).lines().next_line().await?;
    assert!(announced.is_some(), "the agent listens once it names its socket");
    AgentClient::connect_uds(&socket).await?.add_identity(&PrivateKey::from_openssh(&machine.key)?, &[]).await?;

    machine.use_authorized_keys()?;
    let sources = |files: &str| -> Result<(), Box<dyn Error>> {
        fs_err::write(machine.path("sshd/authorized.conf"), format!("AuthorizedKeysFile {files}\n"))?;
        machine.exec(&["systemctl", "restart", "ssh.service"])?;
        Ok(())
    };
    sources(".ssh/authorized_keys /etc/ssh/sshd_config.d/authorized")?;
    let mut declared = machine.named(web);
    let connection = declared.pointer_mut("/connection").and_then(Value::as_object_mut).ok_or("the machine has a connection")?;
    drop(connection.insert("identity".to_owned(), json!({ "sshAgent": { "socket": socket } })));
    machine.define(&json!([]), &json!({ "machines": [declared] }))?;
    succeeded(timeout(WITHIN, machine.engine(&["state", "adopt", "production", web]).output()).await??)?;

    let open = timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", web, "--json"]).output()).await??;
    let receipt: Rotated = read(&open.stdout)?;
    assert_eq!((open.status.success(), receipt.phase), (false, Phase::Retiring), "{open:?}");
    sources(".ssh/authorized_keys")?;
    let finished: Rotated = read(succeeded(timeout(WITHIN, machine.engine(&["rotate", "production", "--apply", "--id", &receipt.id.to_string(), "--json"]).output()).await??)?.as_bytes())?;
    assert_eq!((finished.id, finished.phase), (receipt.id, Phase::Complete));
    Ok(())
}

#[tokio::test]
async fn successive_ssh_rotations_preserve_restrictions_comments_and_certificate_authorities() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-ssh").await?;
    let login = fs_err::read_to_string(machine.path("sshd/authorized"))?;
    let plain = "no-x11-forwarding";
    let quoted = r#"environment="ROTATION_LABEL=deployment operator",no-agent-forwarding"#;
    let comment = " deployment operator";
    let authority = "cert-authority";
    fs_err::write(machine.path("sshd/authorized"), format!("# {login}\n{authority} {login}\n{plain} {login}\n{quoted} {login}{comment}\n"))?;
    machine.use_authorized_keys()?;
    machine.define(&json!([]), &json!({}))?;
    succeeded(timeout(WITHIN, machine.engine(&["state", "adopt", "production", "machine:web"]).output()).await??)?;

    let rotate = async |command: &mut Command| -> Result<_, Box<dyn Error>> {
        succeeded(timeout(WITHIN, command.output()).await??)?;
        let file = machine.exec(&["cat", "/root/.ssh/authorized_keys"])?;
        let lines = file.lines().filter(|line| !line.is_empty()).collect_array::<4>().ok_or("expected one disabled entry, one authority and two restricted logins")?;
        let entry = |options: &str| lines.iter().find_map(|line| line.strip_prefix(options)?.strip_prefix(' ')).ok_or_else(|| format!("missing entry with {options}"));
        let preserved = [PublicKey::from_openssh(entry("#")?)?, PublicKey::from_openssh(entry(authority)?)?];
        let restricted = entry(quoted)?.strip_suffix(comment).ok_or("the login lost its comment")?;
        Ok((preserved, PublicKey::from_openssh(entry(plain)?)?, PublicKey::from_openssh(restricted)?))
    };
    let args = ["rotate", "production", "--apply", "machine:web"];
    let (retained, first, first_quoted) = rotate(&mut machine.engine(&args)).await?;
    let (repeated, second, second_quoted) = rotate(machine.elsewhere(&args).env_remove("ZIRBANA_MACHINE_WEB_KEY")).await?;
    let original = PublicKey::from_openssh(&login)?;
    assert_ne!(first.key_data(), original.key_data());
    assert_ne!(second.key_data(), first.key_data());
    assert_eq!(retained.each_ref().map(PublicKey::key_data), [original.key_data(); 2]);
    assert_eq!(repeated, retained);
    assert_eq!([first_quoted.key_data(), second_quoted.key_data()], [first.key_data(), second.key_data()]);
    Ok(())
}
