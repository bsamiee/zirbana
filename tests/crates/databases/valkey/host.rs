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
use rcgen::{CertifiedKey, KeyPair, generate_simple_self_signed};
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Cmd, ErrorKind, FromRedisValue, RedisError, RedisResult, ServerErrorKind, ToRedisArgs, Value, pipe};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use tokio::fs::File;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_docker::containers::files::{FileOwner, Upload};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Namespace, Project, ProjectClient};
use zirbana_docker_tests::{Object, Proxy, engine_socket, own, unique_name};
use zirbana_faults::Fault;
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::{Capacity, Certificate, Container, Dataset, Restoration, ServerConfig, Stage, Storage};
use zirbana_valkey::{ADMINISTRATOR, Access, Changes, Endpoint, Engine, Grant, Login, LoginState, PORT, Scope, Server, Snapshot, Subject, TLS_PORT, Tls, ValkeyError, key_prefix};

use crate::{PASSWORD, bootstrap, config};

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_secs(60);

static NAMESPACE: Namespace = Namespace::new("zirbana-valkey-tests");

// --- [TYPES] ---------------------------------------------------------------------------

struct Started {
    docker: ProjectClient,
    spec: ContainerSpec,
    id: String,
    engine: Engine,
}

impl Started {
    async fn new(engine: Engine, project: &Project, spec: ContainerSpec) -> Result<Self, Box<dyn Error>> {
        let docker = Docker::connect(Host::socket(engine_socket()?))?.project(project, NonZero::<usize>::MIN);
        let id = Box::pin(docker.install(&spec)).await?;
        Ok(Self { docker, spec, id, engine })
    }

    async fn of(config: ServerConfig<'_>) -> Result<Self, Box<dyn Error>> {
        let project = project()?;
        Self::new(config.engine, &project, config.container(&project, "server", image(config.engine)?, None)?).await
    }

    async fn cache(engine: Engine) -> Result<Self, Box<dyn Error>> { Self::of(config(engine, Storage::Cache)).await }

    fn container(&self) -> Container<'_> { Container { docker: &self.docker, name: &self.id, engine: self.engine } }

    async fn restart(&self) -> Result<(), DockerError> {
        self.docker.restart(&self.id).await?;
        Box::pin(self.docker.wait_ready(&self.spec, &self.id)).await
    }

    async fn output(&self, command: &[&str]) -> Result<Vec<u8>, DockerError> {
        self.docker.output(&self.id, ExecConfig { cmd: Some(command.iter().map(|&word| word.to_owned()).collect()), user: Some("0".to_owned()), ..ExecConfig::default() }).await
    }

    // --- [SESSIONS]

    async fn endpoint(&self, port: NonZero<u16>) -> Result<Endpoint, Box<dyn Error>> {
        let socket = self.docker.container(&self.id).await?.and_then(|container| container.endpoint(port, |_| true)).ok_or_else(|| format!("Docker published no port for {port}"))?;
        Ok(Endpoint::loopback(socket.port().try_into()?))
    }

