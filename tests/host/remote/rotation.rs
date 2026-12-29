use core::assert_matches;
use core::error::Error;
use std::collections::BTreeSet;
use std::sync::Arc;

use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use http::{Method, StatusCode, Uri};
use itertools::Itertools;
use redis::ErrorKind;
use russh::keys::PublicKey;
use serde_json::{Value, json};
use sqlx::postgres::types::Oid;
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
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
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::rotation::{Phase, Rotated};
use zirbana_docker::containers::is_running;
use zirbana_docker_tests::{Object, docker};
use zirbana_faults::{Fault, Line};
use zirbana_object_storage::{AddressingStyle, ObjectStorage};
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::resource_name;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};

use crate::database::server::options;
use crate::support::machine::{Machine, WITHIN, app, internet, object_server, with};
use crate::support::services::{recorded_port, secret};
use crate::support::shared::login;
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
        Ok((ObjectStorage::compatible(&endpoint, value(Property::Region)?, key, AddressingStyle::Path), value(Property::Bucket)?.to_owned()))
    };
    let (former, bucket) = client(selected).await?;
    let page = Uuid::new_v4();
    former.s3().put_object().bucket(&bucket).key("page").body(ByteStream::from(page.as_bytes().to_vec())).send().await?;
    succeeded(timeout(WITHIN, machine.engine(&["rotate", "production", &format!("app:{selected}")]).envs(internet()).output()).await??)?;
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
        succeeded(timeout(WITHIN, machine.engine(&["rotate", "production", "app:web/database:db"]).envs(internet()).output()).await??)?;
        writer().await
    };
    let active = rotate().await?;
    let mut session = PgConnection::connect_with(&active).await?;
    sqlx::query("CREATE TABLE kept AS SELECT oid AS writer FROM pg_roles WHERE rolname = session_user").execute(&mut session).await?;
    session.close().await?;

    fs_err::remove_dir_all(EngineHome::User(&machine.path("home")).path(Location::Directory(Directory::Store)))?;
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
async fn missing_collector_settings_hold_postgres_rotation_until_the_collector_can_restart() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rotate-collector").await?;
    let instance = "instance:rows".parse::<Id<{ Kind::Instance }>>()?;
    let runtime = Address::from(&instance).child(Segment::Runtime);
    let web = consumer("web", &json!({ "db": { "postgres": {} } }));
    machine.define(&json!([web]), &json!({ "instances": [{ "id": instance, "service": ResourceKind::Postgres }], "collection": {} }))?;
    machine.converge().await?;
    let state = machine.state().await?;
    let server = state.services.instances.get(instance.name()).ok_or("missing PostgreSQL server")?;
    let former = options(recorded_port(server, PORT)?, ADMINISTRATOR, secret(server, Generated::Password)?, ADMINISTRATOR);
    let unit = format!("{}{COLLECTOR}.service", service_prefix(&machine.project));
    let invocation = || -> Result<Uuid, Box<dyn Error>> { Ok(machine.exec(&["systemctl", "show", "--property=InvocationID", "--value", &unit])?.trim().parse()?) };
    let original = invocation()?;
    let path = EngineHome::System.path(Location::Directory(Directory::Store)).join(machine.project.to_string()).join(format!("{COLLECTOR}.json"));
    let settings = path.to_str().ok_or("Docker needs a UTF-8 collector settings path")?;
    let displaced = format!("{settings}.unavailable");
    machine.exec(&["mv", settings, &displaced])?;
    let blocked = timeout(WITHIN, machine.engine(&["rotate", "production", &runtime.to_string(), "--json"]).output()).await??;
    let receipt: Rotated = read(&blocked.stdout)?;
    assert_eq!((blocked.status.success(), receipt.phase, invocation()?), (false, Phase::Moving, original), "{blocked:?}");
    PgConnection::connect_with(&former).await?.close().await?;

    machine.exec(&["mv", &displaced, settings])?;
    let mut resume = machine.elsewhere(&["rotate", "production", "--id", &receipt.id.to_string(), "--json"]);
    let finished: Rotated = read(succeeded(timeout(WITHIN, resume.output()).await??)?.as_bytes())?;
    assert_eq!((finished.id, finished.phase), (receipt.id, Phase::Complete));
    assert_ne!(invocation()?, original);
    Ok(())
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
    let rotate = async || timeout(WITHIN, machine.engine(&["rotate", "production", &sessions.to_string(), "--json"]).envs(internet()).output()).await;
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
    let blocked = timeout(WITHIN, machine.engine(&["rotate", "production", &runtime.to_string(), "--json"]).output()).await??;
    let receipt: Rotated = read(&blocked.stdout)?;
    let consumers = machine.docker.volume_consumers(&volume).await?;
    machine.docker.stop_and_remove(&id).await?;
    assert_eq!((ExitCode::try_from(blocked.status), receipt.phase, attempts.met(), consumers), (Ok(ExitCode::DataErr), Phase::Issuing, 0, vec![(id, true)]), "{blocked:?}");

    let interrupted = Arc::new(Line::new(Fault::KilledAfter, 0));
    machine.through(&interrupted, starts)?;
    let resume = || machine.elsewhere(&["rotate", "production", "--id", &receipt.id.to_string(), "--json"]);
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
    let args = ["rotate", "production", "machine:web"];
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
