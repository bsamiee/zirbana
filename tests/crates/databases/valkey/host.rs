use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

use bollard::models::{ContainerCreateBody, ExecConfig};
use futures::future::join_all;
use itertools::{Itertools, izip};
use jiff::Timestamp;
use nonempty_collections::nev;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Cmd, ErrorKind, FromRedisValue, IntoConnectionInfo, RedisConnectionInfo, RedisError, RedisResult, ServerErrorKind, ToRedisArgs, Value, cmd, pipe};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use tokio::fs::File;
use tokio::net::TcpStream;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_docker::containers::files::{FileOwner, Upload};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::ports::published;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Object, engine_socket, own};
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::{Container, Engine, Restoration, ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Endpoint, Grant, PORT, Scope, Server, Snapshot, ValkeyError, key_prefix};

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_secs(60);

static NAMESPACE: Namespace = Namespace::new("zirbana-valkey-tests");

const PASSWORD: &str = "zirbana-trial";

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SERVERS]

struct Started {
    docker: Docker,
    spec: ContainerSpec,
    id: String,
    port: NonZero<u16>,
}

impl Started {
    async fn new(spec: ContainerSpec) -> Result<Self, Box<dyn Error>> {
        let docker = connect()?;
        let id = Box::pin(docker.converge(&spec)).await.map_err(|failures| format!("{failures:?}"))?;
        let port = port(&docker, &id).await?;
        Ok(Self { docker, spec, id, port })
    }

    fn container(&self, engine: Engine) -> Container<'_> { Container { docker: &self.docker, namespace: &NAMESPACE, name: &self.id, engine } }

    async fn restarted(self) -> Result<Self, Box<dyn Error>> {
        self.docker.restart(&self.id).await?;
        Box::pin(self.docker.wait_ready(&self.spec, &self.id)).await?;
        Ok(Self { port: port(&self.docker, &self.id).await?, ..self })
    }
}

fn connect() -> Result<Docker, DockerError> { Docker::connect(Host::socket(engine_socket()?)) }

fn unique(purpose: &str) -> String { format!("{purpose}-{:012x}", Uuid::new_v4().as_u128() >> 80) }

fn project(purpose: &str) -> io::Result<Project> {
    let project = Project::new(NAMESPACE.clone(), unique(purpose));
    own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
    Ok(project)
}

fn image(engine: Engine) -> Result<PinnedImage, Box<dyn Error>> { Ok(zirbana_docker_tests::image(&engine.to_string())?.parse()?) }

async fn port(docker: &Docker, id: &str) -> Result<NonZero<u16>, Box<dyn Error>> {
    Ok(published(docker.container(id).await?.as_slice()).into_iter().next().ok_or("Docker published no port of the server")?)
}

async fn started(engine: Engine, storage: Storage) -> Result<Started, Box<dyn Error>> {
    let config = ServerConfig { engine, storage, administrator: (ADMINISTRATOR, &SecretString::from(PASSWORD)), .. };
    Started::new(config.container(&project("server")?, "server", image(engine)?, None)).await
}

async fn unmanaged(engine: Engine, arguments: &[&str], uploads: Vec<Upload>) -> Result<Started, Box<dyn Error>> {
    let command = iter::once(format!("{engine}-server")).chain(arguments.iter().copied().map(str::to_owned)).collect();
    let ping = nev![format!("{engine}-cli"), "-a".to_owned(), PASSWORD.to_owned(), "-e".to_owned(), "ping".to_owned()];
    let service = ContainerSpec::service(&project("unmanaged")?, "server", image(engine)?, &[(PORT, None)], ContainerCreateBody { cmd: Some(command), ..ContainerCreateBody::default() });
    Started::new(ContainerSpec { probe: Probe { check: Some(Check::Command(ping)), .. }, uploads, ..service }).await
}

// --- [SESSIONS]

async fn login(port: NonZero<u16>, user: &str, password: &SecretString) -> RedisResult<MultiplexedConnection> {
    let credentials = RedisConnectionInfo::default().set_username(user).set_password(password.expose_secret());
    let address = ("127.0.0.1", port.get()).into_connection_info()?.set_redis_settings(credentials);
    let settings = AsyncConnectionConfig::new().set_connection_timeout(Some(LIMIT)).set_response_timeout(Some(LIMIT));
    redis::Client::open(address)?.get_multiplexed_async_connection_with_config(&settings).await
}

async fn call<T: FromRedisValue>(session: &MultiplexedConnection, words: impl ToRedisArgs) -> RedisResult<T> { Cmd::new().arg(words).query_async(&mut session.clone()).await }

async fn refusal(port: NonZero<u16>, user: &str, password: &SecretString) -> Option<ErrorKind> { login(port, user, password).await.err().map(|refused| refused.kind()) }

async fn answers<T: FromRedisValue>(session: &MultiplexedConnection, lines: impl IntoIterator<Item = impl AsRef<str>>) -> RedisResult<Vec<RedisResult<T>>> {
    let mut batch = pipe();
    batch.ignore_errors();
    lines.into_iter().for_each(|line| _ = batch.add_command(Cmd::new().arg(line.as_ref().split(' ').collect::<Vec<_>>()).take()));
    batch.query_async(&mut session.clone()).await
}