    async fn client(&self, login: Login<'_>) -> Result<redis::Client, Box<dyn Error>> { Ok(redis::Client::open(self.endpoint(PORT).await?.url(login)?)?) }

    async fn connect(&self, login: Login<'_>) -> Result<RedisResult<MultiplexedConnection>, Box<dyn Error>> {
        let settings = AsyncConnectionConfig::new().set_connection_timeout(Some(LIMIT)).set_response_timeout(Some(LIMIT));
        Ok(self.client(login).await?.get_multiplexed_async_connection_with_config(&settings).await)
    }

    async fn session(&self, login: Login<'_>) -> Result<MultiplexedConnection, Box<dyn Error>> { Ok(self.connect(login).await??) }

    async fn refuses(&self, login: Login<'_>) -> Result<bool, Box<dyn Error>> {
        match self.connect(login).await? {
            Ok(_) => Ok(false),
            Err(refused) if refused.kind() == ErrorKind::AuthenticationFailed => Ok(true),
            Err(other) => Err(other.into()),
        }
    }

    // --- [ADMINISTRATION]

    async fn administrator(&self) -> Result<Server, Box<dyn Error>> { Ok(self.session(bootstrap()).await?.into()) }

    async fn call<T: FromRedisValue>(&self, words: impl ToRedisArgs) -> Result<T, Box<dyn Error>> { Ok(call(&self.session(bootstrap()).await?, words).await?) }

    async fn change(&self, changes: Changes<'_>) -> Result<(), Box<dyn Error>> { Ok(self.administrator().await?.reconcile(&changes).await.map_err(|failures| format!("{failures:?}"))?) }

    async fn permissions(&self, user: &Tenant) -> Result<Option<String>, Box<dyn Error>> {
        let prefix = format!("user {} ", user.name);
        Ok(self.call::<Vec<String>>(&["ACL", "LIST"]).await?.into_iter().find(|line| line.starts_with(&prefix)))
    }

    async fn dataset(&self, base: &str) -> Result<BTreeMap<String, (Value, Value)>, Box<dyn Error>> {
        let keys = self.call::<Vec<String>>(("KEYS", format!("*{base}*"))).await?;
        let session = self.session(bootstrap()).await?;
        let read = async |command: &str| answers::<Value>(&session, keys.iter().map(|key| format!("{command} {key}"))).await?.into_iter().collect::<RedisResult<Vec<_>>>();
        let (expirations, contents) = (read("PEXPIRETIME").await?, read("DUMP").await?);
        Ok(izip!(keys, expirations, contents).map(|(key, expiration, content)| (key, (expiration, content))).collect())
    }

    async fn captured(&self) -> Result<(Dataset, Vec<u8>), Box<dyn Error>> {
        let mut copy = Vec::new();
        let copying = async |described, snapshot: Snapshot| {
            self.call::<()>(("SET", "after", "the copy")).await?;
            snapshot.write(&mut copy).await?;
            Ok::<_, Box<dyn Error>>(described)
        };
        let described = self.container().capture(bootstrap(), LIMIT, copying).await?;
        Ok((described, copy))
    }
}

struct Tenant {
    name: String,
    password: SecretString,
}

impl Tenant {
    fn new(purpose: &str) -> Self { Self { name: unique(purpose), password: unique("password").into() } }

    fn key(&self, name: &str) -> String { format!("{}{name}", key_prefix(&self.name)) }

    const fn login(&self) -> Login<'_> { Login { user: self.name.as_str(), password: &self.password } }

    fn reaching<'name>(&'name self, namespace: &'name Self, access: Access) -> (&'name str, Option<Grant<'name>>) {
        (&self.name, Some(Grant { scope: Scope::Namespace { name: &namespace.name, access }, passwords: nev![&self.password] }))
    }

    fn granted(&self) -> (&str, Option<Grant<'_>>) { self.reaching(self, Access::Write) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SERVERS]

fn unique(purpose: &str) -> String { format!("{purpose}-{:012x}", Uuid::new_v4().as_u128() >> 80) }

fn project() -> io::Result<Project> {
    let project = Project::new(NAMESPACE.clone(), unique("server"));
    own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
    Ok(project)
}

fn image(engine: Engine) -> Result<PinnedImage, Box<dyn Error>> { Ok(zirbana_docker_tests::image(&engine.to_string())?.parse()?) }

fn opened(copy: &[u8]) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(copy)?;
    Ok(File::from_std(file))
}

fn neighbors(base: &str) -> [Tenant; 2] { [format!(r"{base}[x]\*?"), format!(r"{base}[x]\*?:other")].map(|name| Tenant { name, ..Tenant::new("") }) }

// --- [REQUESTS]

async fn call<T: FromRedisValue>(session: &MultiplexedConnection, words: impl ToRedisArgs) -> RedisResult<T> { Cmd::new().arg(words).query_async(&mut session.clone()).await }

async fn answers<T: FromRedisValue>(session: &MultiplexedConnection, lines: impl IntoIterator<Item = impl AsRef<str>>) -> RedisResult<Vec<RedisResult<T>>> {
    let mut batch = pipe();
    batch.ignore_errors();
    lines.into_iter().for_each(|line| _ = batch.add_command(Cmd::new().arg(line.as_ref().split(' ').collect::<Vec<_>>()).take()));
    batch.query_async(&mut session.clone()).await
}

async fn admitted<'line>(session: &MultiplexedConnection, lines: impl Iterator<Item = &'line str> + Clone) -> RedisResult<Vec<&'line str>> {
    let is_denied = |attempt: &RedisResult<Value>| attempt.as_ref().err().map(RedisError::kind) == Some(ErrorKind::Server(ServerErrorKind::NoPerm));
    Ok(iter::zip(lines.clone(), answers::<Value>(session, lines).await?).filter(|(_, attempt)| !is_denied(attempt)).map(|(line, _)| line).collect())
}

async fn has_ended(session: &MultiplexedConnection) -> bool { call::<String>(session, "PING").await.is_err_and(|ended| ended.is_unrecoverable_error()) }

// --- [COMMANDS]

fn lines(command: &str, key: &str) -> impl Iterator<Item = String> {
    let stated: [&[(usize, &str)]; 6] = [&[], &[(0, "1")], &[(1, "1")], &[(0, "MEMORY")], &[(0, "STREAMS")], &[(0, "GROUP"), (3, "STREAMS")]];
    (0..8).cartesian_product(stated).map(move |(length, words)| {
        let argument = |place| words.iter().find(|(at, _)| *at == place).map_or(key, |(_, word)| word);
        command.split('|').chain((0..length).map(argument)).join(" ")
    })
}

async fn judged<'line>(administrator: &MultiplexedConnection, Tenant { name, .. }: &Tenant, asked: &[(&'line str, String)], is_granted: bool) -> RedisResult<BTreeSet<&'line str>> {
    let judgments = answers::<String>(administrator, asked.iter().map(|(_, line)| format!("ACL DRYRUN {name} {line}"))).await?;
    Ok(iter::zip(asked, judgments).filter(|(_, judgment)| judgment.as_ref().is_ok_and(|text| (text == "OK") == is_granted)).map(|((command, _), _)| *command).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SCOPES]

#[rstest]
#[tokio::test]
async fn a_user_reaches_its_own_keys_and_channels_and_nothing_of_another(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (server, base) = (Started::cache(engine).await?, unique("scope"));
    let [user, other] = neighbors(&base);
    server.change(Changes { users: [user.granted(), other.granted()].into(), .. }).await?;
    let (administrator, session, owner) = (server.session(bootstrap()).await?, server.session(user.login()).await?, server.session(other.login()).await?);
    let (own, key, value) = (user.key("key"), other.key("key"), unique("value"));
    call::<()>(&owner, ("SET", &key, &value)).await?;
    call::<()>(&session, ("SET", &own, "own")).await?;
    assert_eq!(call::<String>(&session, ("GET", &own)).await?, "own");
    let reached = Server::from(session.clone());
    reached.check_prefix(&user.key("")).await?;
    for prefix in [other.key(""), String::new()] {
        assert_matches!(reached.check_prefix(&prefix).await, Err(ValkeyError::Prefix { prefix: refused, .. }) if refused == prefix);
    }

    let listed = call::<Vec<String>>(&administrator, &["COMMAND", "LIST"]).await?;
    let asked = listed.iter().flat_map(|command| lines(command, &key).map(move |line| (command.as_str(), line))).collect::<Vec<_>>();
    let located = answers::<Vec<(String, Vec<String>)>>(&administrator, asked.iter().map(|(_, line)| format!("COMMAND GETKEYSANDFLAGS {line}"))).await?;
    let naming = iter::zip(&asked, located).filter(|(_, keys)| keys.as_ref().is_ok_and(|keys| keys.iter().any(|(name, _)| *name == key))).map(|(line, _)| line.clone());
    let aimed = naming.chain(["publish", "spublish", "subscribe", "ssubscribe"].map(|command| (command, format!("{command} {key} {key}")))).collect::<Vec<_>>();

    let (before, beyond) = (server.dataset(&base).await?, other.key(""));
    let channels = ["PSUBSCRIBE *".to_owned(), format!("PSUBSCRIBE {beyond}*"), format!("SUBSCRIBE __keyspace@0__:{key}"), "CLIENT TRACKING ON BCAST".to_owned()];
    let index = format!("FT.CREATE {own} PREFIX 1 {beyond} SCHEMA text TEXT");
    let modules = ["TS.QUERYINDEX room=study", "TS.MGET FILTER room=study", "TS.MRANGE - + FILTER room=study", "FT._LIST", &index].into_iter().filter(|_| engine == Engine::Redis);
    let requests = aimed.iter().map(|(_, line)| line.as_str()).chain(channels.iter().map(String::as_str)).chain(modules);
    assert_eq!(admitted(&session, requests).await?, [""; 0], "commands of {} that reached {key}", user.name);
    let undeclared = async |caller: &MultiplexedConnection| call::<String>(caller, ("EVAL", "return redis.call('GET', ARGV[1])", 0, &key)).await;
    assert_eq!(undeclared(&owner).await?, value);
    assert_matches!(undeclared(&session).await, Err(refused) if matches!(refused.kind(), ErrorKind::Server(ServerErrorKind::NoPerm | ServerErrorKind::ResponseError)));
    assert_eq!(server.dataset(&base).await?, before, "keys after every attempt of {}", user.name);

    let category = async |name: &str| call::<BTreeSet<String>>(&administrator, &["COMMAND", "LIST", "FILTERBY", "ACLCAT", name]).await;
    let (dangerous, read, write) = (category("dangerous").await?, category("read").await?, category("write").await?);
    let scoped = aimed.iter().map(|(command, _)| *command).collect::<BTreeSet<_>>();
    let withheld = &scoped - &judged(&administrator, &other, &aimed, true).await?;
    assert_eq!(withheld.into_iter().filter(|command| !dangerous.contains(*command)).collect::<Vec<_>>(), [""; 0], "commands refused to {} on {key}", other.name);
    let is_container = |command: &str| listed.iter().any(|nested| nested.split_once('|').is_some_and(|(container, _)| container == command));
    let is_shared = |command: &str| {
        [&dangerous, &read, &write].into_iter().any(|commands| commands.contains(command))
            || ["function|", "pubsub|"].into_iter().any(|container| command.starts_with(container))
            || matches!(command, "client|tracking" | "script|flush")
    };
    let refused = judged(&administrator, &user, &asked, false).await?;
    let whole = listed.iter().map(String::as_str).filter(|command| is_shared(command) && !is_container(command) && *command != "info" && !scoped.contains(command) && !refused.contains(command));
    assert_eq!(whole.collect::<Vec<_>>(), [""; 0], "commands on the whole server that {} may run", user.name);
    Ok(())
}

#[tokio::test]
async fn a_retired_namespace_loses_its_keys_and_every_login_of_its_own_and_no_other() -> Result<(), Box<dyn Error>> {
    let (server, base, neighbor) = (Started::cache(Engine::Valkey).await?, unique("retired"), Tenant::new("neighbor"));
    let [retired, other] = neighbors(&base);
    let [own, nested] = [&retired, &other].map(|tenant| tenant.key(""));
    let seeding = "for at = 1, 2500 do redis.call('SET', ARGV[1] .. at, at) end return 'seeded'";
    assert_eq!(server.call::<String>(("EVAL", seeding, 0, &own)).await?, "seeded");
    let beside = [own.trim_end_matches(':').to_owned(), format!("x{own}key"), format!("{nested}key"), format!("{nested}{own}key"), format!("{}:key", retired.name), format!("{base}x*z:key")];
    server.call::<()>(("MSET", &beside.each_ref().map(|key| (key, "kept")))).await?;
    let (session, namespace) = (server.administrator().await?, BTreeSet::from([retired.name.as_str()]));
    let foreign = beside.iter().map(|key| key.split_inclusive(':').next().unwrap_or_default().to_owned()).collect::<BTreeSet<_>>();
    let found = (session.other_prefixes(&namespace, beside.len()).await?, session.other_prefixes(&namespace, 2).await?.len());
    assert_eq!(found, (foreign, 2), "prefixes in use beside that of {}, up to a limit", retired.name);

    let [former, next] = ["former", "next"].map(Tenant::new);
    let users = [former.reaching(&retired, Access::Write), next.reaching(&retired, Access::Write), retired.reaching(&neighbor, Access::Write)].into();
    server.change(Changes { users, .. }).await?;
    let (binary, lookalike, mixed) = (b"binary\xff".as_slice(), "binary\u{fffd}".as_bytes(), b"mixed".as_slice());
    for (user, keys, channels) in [(binary, &retired, &retired), (lookalike, &neighbor, &neighbor), (mixed, &retired, &neighbor)] {
        server.call::<()>(("ACL", "SETUSER", user, "reset", "resetchannels", format!("~{}", keys.key("*")), format!("&{}", channels.key("*")))).await?;
    }
    let (peer, counter, before) = (server.session(retired.login()).await?, neighbor.key("counter"), session.users().await?);
    assert_eq!(call::<u64>(&peer, ("INCR", &counter)).await?, 1);
    server.change(Changes { retired_namespaces: namespace.clone(), erased_namespaces: namespace, .. }).await?;
    assert_eq!(&before - &session.users().await?, BTreeSet::from([former.name.into_bytes(), next.name.into_bytes(), binary.to_vec()]), "logins that left with {}", retired.name);
    assert_eq!(call::<u64>(&peer, ("INCR", &counter)).await?, 2, "the open session of a login named {} that serves {}", retired.name, neighbor.name);
    assert_eq!(server.dataset(&base).await?.into_keys().collect::<BTreeSet<_>>(), BTreeSet::from(beside), "keys beside those of {}", retired.name);
    Ok(())
}