// --- [USERS]

fn neighbors(purpose: &str) -> (String, [String; 2]) {
    let base = unique(purpose);
    let names = [format!(r"{base}[x]\*?"), format!(r"{base}[x]\*?:other")];
    (base, names)
}

async fn reconciled(administrator: &MultiplexedConnection, users: &[(&str, &[&SecretString])]) -> Result<(), String> {
    let (granted, revoked): (Vec<_>, Vec<_>) = users.iter().partition(|(_, passwords)| !passwords.is_empty());
    let grants = granted.into_iter().map(|&(user, passwords)| Grant { user, scope: Scope::Namespace { name: user, access: Access::Write }, passwords: passwords.to_vec() }).collect();
    let changes = Changes { grants, revoked_users: revoked.into_iter().map(|&(user, _)| user).collect(), .. };
    Server::from(administrator.clone()).reconcile(&changes).await.map_err(|failures| format!("{failures:?}"))
}

async fn grants(administrator: &MultiplexedConnection, user: &str) -> RedisResult<Option<String>> {
    let prefix = format!("user {user} ");
    Ok(call::<Vec<String>>(administrator, &["ACL", "LIST"]).await?.into_iter().find(|line| line.starts_with(&prefix)))
}

// --- [COMMANDS]

fn lines(command: &str, key: &str) -> impl Iterator<Item = String> {
    let stated: [&[(usize, &str)]; 6] = [&[], &[(0, "1")], &[(1, "1")], &[(0, "MEMORY")], &[(0, "STREAMS")], &[(0, "GROUP"), (3, "STREAMS")]];
    (0..8).cartesian_product(stated).map(move |(length, words)| {
        let argument = |place| words.iter().find(|(at, _)| *at == place).map_or(key, |(_, word)| word);
        command.split('|').chain((0..length).map(argument)).join(" ")
    })
}

async fn judged<'line>(administrator: &MultiplexedConnection, user: &str, asked: &[(&'line str, String)], is_granted: bool) -> RedisResult<BTreeSet<&'line str>> {
    let judgments = answers::<String>(administrator, asked.iter().map(|(_, line)| format!("ACL DRYRUN {user} {line}"))).await?;
    Ok(iter::zip(asked, judgments).filter(|(_, judgment)| judgment.as_ref().is_ok_and(|text| (text == "OK") == is_granted)).map(|((command, _), _)| *command).collect())
}

// --- [DATASETS]