#[tokio::test]
async fn a_reader_gets_the_keys_of_its_namespace_alone_and_changes_none() -> Result<(), Box<dyn Error>> {
    let (server, [owner, reader, other]) = (Started::cache(Engine::Valkey).await?, ["owner", "reader", "other"].map(Tenant::new));
    let [key, beside] = [&owner, &other].map(|tenant| tenant.key("key"));
    server.call::<()>(("MSET", &[(&key, "kept"), (&beside, "kept")])).await?;
    let reads = || reader.reaching(&owner, Access::Read);
    server.change(Changes { users: [owner.granted(), reads()].into(), .. }).await?;

    let reading = server.session(reader.login()).await?;
    assert_eq!(Server::from(reading.clone()).statistics().await?.max_memory(), Some(0), "clients send INFO when they connect");
    let withheld = [
        format!("SET {key} changed"),
        format!("DEL {key}"),
        format!("EVAL return(redis.call('SET',KEYS[1],'changed')) 1 {key}"),
        format!("PUBLISH {key} changed"),
        "SCAN 0".to_owned(),
        format!("GET {beside}"),
    ];
    assert_eq!(admitted(&reading, withheld.iter().map(String::as_str)).await?, [""; 0], "commands a reader may run");
    assert_eq!(call::<String>(&reading, ("GET", &key)).await?, "kept");

    let retired = BTreeSet::from([owner.name.as_str()]);
    server.change(Changes { users: [reads()].into(), retired_namespaces: retired.clone(), .. }).await?;
    assert_eq!([server.refuses(owner.login()).await?, server.refuses(reader.login()).await?], [true, false], "a granted reader outlives the owner");
    server.change(Changes { retired_namespaces: retired, .. }).await?;
    assert!(server.refuses(reader.login()).await?, "a reader leaves with its namespace");
    Ok(())
}

#[tokio::test]
async fn tenants_that_come_and_go_at_once_leave_a_standing_login_alone() -> Result<(), Box<dyn Error>> {
    let (server, standing) = (Started::cache(Engine::Valkey).await?, Tenant::new("standing"));
    server.change(Changes { users: [standing.granted()].into(), .. }).await?;
    let session = server.session(standing.login()).await?;
    call::<()>(&session, ("SET", standing.key("key"), "kept")).await?;
    let state = async || Ok::<_, Box<dyn Error>>((server.call::<Vec<String>>(&["ACL", "LIST"]).await?, server.call::<Vec<String>>(("KEYS", "*")).await?));
    let before = state().await?;
    let lease = async || {
        let tenant = Tenant::new("tenant");
        server.change(Changes { users: [tenant.granted()].into(), .. }).await?;
        call::<()>(&server.session(tenant.login()).await?, ("SET", tenant.key("key"), "leased")).await?;
        server.change(Changes { users: [(tenant.name.as_str(), None)].into(), erased_namespaces: [tenant.name.as_str()].into(), .. }).await
    };
    join_all(iter::repeat_with(lease).take(16)).await.into_iter().collect::<Result<(), _>>()?;
    assert_eq!((state().await?, call::<String>(&session, "PING").await?), (before, "PONG".to_owned()), "logins, keys and the open session beside the tenants");
    Ok(())
}

// --- [LOGINS]

#[tokio::test]
async fn a_dropped_password_ends_the_sessions_of_its_user_alone() -> Result<(), Box<dyn Error>> {
    let (server, user) = (Started::cache(Engine::Valkey).await?, Tenant::new("rotated"));
    let (next, neighbor) = (Tenant { name: user.name.clone(), ..Tenant::new("") }, Tenant { name: format!("{}_archive", user.name), password: user.password.clone() });
    let scope = Scope::Namespace { name: &user.name, access: Access::Write };
    let rotated = async |passwords| server.change(Changes { users: [(user.name.as_str(), Some(Grant { scope, passwords })), neighbor.granted()].into(), .. }).await;
    rotated(nev![&user.password]).await?;
    let (opened, beside, channel) = (server.session(user.login()).await?, server.session(neighbor.login()).await?, user.key("news"));
    let mut subscriber = server.client(user.login()).await?.get_async_pubsub().await?;
    subscriber.subscribe(&channel).await?;
    rotated(nev![&user.password]).await?;
    rotated(nev![&user.password, &next.password]).await?;
    let received = server.call::<u64>(("PUBLISH", &channel, "issue")).await?;
    assert_eq!((call::<String>(&opened, "PING").await?, received), ("PONG".to_owned(), 1), "a session and a subscription outlive a repeated grant and an added password");
    let renewed = server.session(next.login()).await?;

    rotated(nev![&next.password]).await?;
    assert!(has_ended(&opened).await && has_ended(&renewed).await, "every session of the user ends with the dropped password");
    let last = server.session(next.login()).await?;
    assert!(server.refuses(user.login()).await?, "the dropped password");
    server.change(Changes { users: [next.reaching(&user, Access::Read)].into(), .. }).await?;
    assert!(has_ended(&last).await, "a session that could write before its user only reads");
    let last = server.session(next.login()).await?;
    server.change(Changes { users: [(user.name.as_str(), None)].into(), .. }).await?;
    assert!(has_ended(&last).await && server.refuses(next.login()).await?, "a session and a login of a removed user");
    assert_eq!((server.permissions(&user).await?, call::<String>(&beside, "PING").await?), (None, "PONG".to_owned()), "a removed user, and the session of {}", neighbor.name);
    Ok(())
}

#[rstest]
#[case::valkey(Engine::Valkey, "resetdbs")]
#[case::redis(Engine::Redis, "skip-sanitize-payload")]
#[tokio::test]
async fn a_user_altered_by_hand_returns_to_its_scope(#[case] engine: Engine, #[case] own: &str) -> Result<(), Box<dyn Error>> {
    let (server, user) = (Started::cache(engine).await?, Tenant::new("altered"));
    let restoring = async || server.change(Changes { users: [user.granted()].into(), .. }).await;
    restoring().await?;
    let (session, (name, grant), listed) = (server.administrator().await?, user.granted(), server.permissions(&user).await?);
    let desired = grant.map(|grant| (name, grant)).into_iter().collect::<BTreeMap<_, _>>();
    let state = async || session.login_states(&desired).await.map(|states| states.into_values().collect::<Vec<_>>());
    for rule in ["off", "nopass", ">another", "resetkeys", "~*", "&*", "+flushall", "-get", "+@all", "(~* +get)", own] {
        assert_eq!(server.call::<String>(("ACL", "SETUSER", name, rule)).await?, "OK");
        assert_eq!(state().await?, [LoginState::Altered], "a user altered by `{rule}`");
        restoring().await?;
        assert_eq!((state().await?, server.permissions(&user).await?), (vec![LoginState::Granted], listed.clone()), "after `{rule}` and a reconcile");
    }
    server.change(Changes { users: [(name, None)].into(), .. }).await?;
    assert_eq!(state().await?, [LoginState::Absent]);
    Ok(())
}

#[tokio::test]
async fn a_refused_change_is_named_and_holds_back_no_other() -> Result<(), Box<dyn Error>> {
    let (server, invalid) = (Started::cache(Engine::Valkey).await?, Tenant { name: "a name with spaces".to_owned(), ..Tenant::new("") });
    let ([user, limited], namespaces) = (["beside", "limited"].map(Tenant::new), ["first", "second"].map(Tenant::new));
    let failures = server.administrator().await?.reconcile(&Changes { users: [invalid.granted(), user.granted()].into(), .. }).await.map_err(Vec::from);
    assert_matches!(
        failures.as_ref().map_err(Vec::as_slice),
        Err([ValkeyError::Command { subject: Some(Subject::User(refused)), command: "ACL SETUSER", source }])
            if *refused == invalid.name && source.kind() == ErrorKind::Server(ServerErrorKind::ResponseError)
    );
    assert!(!server.refuses(user.login()).await?, "the user beside the refused one signs in");

    server.call::<()>(("ACL", "SETUSER", &limited.name, "on", format!(">{}", limited.password.expose_secret()), "~*", "+@all", "-unlink")).await?;
    server.call::<()>(("MSET", &namespaces.each_ref().map(|namespace| (namespace.key("key"), "kept")))).await?;
    let erasing = Changes { erased_namespaces: namespaces.iter().map(|namespace| namespace.name.as_str()).collect(), .. };
    let failures = Server::from(server.session(limited.login()).await?).reconcile(&erasing).await.err().into_iter().flatten();
    let named = failures.map(|failure| match failure {
        ValkeyError::Command { command: "UNLINK", subject: Some(Subject::Namespace(namespace)), .. } => Ok(namespace),
        other => Err(other),
    });
    assert_eq!(named.collect::<Result<Vec<_>, _>>()?, namespaces.each_ref().map(|namespace| namespace.name.as_str()), "every namespace that could not be erased");
    Ok(())
}

// --- [SAVES]

#[rstest]
#[case::with_a_configuration_file(Engine::Valkey, &["/data/users"], "requirepass zirbana-trial\n", None)]
#[case::with_an_acl_file_and_a_withheld_configuration(Engine::Valkey, &["--aclfile", "/data/users"], "user default on >zirbana-trial ~* &* +@all -config\n", None)]
#[case::from_the_command_line_alone(Engine::Valkey, &["--requirepass", "zirbana-trial"], "", Some("CONFIG REWRITE"))]
#[case::whose_image_loads_modules(Engine::Redis, &["/data/users"], "requirepass zirbana-trial\n", Some("nothing"))]
#[tokio::test]
async fn users_of_a_server_outlive_its_restart_or_are_reported_as_unsaved(
    #[case] engine: Engine,
    #[case] arguments: &[&str],
    #[case] users: &str,
    #[case] unsaved: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let command = iter::once(format!("{engine}-server")).chain(arguments.iter().copied().map(str::to_owned)).collect();
    let ping = nev![format!("{engine}-cli"), "-a".to_owned(), PASSWORD.expose_secret().to_owned(), "-e".to_owned(), "ping".to_owned()];
    let uploads = vec![Upload { path: "/data/users".to_owned(), owner: FileOwner::Ids(999, 0), bytes: users.as_bytes().to_vec().into(), .. }];
    let project = project()?;
    let service = ContainerSpec::service(&project, "server", image(engine)?, &[(PORT, None)], ContainerCreateBody { cmd: Some(command), ..ContainerCreateBody::default() });
    let server = Started::new(engine, &project, ContainerSpec { probe: Probe { check: Some(Check::Command(ping)), .. }, uploads, ..service }).await?;
    let [user, erased] = ["granted", "erased"].map(Tenant::new);
    server.call::<()>(("SET", erased.key("key"), "gone")).await?;
    let changes = Changes { users: [user.granted()].into(), erased_namespaces: [erased.name.as_str()].into(), .. };
    let failures = server.administrator().await?.reconcile(&changes).await.err().into_iter().flatten().map(|failure| match failure {
        ValkeyError::Command { command, subject: None, .. } => Ok(command),
        ValkeyError::Unsaved => Ok("nothing"),
        other => Err(other),
    });
    assert_eq!(failures.collect::<Result<Vec<_>, _>>()?, unsaved.into_iter().collect::<Vec<_>>(), "how the server failed to save its users");
    assert_eq!((server.refuses(user.login()).await?, server.call::<u64>(("EXISTS", erased.key("key"))).await?), (false, 0), "every change applies until the restart");
    let erasing = Changes { users: BTreeMap::new(), ..changes };
    assert_matches!(server.administrator().await?.reconcile(&erasing).await, Ok(()), "an erase leaves no user to save");
    server.restart().await?;
    assert_eq!([server.refuses(bootstrap()).await?, server.refuses(user.login()).await?], [false, unsaved.is_some()], "the administrator and the user after the restart");
    Ok(())
}