async fn dataset(administrator: &MultiplexedConnection, base: &str) -> RedisResult<BTreeMap<String, (Value, Value)>> {
    let keys = call::<Vec<String>>(administrator, ("KEYS", format!("*{base}*"))).await?;
    let read = async |command: &str| answers::<Value>(administrator, keys.iter().map(|key| format!("{command} {key}"))).await?.into_iter().collect::<RedisResult<Vec<_>>>();
    let (expirations, contents) = (read("PEXPIRETIME").await?, read("DUMP").await?);
    Ok(izip!(keys, expirations, contents).map(|(key, expiration, content)| (key, (expiration, content))).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SCOPES]

#[rstest]
#[tokio::test]
async fn a_user_reaches_its_own_keys_and_channels_and_nothing_of_another(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (server, password) = (started(engine, Storage::Cache).await?, SecretString::from(unique("password")));
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let (base, [user, other]) = neighbors("scope");
    reconciled(&administrator, &[(&user, &[&password]), (&other, &[&password])]).await?;
    let (session, owner) = (login(server.port, &user, &password).await?, login(server.port, &other, &password).await?);
    let ([own, key], value) = ([&user, &other].map(|name| format!("{}key", key_prefix(name))), unique("value"));
    call::<()>(&owner, ("SET", &key, &value)).await?;
    call::<()>(&session, ("SET", &own, "own")).await?;
    assert_eq!(call::<String>(&session, ("GET", &own)).await?, "own");

    let listed = call::<Vec<String>>(&administrator, &["COMMAND", "LIST"]).await?;
    let asked = listed.iter().flat_map(|command| lines(command, &key).map(move |line| (command.as_str(), line))).collect::<Vec<_>>();
    let located = answers::<Vec<(String, Vec<String>)>>(&administrator, asked.iter().map(|(_, line)| format!("COMMAND GETKEYSANDFLAGS {line}"))).await?;
    let naming = iter::zip(&asked, located).filter(|(_, keys)| keys.as_ref().is_ok_and(|keys| keys.iter().any(|(held, _)| *held == key))).map(|(line, _)| line.clone());
    let aimed = naming.chain(["publish", "spublish", "subscribe", "ssubscribe"].map(|command| (command, format!("{command} {key} {key}")))).collect::<Vec<_>>();
    let scoped = aimed.iter().map(|(command, _)| *command).collect::<BTreeSet<_>>();

    let before = dataset(&administrator, &base).await?;
    let global = ["TS.QUERYINDEX room=study", "TS.MGET FILTER room=study", "TS.MRANGE - + FILTER room=study"].into_iter().filter(|_| engine == Engine::Redis);
    let requests = aimed.iter().map(|(_, line)| line.as_str()).chain(global);
    let attempts = answers::<Value>(&session, requests.clone()).await?;
    let reaching = iter::zip(requests, attempts).filter(|(_, attempt)| attempt.as_ref().err().map(RedisError::kind) != Some(ErrorKind::Server(ServerErrorKind::NoPerm)));
    assert_eq!(reaching.map(|(line, _)| line).collect::<BTreeSet<_>>(), BTreeSet::new(), "commands of {user} that reached {key}");
    let undeclared = async |caller: &MultiplexedConnection| cmd("EVAL").arg(("return redis.call('GET', ARGV[1])", 0, &key)).query_async::<String>(&mut caller.clone()).await;
    assert_eq!(undeclared(&owner).await?, value);
    assert_matches!(undeclared(&session).await, Err(refused) if matches!(refused.kind(), ErrorKind::Server(ServerErrorKind::NoPerm | ServerErrorKind::ResponseError)));
    assert_eq!(dataset(&administrator, &base).await?, before, "keys after every attempt of {user}");

    let category = async |name: &str| call::<BTreeSet<String>>(&administrator, &["COMMAND", "LIST", "FILTERBY", "ACLCAT", name]).await;
    let (dangerous, read, write) = (category("dangerous").await?, category("read").await?, category("write").await?);
    let usable = judged(&administrator, &other, &aimed, true).await?;
    let withheld = scoped.iter().copied().filter(|command| !dangerous.contains(*command) && !usable.contains(command));
    assert_eq!(withheld.collect::<Vec<_>>(), Vec::<&str>::new(), "commands refused to {other} on {key}");

    let is_container = |command: &str| listed.iter().any(|nested| nested.split_once('|').is_some_and(|(container, _)| container == command));
    let is_shared = |command: &str| {
        [&dangerous, &read, &write].into_iter().any(|commands| commands.contains(command))
            || ["function|", "pubsub|"].into_iter().any(|container| command.starts_with(container))
            || matches!(command, "client|tracking" | "script|flush")
    };
    let refused = judged(&administrator, &user, &asked, false).await?;
    let whole = listed.iter().map(String::as_str).filter(|command| is_shared(command) && !is_container(command) && *command != "info" && !scoped.contains(command) && !refused.contains(command));
    assert_eq!(whole.collect::<Vec<_>>(), Vec::<&str>::new(), "commands on the whole server that {user} may run");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn clearing_a_user_removes_every_key_of_its_own_and_no_other(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = started(engine, Storage::Cache).await?;
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let (base, [user, other]) = neighbors("cleared");
    let [own, nested] = [&user, &other].map(|name| key_prefix(name));
    let seeded = cmd("EVAL").arg(("for at = 1, 2500 do redis.call('SET', ARGV[1] .. at, at) end return 'seeded'", 0, &own)).query_async::<String>(&mut administrator.clone()).await?;
    assert_eq!(seeded, "seeded");
    let beside = [own.trim_end_matches(':').to_owned(), format!("x{own}key"), format!("{nested}key"), format!("{nested}{own}key"), format!("{user}:key"), format!("{base}x*z:key")];
    call::<()>(&administrator, ("MSET", &beside.each_ref().map(|key| (key, "kept")))).await?;
    let retired = Changes { retired_namespaces: vec![user.as_str()], erased_namespaces: vec![user.as_str()], .. };
    Server::from(administrator.clone()).reconcile(&retired).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(dataset(&administrator, &base).await?.into_keys().collect::<BTreeSet<_>>(), BTreeSet::from(beside), "keys beside those of {user}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_retired_namespace_loses_every_login_of_its_own_and_no_other(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (server, password) = (started(engine, Storage::Cache).await?, SecretString::from(unique("password")));
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let (retired, [former, next]) = neighbors("retired");
    let kept = unique("kept");
    let users = [(&former, &retired), (&next, &retired), (&retired, &kept)];
    let grants = users.map(|(user, name)| Grant { user, scope: Scope::Namespace { name, access: Access::Write }, passwords: vec![&password] }).into();
    let session = Server::from(administrator.clone());
    session.reconcile(&Changes { grants, .. }).await.map_err(|failures| format!("{failures:?}"))?;
    let (binary, lookalike, mixed) = (b"binary\xff".as_slice(), "binary\u{fffd}".as_bytes(), b"mixed".as_slice());
    for (user, keys, channels) in [(binary, &retired, &retired), (lookalike, &kept, &kept), (mixed, &retired, &kept)] {
        let [keys, channels] = [keys, channels].map(|name| format!("{}*", key_prefix(name)));
        call::<()>(&administrator, ("ACL", "SETUSER", user, "reset", "resetchannels", format!("~{keys}"), format!("&{channels}"))).await?;
    }

    let (peer, key) = (login(server.port, &retired, &password).await?, format!("{}counter", key_prefix(&kept)));
    assert_eq!(call::<u64>(&peer, ("INCR", &key)).await?, 1);
    let before = session.users().await?;
    let cleared = Changes { retired_namespaces: vec![retired.as_str()], erased_namespaces: vec![retired.as_str()], .. };
    session.reconcile(&cleared).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(session.users().await?, &before - &BTreeSet::from([former.into_bytes(), next.into_bytes(), binary.to_vec()]), "logins beside those of {retired}");
    assert_eq!(call::<u64>(&peer, ("INCR", &key)).await?, 2, "the open session of a login named {retired} that serves {kept}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_reader_gets_the_keys_of_its_namespace_alone_and_changes_none(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (server, password) = (started(engine, Storage::Cache).await?, SecretString::from(unique("password")));
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let [owner, reader, other] = ["owner", "reader", "other"].map(unique);
    let [key, beside] = [&owner, &other].map(|name| format!("{}key", key_prefix(name)));
    call::<()>(&administrator, ("MSET", &[(&key, "kept"), (&beside, "kept")])).await?;
    let grant = |user, access| Grant { user, scope: Scope::Namespace { name: &owner, access }, passwords: vec![&password] };
    let session = Server::from(administrator.clone());
    session.reconcile(&Changes { grants: vec![grant(owner.as_str(), Access::Write), grant(reader.as_str(), Access::Read)], .. }).await.map_err(|failures| format!("{failures:?}"))?;

    let reading = login(server.port, &reader, &password).await?;
    assert_eq!(call::<String>(&reading, ("GET", &key)).await?, "kept");
    assert_eq!(Server::from(reading.clone()).statistics().await?.max_memory(), Some(0), "clients send INFO when they connect");
    let refused = [
        format!("SET {key} changed"),
        format!("DEL {key}"),
        format!("EVAL return(redis.call('SET',KEYS[1],'changed')) 1 {key}"),
        format!("PUBLISH {key} changed"),
        "SCAN 0".to_owned(),
        format!("GET {beside}"),
    ];
    let attempts = answers::<Value>(&reading, &refused).await?;
    let admitted = iter::zip(&refused, attempts).filter(|(_, attempt)| attempt.as_ref().err().map(RedisError::kind) != Some(ErrorKind::Server(ServerErrorKind::NoPerm)));
    assert_eq!(admitted.map(|(line, _)| line).collect::<Vec<_>>(), Vec::<&String>::new(), "commands a reader may run");
    assert_eq!(call::<String>(&reading, ("GET", &key)).await?, "kept");

    let retired = |grants| Changes { grants, retired_namespaces: vec![owner.as_str()], .. };
    session.reconcile(&retired(vec![grant(reader.as_str(), Access::Read)])).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!([refusal(server.port, &owner, &password).await, refusal(server.port, &reader, &password).await], [Some(ErrorKind::AuthenticationFailed), None], "a granted reader outlives the owner");
    session.reconcile(&retired(Vec::new())).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(refusal(server.port, &reader, &password).await, Some(ErrorKind::AuthenticationFailed), "a reader leaves with its namespace");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn tenants_that_come_and_go_at_once_leave_a_standing_login_alone(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = started(engine, Storage::Cache).await?;
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let (standing, password) = (unique("standing"), SecretString::from(unique("password")));
    reconciled(&administrator, &[(&standing, &[&password])]).await?;
    let session = login(server.port, &standing, &password).await?;
    call::<()>(&session, ("SET", format!("{}key", key_prefix(&standing)), "kept")).await?;
    let before = (call::<Vec<String>>(&administrator, &["ACL", "LIST"]).await?, call::<Vec<String>>(&administrator, ("KEYS", "*")).await?);
    let lease = async || {
        let (name, secret) = (unique("tenant"), SecretString::from(unique("secret")));
        reconciled(&administrator, &[(&name, &[&secret])]).await?;
        call::<()>(&login(server.port, &name, &secret).await?, ("SET", format!("{}key", key_prefix(&name)), "leased")).await?;
        let returned = Changes { revoked_users: vec![name.as_str()], erased_namespaces: vec![name.as_str()], .. };
        Server::from(administrator.clone()).reconcile(&returned).await.map_err(|failures| format!("{failures:?}"))?;
        Ok::<_, Box<dyn Error>>(())
    };
    join_all(iter::repeat_with(lease).take(16)).await.into_iter().collect::<Result<(), _>>()?;
    let after = (call::<Vec<String>>(&administrator, &["ACL", "LIST"]).await?, call::<Vec<String>>(&administrator, ("KEYS", "*")).await?);
    assert_eq!((after, call::<String>(&session, "PING").await?), (before, "PONG".to_owned()), "logins, keys and the open session beside the tenants");
    Ok(())
}

// --- [PASSWORDS]

#[rstest]
#[tokio::test]
async fn a_dropped_password_ends_the_sessions_of_its_user_alone(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = started(engine, Storage::Cache).await?;
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let [former, next] = ["former", "next"].map(|password| SecretString::from(unique(password)));
    let user = unique("rotated");
    let neighbor = format!("{user}_archive");
    let rotated = async |passwords: &[&SecretString]| reconciled(&administrator, &[(&user, passwords), (&neighbor, &[&former])]).await;
    rotated(&[&former]).await?;
    let (opened, beside) = (login(server.port, &user, &former).await?, login(server.port, &neighbor, &former).await?);
    let mut subscriber = redis::Client::open(Endpoint::loopback(server.port).url((&user, &former))?)?.get_async_pubsub().await?;
    let channel = format!("{}news", key_prefix(&user));
    subscriber.subscribe(&channel).await?;
    rotated(&[&former]).await?;
    rotated(&[&former, &next]).await?;
    let received = call::<u64>(&administrator, ("PUBLISH", &channel, "issue")).await?;
    assert_eq!((call::<String>(&opened, "PING").await?, received), ("PONG".to_owned(), 1), "a session and a subscription outlive a repeated grant and an added password");
    let renewed = login(server.port, &user, &next).await?;

    rotated(&[&next]).await?;
    assert_matches!(call::<String>(&opened, "PING").await, Err(ended) if ended.is_unrecoverable_error(), "a session opened by the dropped password");
    assert_matches!(call::<String>(&renewed, "PING").await, Err(ended) if ended.is_unrecoverable_error(), "every session of the user ends with it");
    let last = login(server.port, &user, &next).await?;
    assert_eq!(refusal(server.port, &user, &former).await, Some(ErrorKind::AuthenticationFailed), "the dropped password");

    let narrowed = Grant { user: &user, scope: Scope::Namespace { name: &user, access: Access::Read }, passwords: vec![&next] };
    Server::from(administrator.clone()).reconcile(&Changes { grants: vec![narrowed], .. }).await.map_err(|failures| format!("{failures:?}"))?;
    assert_matches!(call::<String>(&last, "PING").await, Err(ended) if ended.is_unrecoverable_error(), "a session that could write before its user only reads");
    let last = login(server.port, &user, &next).await?;

    rotated(&[]).await?;
    assert_matches!(call::<String>(&last, "PING").await, Err(ended) if ended.is_unrecoverable_error(), "a session of a removed user");
    assert_eq!((refusal(server.port, &user, &next).await, grants(&administrator, &user).await?), (Some(ErrorKind::AuthenticationFailed), None), "a removed user");
    assert_eq!(call::<String>(&beside, "PING").await?, "PONG", "the session of {neighbor}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_user_altered_by_hand_returns_to_its_scope(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (server, password) = (started(engine, Storage::Cache).await?, SecretString::from(unique("password")));
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let user = unique("altered");
    reconciled(&administrator, &[(&user, &[&password])]).await?;
    let granted = grants(&administrator, &user).await?;
    let mut unrestored = Vec::new();
    let flagged = (engine == Engine::Redis).then_some("skip-sanitize-payload");
    for rule in ["off", "nopass", ">another", "resetkeys", "~*", "&*", "+flushall", "-get", "+@all", "(~* +get)"].into_iter().chain(flagged) {
        let altered = cmd("ACL").arg(("SETUSER", &user, rule)).query_async::<String>(&mut administrator.clone()).await?;
        assert_eq!((altered.as_str(), grants(&administrator, &user).await? == granted), ("OK", false), "`{rule}` alters the user");
        reconciled(&administrator, &[(&user, &[&password])]).await?;
        unrestored.extend((grants(&administrator, &user).await? != granted).then_some(rule));
    }
    assert_eq!(unrestored, Vec::<&str>::new(), "alterations that outlive a reconcile");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_refused_user_is_named_and_holds_back_no_other(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (server, password) = (started(engine, Storage::Cache).await?, SecretString::from(unique("password")));
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let (invalid, user) = ("a name with spaces", unique("beside"));
    let grants = [invalid, user.as_str()].map(|name| Grant { user: name, scope: Scope::Namespace { name, access: Access::Write }, passwords: vec![&password] }).into();
    let failures = Server::from(administrator).reconcile(&Changes { grants, .. }).await.map_err(Vec::from);
    assert_matches!(
        failures.as_ref().map_err(Vec::as_slice),
        Err([ValkeyError::Command { user: Some(refused), command: "ACL SETUSER", source }]) if refused == invalid && source.kind() == ErrorKind::Server(ServerErrorKind::ResponseError)
    );
    assert_eq!(refusal(server.port, &user, &password).await, None, "the user beside the refused one signs in");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn every_namespace_that_could_not_be_erased_is_named(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (server, password) = (started(engine, Storage::Cache).await?, SecretString::from(PASSWORD));
    let administrator = login(server.port, ADMINISTRATOR, &password).await?;
    let (limited, namespaces) = (unique("limited"), ["first", "second"].map(unique));
    call::<()>(&administrator, ("ACL", "SETUSER", &limited, "on", format!(">{PASSWORD}"), "~*", "+@all", "-unlink")).await?;
    call::<()>(&administrator, ("MSET", &namespaces.each_ref().map(|name| (format!("{}key", key_prefix(name)), "kept")))).await?;
    let session = Server::from(login(server.port, &limited, &password).await?);
    let refusals = session.reconcile(&Changes { erased_namespaces: namespaces.iter().map(String::as_str).collect(), .. }).await.err().into_iter().flatten();
    let named = refusals.map(|refusal| match refusal {
        ValkeyError::Erasure { namespace, .. } => Ok(namespace),
        other => Err(other),
    });
    assert_eq!(named.collect::<Result<Vec<_>, _>>()?, namespaces);
    Ok(())
}

// --- [SAVES]

#[rstest]
#[case::of_valkey_without_an_acl_file(Engine::Valkey, &["/data/users"], format!("requirepass {PASSWORD}\n"))]
#[case::of_valkey_that_withholds_its_configuration(Engine::Valkey, &["--aclfile", "/data/users"], format!("user default on >{PASSWORD} ~* &* +@all -config\n"))]
#[case::of_redis_that_withholds_its_configuration(Engine::Redis, &["--aclfile", "/data/users"], format!("user default on >{PASSWORD} ~* &* +@all -config\n"))]
#[tokio::test]
async fn users_of_a_server_outlive_its_restart(#[case] engine: Engine, #[case] arguments: &[&str], #[case] users: String) -> Result<(), Box<dyn Error>> {
    let file = Upload { path: "/data/users".to_owned(), owner: FileOwner::Ids(999, 0), bytes: users.into_bytes().into(), .. };
    let server = unmanaged(engine, arguments, vec![file]).await?;
    let (user, password) = (unique("saved"), SecretString::from(unique("password")));
    reconciled(&login(server.port, "default", &SecretString::from(PASSWORD)).await?, &[(&user, &[&password])]).await?;
    let server = server.restarted().await?;
    assert_eq!(refusal(server.port, &user, &password).await, None);
    Ok(())
}

#[tokio::test]
async fn a_server_whose_image_loads_modules_starts_again_without_the_users_it_could_not_save() -> Result<(), Box<dyn Error>> {
    let file = Upload { path: "/data/server.conf".to_owned(), owner: FileOwner::Ids(999, 0), bytes: format!("requirepass {PASSWORD}\n").into_bytes().into(), .. };
    let server = unmanaged(Engine::Redis, &["/data/server.conf"], vec![file]).await?;
    let (user, password, bootstrap) = (unique("unsaved"), SecretString::from(unique("password")), SecretString::from(PASSWORD));
    let grants = vec![Grant { user: &user, scope: Scope::Namespace { name: &user, access: Access::Write }, passwords: vec![&password] }];
    let outcome = Server::from(login(server.port, ADMINISTRATOR, &bootstrap).await?).reconcile(&Changes { grants, .. }).await.map_err(Vec::from);
    assert_matches!(outcome.as_ref().map_err(Vec::as_slice), Err([ValkeyError::Unsaved]));
    assert_eq!(refusal(server.port, &user, &password).await, None, "the user works until the restart");

    let server = server.restarted().await?;
    assert_eq!([refusal(server.port, ADMINISTRATOR, &bootstrap).await, refusal(server.port, &user, &password).await], [None, Some(ErrorKind::AuthenticationFailed)]);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_server_that_can_save_no_users_says_so_and_applies_every_change(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = unmanaged(engine, &["--requirepass", PASSWORD], Vec::new()).await?;
    let administrator = login(server.port, "default", &SecretString::from(PASSWORD)).await?;
    let ([user, erased], password) = (["granted", "erased"].map(unique), SecretString::from(unique("password")));
    let key = format!("{}key", key_prefix(&erased));
    call::<()>(&administrator, ("SET", &key, "gone")).await?;
    let grants = vec![Grant { user: &user, scope: Scope::Namespace { name: &user, access: Access::Write }, passwords: vec![&password] }];
    let session = Server::from(administrator.clone());
    let outcome = session.reconcile(&Changes { grants, erased_namespaces: vec![erased.as_str()], .. }).await.map_err(Vec::from);
    assert_matches!(
        (engine, outcome.as_ref().map_err(Vec::as_slice)),
        (Engine::Valkey, Err([ValkeyError::Command { command: "CONFIG REWRITE", user: None, .. }])) | (Engine::Redis, Err([ValkeyError::Unsaved]))
    );
    assert_eq!((refusal(server.port, &user, &password).await, call::<u64>(&administrator, ("EXISTS", &key)).await?), (None, 0));
    assert_matches!(session.reconcile(&Changes { erased_namespaces: vec![erased.as_str()], .. }).await, Ok(()), "an erase leaves no user to save");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_server_in_memory_keeps_its_administrator_alone_over_a_restart(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = started(engine, Storage::Memory).await?;
    let (user, password, bootstrap) = (unique("forgotten"), SecretString::from(unique("password")), SecretString::from(PASSWORD));
    let administrator = login(server.port, ADMINISTRATOR, &bootstrap).await?;
    reconciled(&administrator, &[(&user, &[&password])]).await?;
    call::<()>(&administrator, ("SET", format!("{}key", key_prefix(&user)), "forgotten")).await?;

    let server = server.restarted().await?;
    let keys = call::<u64>(&login(server.port, ADMINISTRATOR, &bootstrap).await?, "DBSIZE").await?;
    assert_eq!((keys, refusal(server.port, &user, &password).await), (0, Some(ErrorKind::AuthenticationFailed)));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_successor_administers_a_server_that_forgot_the_former_administrator(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = started(engine, Storage::Cache).await?;
    let [password, next] = [PASSWORD.to_owned(), unique("next")].map(SecretString::from);
    let (former, successor) = ((ADMINISTRATOR, &password), ("successor", &next));
    let session = login(server.port, ADMINISTRATOR, &password).await?;
    server.container(engine).issue_administrator(former, successor, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(call::<String>(&session, "PING").await?, "PONG", "the former administrator works until it retires");
    server.container(engine).retire_administrator(successor, ADMINISTRATOR, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;

    let server = server.restarted().await?;
    let endpoint = Endpoint::loopback(server.port);
    assert_matches!(Server::connect(&endpoint, former, LIMIT).await, Err(ValkeyError::Login { user, .. }) if user == ADMINISTRATOR);
    let observed = Server::connect(&endpoint, successor, LIMIT).await?.users().await?;
    assert_eq!((observed.contains(b"successor".as_slice()), server.container(engine).administrator().await?.map(|(user, _)| user)), (true, Some("successor".to_owned())));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_withdrawn_administrator_stays_away_after_a_failed_save_and_a_restart(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = started(engine, Storage::Cache).await?;
    let [bootstrap, former, next] = [PASSWORD.to_owned(), unique("former"), unique("next")].map(SecretString::from);
    let (withdrawn, successor) = (("withdrawn", &former), ("successor", &next));
    let container = server.container(engine);
    container.issue_administrator((ADMINISTRATOR, &bootstrap), withdrawn, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    container.retire_administrator(withdrawn, ADMINISTRATOR, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    container.issue_administrator(withdrawn, successor, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    let permit =
        async |mode: &str| server.docker.output(&server.id, ExecConfig { cmd: Some(["chmod", mode, "/data"].map(str::to_owned).into()), user: Some("0".to_owned()), ..ExecConfig::default() }).await;
    permit("a-w").await?;
    let unsaved = container.retire_administrator(successor, withdrawn.0, LIMIT).await.map_err(Vec::from);
    permit("u+w").await?;
    assert_matches!(unsaved.as_ref().map_err(Vec::as_slice), Err([ValkeyError::Command { command: "ACL SAVE", .. }]));

    let server = server.restarted().await?;
    assert_eq!([refusal(server.port, withdrawn.0, &former).await, refusal(server.port, successor.0, &next).await], [Some(ErrorKind::AuthenticationFailed), None]);
    Ok(())
}

// --- [COPIES]

#[rstest]
#[tokio::test]
async fn a_restored_server_holds_the_copy_and_what_is_written_after_it(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (source, target) = (started(engine, Storage::Cache).await?, started(engine, Storage::Durable).await?);
    let password = SecretString::from(PASSWORD);
    let (administrator, base) = (login(source.port, "default", &password).await?, unique("copied"));
    let expiry = Timestamp::now().as_millisecond() + 3_600_000;
    let modules = ["JSON.SET @:document $ [1]", "PEXPIREAT @:document EXPIRY", "TS.ADD @:series 1 21", "BF.ADD @:filter held"];
    let typed = [
        "SET @:string held",
        "PEXPIREAT @:string EXPIRY",
        "RPUSH @:list first second",
        "PEXPIREAT @:list EXPIRY",
        "SADD @:set one two",
        "ZADD @:ranking 1.5 one 2.5 two",
        "PEXPIREAT @:ranking EXPIRY",
        "HSET @:hash one first two second",
        "PEXPIREAT @:hash EXPIRY",
        "HSET @:fields one first",
        "HPEXPIREAT @:fields EXPIRY FIELDS 1 one",
        "XADD @:stream 1-1 field held",
        "XGROUP CREATE @:stream readers 0",
        "PEXPIREAT @:stream EXPIRY",
    ];
    let seeds = typed.into_iter().chain((engine == Engine::Redis).then_some(modules).into_iter().flatten());
    let seeds = seeds.map(|line| line.replace('@', &base).replace("EXPIRY", &expiry.to_string()));
    answers::<Value>(&administrator, seeds).await?.into_iter().collect::<RedisResult<Vec<_>>>()?;
    let captured = dataset(&administrator, &base).await?;

    let mut copy = Vec::new();
    let writing = async |described, snapshot: Snapshot<TcpStream>| {
        call::<()>(&administrator, ("SET", format!("{base}:afterwards"), "written")).await?;
        let bytes = snapshot.write(&mut copy).await?;
        Ok::<_, Box<dyn Error>>((described, bytes))
    };
    let (described, bytes) = source.container(engine).snapshot((ADMINISTRATOR, &password), writing).await?;
    assert_eq!(bytes, u64::try_from(copy.len())?, "bytes of the copy");
    let opened = |content: &[u8]| {
        let mut file = tempfile::tempfile()?;
        file.write_all(content)?;
        Ok::<_, io::Error>(File::from_std(file))
    };
    assert_eq!(described.rehearse(&target.docker, &NAMESPACE, &described.image, opened(&copy)?).await?, u64::try_from(captured.len())?, "keys an isolated server loads from the copy");
    let damaged = copy.split_last().map(|(last, whole)| [whole, &[!last]].concat()).ok_or("the copy is empty")?;
    assert_matches!(described.rehearse(&target.docker, &NAMESPACE, &described.image, opened(&damaged)?).await, Err(ValkeyError::Docker(refused)) if matches!(*refused, DockerError::Exited { .. }), "a copy whose checksum is wrong");

    let (server, restoration) = (target.container(engine), Restoration(Uuid::new_v4()));
    assert_matches!(restoration.stage(source.container(engine), opened(&copy)?).await, Err(ValkeyError::NotDurable { container }) if container == source.id, "a cache empties itself at its next start");
    let session = async || Ok::<_, Box<dyn Error>>(login(port(&target.docker, &target.id).await?, "default", &password).await?);
    let later = format!("{base}:later");
    assert_matches!(restoration.install(server).await, Err(ValkeyError::Unstaged { id }) if id == restoration.0, "an installation before its copy is there");
    call::<()>(&session().await?, ("SET", &later, "replaced")).await?;
    restoration.run(server, opened(&copy)?).await?;
    assert_eq!(dataset(&session().await?, &base).await?, captured, "the copy replaces what the server held");
    call::<()>(&session().await?, ("SET", &later, "written")).await?;
    restoration.run(server, opened(&copy)?).await?;
    assert_eq!(call::<String>(&session().await?, ("GET", &later)).await?, "written", "a repeated restoration keeps what was written after it");
    restoration.discard(server).await?;

    let stopped = Restoration(Uuid::new_v4());
    stopped.stage(server, opened(&copy)?).await?;
    let exchange = ["sh", "-ec", r#"mkdir "$1"; mv /data/appendonlydir "$1/""#, "sh", &stopped.former_data()].map(str::to_owned);
    target.docker.output(&target.id, ExecConfig { cmd: Some(exchange.into()), user: Some("0".to_owned()), ..ExecConfig::default() }).await?;
    assert_matches!(stopped.discard(server).await, Err(ValkeyError::Interrupted { id }) if id == stopped.0, "the only whole copy of either dataset stays");
    stopped.install(server).await?;
    assert_eq!(dataset(&session().await?, &base).await?, captured, "a restoration killed between two moves finishes");

    let broken = Restoration(Uuid::new_v4());
    broken.stage(server, opened(&damaged)?).await?;
    assert_matches!(timeout(LIMIT, broken.install(server)).await?, Err(ValkeyError::Unloaded { id, .. }) if id == broken.0, "a server that ends while it loads the copy ends the wait");
    Restoration(Uuid::new_v4()).run(server, opened(&copy)?).await?;
    assert_eq!(dataset(&session().await?, &base).await?, captured, "a server that could not load a copy takes another one");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn keys_of_a_copy_move_under_another_prefix_with_the_time_they_have_left(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    const LIFETIME: i64 = 3_600_000;
    let (source, target) = (started(engine, Storage::Cache).await?, started(engine, Storage::Cache).await?);
    let (password, base) = (SecretString::from(PASSWORD), unique("moved"));
    let (here, there) = (login(source.port, "default", &password).await?, login(target.port, "default", &password).await?);
    let (former, next) = (key_prefix(&base), key_prefix(&format!("{base}:next")));
    let many = "for at = 1, 250 do redis.call('SET', ARGV[1] .. 'item' .. at, at) end return 'seeded'";
    assert_eq!(cmd("EVAL").arg((many, 0, &former)).query_async::<String>(&mut here.clone()).await?, "seeded");
    call::<()>(&here, ("SET", format!("{former}cart\n7"), "kept", "PX", LIFETIME)).await?;
    call::<()>(&here, ("HSET", format!("{former}total"), "sum", 3)).await?;
    call::<()>(&here, ("MSET", format!("{former}session:7"), "ali", format!("{former}session:"), "ali", format!("{base}s:item1"), "ali")).await?;

    let (mut copy, mut exported) = (tempfile::tempfile().map(File::from_std)?, Vec::new());
    let described = source.container(engine).copy((ADMINISTRATOR, &password), &mut copy).await?;
    let exporting = async |server: Server| server.export_keys(&base, |name| name.starts_with(b"session:"), &mut exported).await;
    assert_eq!(described.with_server(&source.docker, &NAMESPACE, &described.image, copy, exporting).await?, 252, "keys of the namespace, less its sessions");

    let server = Server::from(there.clone());
    assert_matches!(server.import_keys(&base, &mut exported.split_last_chunk::<3>().ok_or("nothing was exported")?.0).await, Err(ValkeyError::Transfer { .. }), "an export that ends early");
    assert_eq!(server.import_keys(&format!("{base}:next"), &mut exported.as_slice()).await?, 252, "keys that arrive");
    let (mut sent, arrived) = (dataset(&here, &former).await?, dataset(&there, &next).await?);
    sent.retain(|key, _| !key.contains("session:"));
    let contents = |keys: BTreeMap<String, (Value, Value)>, prefix: &str| keys.into_iter().map(|(key, (_, content))| (key.replacen(prefix, "", 1), content)).collect::<BTreeMap<_, _>>();
    let left = call::<i64>(&there, ("PTTL", format!("{next}cart\n7"))).await?;
    let lasting = arrived.iter().filter(|(_, (expiration, _))| *expiration == Value::Int(-1)).count();
    assert_eq!(contents(arrived, &next), contents(sent, &former), "values by the name the app gives them");
    assert_eq!((lasting, LIFETIME - left < 120_000, left <= LIFETIME), (251, true, true), "keys without an end, and the lifetime of the other one: {left}");
    Ok(())
}