#[tokio::test]
async fn a_server_in_memory_keeps_its_settings_and_its_administrator_alone_over_a_restart() -> Result<(), Box<dyn Error>> {
    let user = Tenant::new("forgotten");
    let settings = BTreeMap::from([("io-threads", "2"), ("lazyfree-lazy-expire", "no")].map(|(option, value)| (option.to_owned(), value.to_owned())));
    let server = Started::of(ServerConfig { max_memory: NonZero::new(64 << 20), settings: settings.clone(), ..config(Engine::Valkey, Storage::Memory) }).await?;
    server.change(Changes { users: [user.granted()].into(), .. }).await?;
    server.call::<()>(("SET", user.key("key"), "forgotten")).await?;
    server.restart().await?;
    assert_eq!((server.call::<u64>("DBSIZE").await?, server.refuses(user.login()).await?), (0, true));
    let configured = server.call::<BTreeMap<String, String>>(("CONFIG", "GET", "io-threads", "lazyfree-lazy-expire", "maxmemory")).await?;
    assert_eq!(configured, settings.into_iter().chain([("maxmemory".to_owned(), "67108864".to_owned())]).collect(), "options the server runs with");
    Ok(())
}

#[tokio::test]
async fn a_withdrawn_administrator_stays_away_after_a_failed_save_and_a_restart() -> Result<(), Box<dyn Error>> {
    let (server, [first, second]) = (Started::cache(Engine::Valkey).await?, ["withdrawn", "successor"].map(Tenant::new));
    let (container, session, withdrawn, successor) = (server.container(), server.session(bootstrap()).await?, first.login(), second.login());
    container.issue_administrator(bootstrap(), withdrawn, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    assert_eq!(call::<String>(&session, "PING").await?, "PONG", "the former administrator works until it retires");
    container.retire_administrator(withdrawn, ADMINISTRATOR, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    container.issue_administrator(withdrawn, successor, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    server.output(&["chmod", "a-w", "/data"]).await?;
    let unsaved = container.retire_administrator(successor, withdrawn.user, LIMIT).await.map_err(Vec::from);
    server.output(&["chmod", "u+w", "/data"]).await?;
    assert_matches!(unsaved.as_ref().map_err(Vec::as_slice), Err([ValkeyError::Command { command: "ACL SAVE", .. }]));

    server.restart().await?;
    for (login, is_refused) in [(bootstrap(), true), (withdrawn, true), (successor, false)] {
        assert_eq!(server.refuses(login).await?, is_refused, "whether {} is refused", login.user);
    }
    assert_eq!(container.administrator().await?.map(|(user, _)| user).as_deref(), Some(successor.user));
    Ok(())
}

#[tokio::test]
async fn the_first_administrator_ends_with_a_later_one_when_nobody_had_retired_it() -> Result<(), Box<dyn Error>> {
    let (server, [first, second]) = (Started::cache(Engine::Valkey).await?, ["recorded", "successor"].map(Tenant::new));
    let (container, recorded, successor) = (server.container(), first.login(), second.login());
    container.issue_administrator(bootstrap(), recorded, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    container.issue_administrator(recorded, successor, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    assert!(!server.refuses(bootstrap()).await?, "the first administrator works until a later one retires");
    container.retire_administrator(successor, recorded.user, LIMIT).await.map_err(|failures| format!("{failures:?}"))?;
    for (login, is_refused) in [(bootstrap(), true), (recorded, true), (successor, false)] {
        assert_eq!(server.refuses(login).await?, is_refused, "whether {} is refused", login.user);
    }
    Ok(())
}

// --- [CERTIFICATES]

#[rstest]
#[tokio::test]
async fn a_renewed_certificate_serves_new_clients_once_the_server_accepts_it_and_ends_no_session(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (project, image) = (project()?, image(engine)?);
    let spec = |issued: &CertifiedKey<KeyPair>, key: &KeyPair| {
        let (chain, key) = (issued.cert.pem(), SecretString::from(key.serialize_pem()));
        ServerConfig { certificate: Some(Certificate { chain: &chain, key: &key }), ..config(engine, Storage::Memory) }.container(&project, "secured", image.clone(), None)
    };
    let [first, renewed] = [(), ()].try_map(|()| generate_simple_self_signed(["127.0.0.1".to_owned()]))?;
    let server = Started::new(engine, &project, spec(&first, &first.signing_key)?).await?;
    let secured = async |server: &Started, tls| server.endpoint(TLS_PORT).await.map(|endpoint| Endpoint { tls, ..endpoint });
    let connect = async |server: &Started, tls| Ok::<_, Box<dyn Error>>(Server::connect(&secured(server, tls).await?, bootstrap(), LIMIT).await);
    let trusting = |authorities: &[&CertifiedKey<KeyPair>]| Tls::Authority(authorities.iter().map(|issued| issued.cert.pem()).collect());
    let session = connect(&server, trusting(&[&renewed, &first])).await??;
    for tls in [Tls::Platform, Tls::Unverified, trusting(&[&renewed])] {
        assert_matches!(connect(&server, tls.clone()).await?, Err(ValkeyError::Connection { .. }), "a client gets no server that {tls:?} cannot prove, and sends it no password");
    }

    let refused = Box::pin(server.docker.install(&spec(&renewed, &first.signing_key)?)).await;
    assert_matches!(refused, Err(DockerError::Exited { .. }), "a certificate with the key of another one");
    connect(&server, trusting(&[&first])).await??;
    assert_eq!(Box::pin(server.docker.install(&spec(&renewed, &renewed.signing_key)?)).await?, server.id, "the server goes on");
    assert_eq!(session.users().await?, BTreeSet::from([ADMINISTRATOR.as_bytes().to_vec()]), "the session goes on");
    assert_matches!(connect(&server, trusting(&[&first])).await?, Err(ValkeyError::Connection { .. }), "the former certificate is out of use");
    let copied = Snapshot::take(&secured(&server, trusting(&[&renewed])).await?, bootstrap(), LIMIT).await?.write(&mut Vec::<u8>::new()).await?;
    assert!(copied > 0, "a copy crosses the encrypted port");

    server.docker.stop(&server.id).await?;
    let server = Started { id: Box::pin(server.docker.install(&spec(&first, &first.signing_key)?)).await?, ..server };
    connect(&server, trusting(&[&first])).await?.map(drop).map_err(Into::into)
}

// --- [COPIES]

#[rstest]
#[tokio::test]
async fn a_restored_server_holds_the_copy_and_what_is_written_after_it(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    const TYPED: [&str; 14] = [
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
    const MODULES: [&str; 4] = ["JSON.SET @:document $ [1]", "PEXPIREAT @:document EXPIRY", "TS.ADD @:series 1 21", "BF.ADD @:filter held"];
    let (source, base) = (Started::cache(engine).await?, unique("copied"));
    let expiry = (Timestamp::now().as_millisecond() + 3_600_000).to_string();
    let seeds = TYPED.iter().chain(MODULES.iter().filter(|_| engine == Engine::Redis)).map(|line| line.replace('@', &base).replace("EXPIRY", &expiry));
    answers::<Value>(&source.session(bootstrap()).await?, seeds).await?.into_iter().collect::<RedisResult<Vec<_>>>()?;
    let (seeded, (described, copy)) = (source.dataset(&base).await?, source.captured().await?);
    let damaged = copy.split_last().map(|(last, whole)| [whole, &[!last]].concat()).ok_or("the copy is empty")?;
    let target = Started::of(config(engine, Storage::Durable { volume: Some(unique_name("restored")?) })).await?;
    let rehearsal = target.container().rehearse(&described, opened(&copy)?).await?;
    assert_eq!((rehearsal.keys, rehearsal.capacity), (u64::try_from(seeded.len())?, Capacity::Sufficient), "keys an isolated server loads from the copy");
    let (server, later) = (target.container(), format!("{base}:later"));
    assert_matches!(server.rehearse(&described, opened(&damaged)?).await, Err(ValkeyError::Docker(refused)) if matches!(*refused, DockerError::Exited { .. }), "a copy whose checksum is wrong");

    let write = async |value: &str| target.call::<()>(("SET", &later, value)).await;
    let read = async || target.call::<Option<String>>(("GET", &later)).await;
    let [withdrawn, first, stopped, broken, second, whole] = [(); 6].map(|()| Restoration { id: Uuid::new_v4() });
    assert_matches!(first.stage(source.container(), opened(&copy)?).await, Err(ValkeyError::NotDurable { container }) if container == source.id, "a cache empties itself at its next start");
    assert_matches!(first.install(server).await, Err(ValkeyError::Restore { stage: Stage::Absent, .. }), "an installation before its copy is there");
    write("replaced").await?;
    withdrawn.stage(server, opened(&copy)?).await?;
    let (lost, waiting) = (Fault::LostRequest.at(0), format!("/containers/{}/exec", target.id));
    let proxy = Proxy::new(engine_socket()?, &lost, move |_, uri| uri.path().ends_with(&waiting))?;
    let disconnected = ProjectClient { docker: Docker::connect(Host::socket(&proxy.socket))?, ..target.docker.clone() };
    let undone = withdrawn.undo(Container { docker: &disconnected, ..server }).await;
    assert_matches!(undone, Err(ValkeyError::Docker(unanswered)) if unanswered.is_disconnected(), "a restoration is not undone while nobody knows whether the server answers");
    target.output(&["mkdir", &withdrawn.former()]).await?;
    target.docker.stop(&target.id).await?;
    for _ in 0..2 {
        withdrawn.undo(server).await?;
        assert_eq!(withdrawn.admit(server).await?, Stage::Absent, "a restoration that is undone leaves no copy");
    }
    assert_eq!(read().await?.as_deref(), Some("replaced"), "a server its installation had stopped runs again, with its data");

    first.stage(server, opened(&copy)?).await?;
    assert_matches!(first.forget(server).await, Err(ValkeyError::Restore { stage: Stage::Staged, .. }), "nothing was replaced yet");
    first.install(server).await?;
    assert_eq!((target.dataset(&base).await?, read().await?), (seeded.clone(), None), "the copy replaces what the server held");
    assert_matches!(first.undo(server).await, Err(ValkeyError::Restore { stage: Stage::Installed, .. }), "the only copy of the former data stays");
    write("written").await?;
    for _ in 0..2 {
        first.forget(server).await?;
        first.stage(server, opened(&copy)?).await?;
        first.install(server).await?;
    }
    assert_eq!((read().await?.as_deref(), first.admit(server).await?), (Some("written"), Stage::Gone), "a repeated restoration keeps what was written after it");

    for _ in 0..2 {
        stopped.undo(server).await?;
        assert_eq!(read().await?.as_deref(), Some("written"), "data an exchange had begun to move is back");
        stopped.stage(server, opened(&copy)?).await?;
        target.output(&["sh", "-ec", r#"mkdir "$1"; mv /data/appendonlydir "$1/""#, "sh", &stopped.former()]).await?;
    }
    target.docker.remove(&target.id).await?;
    let target = Started::new(engine, &target.docker.project, target.spec).await?;
    let server = target.container();
    let read = async || target.call::<Option<String>>(("GET", &later)).await;
    assert_eq!(target.dataset(&base).await?, seeded, "a container made again finishes the exchange its predecessor began");
    target.call::<()>(("SET", &later, "written")).await?;
    stopped.install(server).await?;
    assert_eq!(read().await?.as_deref(), Some("written"), "the restoration goes on behind the exchange");

    let unloaded = async |restoration: Restoration| {
        restoration.stage(server, opened(&damaged)?).await?;
        let outcome = timeout(LIMIT, restoration.install(server)).await?;
        assert_matches!(outcome, Err(ValkeyError::Unloaded { id, .. }) if id == restoration.id, "a server that ends while it loads the copy ends the wait");
        assert_matches!(stopped.forget(server).await, Err(ValkeyError::Restore { id, stage: Stage::Exchanged }) if id == restoration.id, "data that may be the last to load stays");
        Ok::<_, Box<dyn Error>>(())
    };
    unloaded(broken).await?;
    unloaded(second).await?;
    second.undo(server).await?;
    broken.undo(server).await?;
    assert_eq!(read().await?.as_deref(), Some("written"), "the data below two copies that do not load serves again");
    unloaded(broken).await?;
    whole.stage(server, opened(&copy)?).await?;
    whole.install(server).await?;
    assert_eq!(target.dataset(&base).await?, seeded, "a server that could not load a copy takes another one");
    assert_matches!(broken.undo(server).await, Err(ValkeyError::Restore { stage: Stage::Installed, .. }), "the data of a later restoration stays");
    broken.forget(server).await?;
    first.forget(server).await?;
    assert_eq!(first.admit(server).await?, Stage::Gone, "a finished restoration stays so behind later ones");
    Ok(())
}

#[tokio::test]
async fn a_rehearsal_says_what_its_server_does_with_a_copy_beyond_its_memory() -> Result<(), Box<dyn Error>> {
    const MEMORY: NonZero<u64> = NonZero::new(96 << 20).unwrap();
    let source = Started::cache(Engine::Valkey).await?;
    let large = "for at = 1, 160 do redis.call('SET', at, string.rep('x', 1048576)) end return 'seeded'";
    assert_eq!(source.call::<String>(("EVAL", large, 0)).await?, "seeded");
    let (described, copy) = source.captured().await?;
    let limited = async |storage, max_memory, memory: Option<i64>| {
        let project = project()?;
        let mut spec = ServerConfig { max_memory, ..config(Engine::Valkey, storage) }.container(&project, "limited", image(Engine::Valkey)?, None)?;
        let host = spec.body.0.host_config.get_or_insert_default();
        (host.memory, host.memory_swap) = (memory, memory);
        Started::new(Engine::Valkey, &project, spec).await
    };

    let small = limited(Storage::Durable { volume: None }, None, Some(MEMORY.get().cast_signed())).await?;
    let session = small.session(bootstrap()).await?;
    let refused = small.container().rehearse(&described, opened(&copy)?).await;
    assert_matches!(refused, Err(ValkeyError::Memory { container, limit, .. }) if container == small.id && limit == MEMORY.get(), "a container without room for the copy");
    assert_eq!(call::<String>(&session, "PING").await?, "PONG", "the session of the server beside the rehearsal");

    let evicting = limited(Storage::Cache, Some(MEMORY), None).await?.container().rehearse(&described, opened(&copy)?).await?;
    let full = limited(Storage::Durable { volume: None }, Some(MEMORY), None).await?;
    let exhausted = full.container().rehearse(&described, opened(&copy)?).await?;
    assert_eq!([evicting, exhausted].map(|rehearsal| (rehearsal.keys, rehearsal.capacity)), [(160, Capacity::Evicting { limit: MEMORY }), (160, Capacity::Exhausted { limit: MEMORY })]);
    let restoration = Restoration { id: Uuid::new_v4() };
    restoration.stage(full.container(), opened(&copy)?).await?;
    restoration.install(full.container()).await?;
    let session = full.session(bootstrap()).await?;
    assert_eq!(call::<u64>(&session, "DBSIZE").await?, 160, "a server loads a copy beyond its own limit");
    assert_matches!(call::<()>(&session, ("SET", "later", "x")).await, Err(refused) if refused.code() == Some("OOM"), "what the rehearsal said of its writes");
    Ok(())
}

#[tokio::test]
async fn keys_of_a_copy_move_under_another_prefix_with_the_time_they_have_left() -> Result<(), Box<dyn Error>> {
    const LIFETIME: i64 = 3_600_000;
    const MANY: &str = "for at = 1, 250 do redis.call('SET', ARGV[1] .. 'item' .. at, at) end return 'seeded'";
    let (source, target, [former, next]) = (Started::cache(Engine::Valkey).await?, Started::cache(Engine::Valkey).await?, ["moved", "next"].map(Tenant::new));
    assert_eq!(source.call::<String>(("EVAL", MANY, 0, former.key(""))).await?, "seeded");
    source.call::<()>(("SET", former.key("cart\n7"), "kept", "PX", LIFETIME)).await?;
    source.call::<()>(("HSET", former.key("total"), "sum", 3)).await?;
    let sent = source.dataset(&former.key("")).await?;
    source.call::<()>(("MSET", former.key("session:7"), "ali", former.key("session:"), "ali", format!("{}s:item1", former.name), "ali")).await?;

    let ((described, copy), mut exported) = (source.captured().await?, Vec::new());
    let exporting = async |server: Server| server.export_keys(&former.name, |name| name.starts_with(b"session:"), &mut exported).await;
    assert_eq!(described.with_server(&source.docker, &described.image, opened(&copy)?, exporting).await?, 252, "keys of the namespace, less its sessions");
    let server = target.administrator().await?;
    assert_matches!(server.import_keys(&former.name, &mut exported.split_last_chunk::<3>().ok_or("nothing was exported")?.0).await, Err(ValkeyError::Transfer { .. }), "an export that ends early");
    assert_eq!(server.import_keys(&next.name, &mut exported.as_slice()).await?, 252, "keys that arrive");

    let contents = |held: BTreeMap<String, (Value, Value)>, tenant: &Tenant| held.into_iter().map(|(key, (_, content))| (key.replacen(&tenant.key(""), "", 1), content)).collect::<BTreeMap<_, _>>();
    assert_eq!(contents(target.dataset(&next.key("")).await?, &next), contents(sent, &former), "keys by the name the app gives them");
    let left = target.call::<i64>(("PTTL", next.key("cart\n7"))).await?;
    assert!((LIFETIME - 120_000..=LIFETIME).contains(&left), "{left} ms left of {LIFETIME}");
    assert_eq!(target.call::<i64>(("PTTL", next.key("total"))).await?, -1, "a key without an end");
    Ok(())
}
