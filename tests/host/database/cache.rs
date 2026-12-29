use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

use bollard::models::RestartPolicyNameEnum;
use itertools::{Itertools, izip};
use jiff::Timestamp;
use redis::aio::MultiplexedConnection;
use redis::{Cmd, ErrorKind, FromRedisValue, RedisError, RedisResult, ServerErrorKind, Value, cmd, pipe};
use rstest::rstest;
use secrecy::SecretString;
use tokio::fs::File;
use tokio::net::TcpStream;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::published;
use zirbana_docker::{ContainerSpec, DockerError, Project};
use zirbana_valkey::container::{Dataset, Engine, SNAPSHOT, ServerConfig, Storage};
use zirbana_valkey::{ADMINISTRATOR, Server, ValkeyError, copy_dataset, key_prefix};

use crate::support::endpoint::local_docker;
use crate::support::shared::{call, login};
use crate::support::{own_project, shared, unique};

// --- [VALUES] --------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_secs(60);

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SESSIONS]

async fn refusal(port: NonZero<u16>, user: &str, password: &SecretString) -> Option<ErrorKind> { login(port, user, password).await.err().map(|refused| refused.kind()) }

async fn answers<T: FromRedisValue>(session: &MultiplexedConnection, lines: impl IntoIterator<Item = impl AsRef<str>>) -> RedisResult<Vec<RedisResult<T>>> {
    let mut batch = pipe();
    batch.ignore_errors();
    lines.into_iter().for_each(|line| _ = batch.add_command(Cmd::new().arg(line.as_ref().split(' ').collect::<Vec<_>>()).take()));
    batch.query_async(&mut session.clone()).await
}

async fn counted(session: &MultiplexedConnection, work: impl Future<Output = Result<(), String>>) -> Result<u64, Box<dyn Error>> {
    let total = async || {
        let described = call::<String>(session, &["CLIENT", "INFO"]).await?;
        let count = described.split_whitespace().find_map(|field| field.strip_prefix("tot-cmds=")?.parse::<u64>().ok());
        count.ok_or_else(|| Box::<dyn Error>::from(format!("no count of commands in {described}")))
    };
    let before = total().await?;
    work.await?;
    Ok(total().await? - before)
}

// --- [USERS]

fn neighbors(purpose: &str) -> (String, [String; 2]) {
    let base = unique(purpose);
    let names = [format!(r"{base}[x]\*?"), format!(r"{base}[x]\*?:other")];
    (base, names)
}

async fn reconciled(administrator: &MultiplexedConnection, users: &[(&str, &[&SecretString])]) -> Result<(), String> {
    let wanted = users.iter().map(|&(user, passwords)| (user, user, passwords));
    Server::from(administrator.clone()).reconcile(wanted, []).await.map_err(|failures| format!("{failures:?}"))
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
    let (server, password) = (shared::cache(engine).await?, SecretString::from(unique("password")));
    let administrator = login(server.port, "default", &SecretString::from(shared::PASSWORD)).await?;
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
    let server = shared::cache(engine).await?;
    let administrator = login(server.port, "default", &SecretString::from(shared::PASSWORD)).await?;
    let (base, [user, other]) = neighbors("cleared");
    let [own, nested] = [&user, &other].map(|name| key_prefix(name));
    let seeded = cmd("EVAL").arg(("for at = 1, 2500 do redis.call('SET', ARGV[1] .. at, at) end return 'seeded'", 0, &own)).query_async::<String>(&mut administrator.clone()).await?;
    assert_eq!(seeded, "seeded");
    let beside = [own.trim_end_matches(':').to_owned(), format!("x{own}key"), format!("{nested}key"), format!("{nested}{own}key"), format!("{user}:key"), format!("{base}x*z:key")];
    call::<()>(&administrator, ("MSET", &beside.each_ref().map(|key| (key, "kept")))).await?;
    Server::from(administrator.clone()).clear(&user).await?;
    assert_eq!(dataset(&administrator, &base).await?.into_keys().collect::<BTreeSet<_>>(), BTreeSet::from(beside), "keys beside those of {user}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn clearing_a_namespace_preserves_a_login_of_the_same_name_serving_other_keys(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = shared::cache(engine).await?;
    let password = SecretString::from(unique("password"));
    let admin = Server::connect(server.port, (ADMINISTRATOR, &SecretString::from(shared::PASSWORD)), LIMIT).await?;
    let (retired, [former, next]) = neighbors("retired");
    let kept = unique("kept");
    let credentials = [&password];
    let users = [(&former, &retired), (&next, &retired), (&retired, &kept)];
    admin.reconcile(users.map(|(user, namespace)| (user.as_str(), namespace.as_str(), credentials.as_slice())), []).await.map_err(|errors| format!("{errors:?}"))?;
    let peer = login(server.port, &retired, &password).await?;
    let key = format!("{}counter", key_prefix(&kept));
    let initial = cmd("INCR").arg(&key).query_async::<u64>(&mut peer.clone()).await?;
    admin.clear(&retired).await?;
    let resumed = cmd("INCR").arg(&key).query_async::<u64>(&mut peer.clone()).await?;
    assert_eq!(resumed, initial + 1);
    assert_eq!([refusal(server.port, &former, &password).await, refusal(server.port, &next, &password).await], [Some(ErrorKind::AuthenticationFailed); 2]);
    Ok(())
}

// --- [PASSWORDS]

#[rstest]
#[tokio::test]
async fn a_dropped_password_ends_the_sessions_of_its_user_and_an_unchanged_user_costs_nothing(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let server = shared::cache(engine).await?;
    let administrator = login(server.port, "default", &SecretString::from(shared::PASSWORD)).await?;
    let [former, next] = ["former", "next"].map(|password| SecretString::from(unique(password)));
    let user = unique("rotated");
    let neighbor = format!("{user}_archive");
    let rotated = async |passwords: &[&SecretString]| reconciled(&administrator, &[(&user, passwords), (&neighbor, &[&former])]).await;
    rotated(&[&former]).await?;
    let (opened, beside) = (login(server.port, &user, &former).await?, login(server.port, &neighbor, &former).await?);
    let idle = counted(&administrator, reconciled(&administrator, &[])).await?;
    assert_eq!(counted(&administrator, rotated(&[&former])).await?, idle, "commands sent for users that stand as asked");
    assert!(counted(&administrator, rotated(&[&former, &next])).await? > idle, "an added password sends a command");
    assert_eq!(call::<String>(&opened, "PING").await?, "PONG", "a session outlives an added password");
    let renewed = login(server.port, &user, &next).await?;

    rotated(&[&next]).await?;
    assert_matches!(call::<String>(&opened, "PING").await, Err(ended) if ended.is_unrecoverable_error(), "a session opened by the dropped password");
    assert_matches!(call::<String>(&renewed, "PING").await, Err(ended) if ended.is_unrecoverable_error(), "every session of the user ends with it");
    let last = login(server.port, &user, &next).await?;
    assert_eq!(refusal(server.port, &user, &former).await, Some(ErrorKind::AuthenticationFailed), "the dropped password");

    rotated(&[]).await?;
    assert_matches!(call::<String>(&last, "PING").await, Err(ended) if ended.is_unrecoverable_error(), "a session of a removed user");
    assert_eq!((refusal(server.port, &user, &next).await, grants(&administrator, &user).await?), (Some(ErrorKind::AuthenticationFailed), None), "a removed user");
    assert_eq!(call::<String>(&beside, "PING").await?, "PONG", "the session of {neighbor}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_user_altered_by_hand_returns_to_its_scope(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let (server, password) = (shared::cache(engine).await?, SecretString::from(unique("password")));
    let administrator = login(server.port, "default", &SecretString::from(shared::PASSWORD)).await?;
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
    let (server, password) = (shared::cache(engine).await?, SecretString::from(unique("password")));
    let administrator = login(server.port, "default", &SecretString::from(shared::PASSWORD)).await?;
    let (invalid, user) = ("a name with spaces", unique("beside"));
    let passwords = [&password];
    let failures = Server::from(administrator).reconcile([invalid, user.as_str()].map(|name| (name, name, passwords.as_slice())), []).await.map_err(Vec::from);
    assert_matches!(
        failures.as_ref().map_err(Vec::as_slice),
        Err([ValkeyError::Command { user: refused, command: "ACL SETUSER", failure }]) if refused == invalid && failure.kind() == ErrorKind::Server(ServerErrorKind::ResponseError)
    );
    assert_eq!(refusal(server.port, &user, &password).await, None, "the user beside the refused one signs in");
    Ok(())
}

// --- [COPIES]

#[rstest]
#[tokio::test]
async fn a_durable_server_starts_from_a_copy_once_and_rotates_its_administrator(#[values(Engine::Valkey, Engine::Redis)] engine: Engine) -> Result<(), Box<dyn Error>> {
    let source = shared::cache(engine).await?;
    let [password, next] = [shared::PASSWORD.to_owned(), unique("next")].map(SecretString::from);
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
    let held = dataset(&administrator, &base).await?;

    let mut copy = Vec::new();
    let copied = copy_dataset(TcpStream::connect(("127.0.0.1", source.port.get())).await?, (ADMINISTRATOR, &password), &mut copy).await?;
    assert_eq!(copied, u64::try_from(copy.len())?, "bytes of the copy");

    let (docker, project) = (local_docker().await?, Project::new(NAMESPACE, unique("host-cache")));
    own_project(&docker, &project.name)?;
    let config = ServerConfig { engine, storage: Storage::Durable, max_memory: None, administrator: &password };
    let snapshot = || Upload { path: SNAPSHOT.to_owned(), bytes: copy.clone().into(), .. };
    let spec = ContainerSpec { uploads: vec![config.users(), snapshot()], ..config.container(&project, "restored", shared::cache_image(engine), None) };
    let id = Box::pin(docker.converge(&spec)).await.map_err(|failures| format!("{failures:?}"))?;
    let policy = docker.container(&id).await?.and_then(|server| server.host_config?.restart_policy?.name);
    assert_eq!(policy, Some(RestartPolicyNameEnum::UNLESS_STOPPED), "a server comes back with its engine");
    let port = async || published(docker.container(&id).await?.as_slice()).into_iter().next().ok_or_else(|| Box::<dyn Error>::from("Docker published no port of the restored server"));

    let restored = login(port().await?, "default", &password).await?;
    assert_eq!(dataset(&restored, &base).await?, held, "keys, contents and expirations of the copy");
    let (loaded, image) = (call::<u64>(&restored, "DBSIZE").await?, docker.container(&id).await?.and_then(|server| server.image).ok_or("the restored server names no image")?);
    let later = format!("{base}:later");
    call::<()>(&restored, ("SET", &later, "written")).await?;
    docker.upload(&id, &[snapshot()]).await?;
    docker.api().restart_container(&id, None).await?;
    Box::pin(docker.wait_ready(&spec, &id)).await.map_err(|failures| format!("{failures:?}"))?;
    let restarted = login(port().await?, "default", &password).await?;
    let mut kept = dataset(&restarted, &base).await?;
    assert_eq!((kept.remove(&later).is_some(), &kept), (true, &held), "a server with data ignores the copy");

    let opened = |content: &[u8]| {
        let mut file = tempfile::tempfile()?;
        file.write_all(content)?;
        Ok::<_, io::Error>(File::from_std(file))
    };
    let described = Dataset { engine, captured: Timestamp::now(), image: image.clone() };
    assert_eq!(described.rehearse(&docker, &NAMESPACE, &image, opened(&copy)?).await?, loaded, "keys an isolated server loads from the copy");
    let damaged = copy.split_last().map(|(last, whole)| [whole, &[!last]].concat()).ok_or("the copy is empty")?;
    assert_matches!(described.rehearse(&docker, &NAMESPACE, &image, opened(&damaged)?).await, Err(DockerError::Exited { .. }), "a copy whose checksum is wrong");
    engine.recover(&docker, &NAMESPACE, &id, opened(&copy)?).await?;
    let recovered = login(port().await?, "default", &password).await?;
    assert_eq!(dataset(&recovered, &base).await?, held, "the copy replaces what the server held");

    let binary = b"binary\xff".as_slice();
    let neighbor = "binary\u{fffd}".as_bytes();
    let mixed = b"mixed".as_slice();
    let pattern = |name| format!("{}*", key_prefix(name));
    let (retired, retained) = (pattern("retired"), pattern("retained"));
    for (name, keys, channels) in [(binary, &retired, &retired), (neighbor, &retained, &retained), (mixed, &retired, &retained)] {
        call::<()>(&recovered, ("ACL", "SETUSER", name, "reset", "resetchannels", format!("~{keys}"), format!("&{channels}"))).await?;
    }
    let server = Server::from(recovered.clone());
    let users = server.users().await?;
    server.reconcile([], ["retired"]).await.map_err(|errors| format!("{errors:?}"))?;
    assert_eq!(server.users().await?, &users - &BTreeSet::from([binary.to_vec()]), "only the byte-exact login owning both retired scopes leaves");
    reconciled(&recovered, &[("default", &[&password, &next])]).await?;
    reconciled(&recovered, &[("default", &[&next])]).await?;
    assert_matches!(Server::connect(port().await?, (ADMINISTRATOR, &password), LIMIT).await, Err(ValkeyError::Command { user, command: "AUTH", .. }) if user == ADMINISTRATOR, "the dropped password");
    let statistics = Server::connect(port().await?, (ADMINISTRATOR, &next), LIMIT).await?.statistics().await?;
    assert_eq!(statistics.databases.get(&0).and_then(|space| space.get("keys")), Some(&call::<u64>(&recovered, "DBSIZE").await?), "keys of the database, read under the next password");
    call::<()>(&recovered, &["ACL", "DRYRUN", "default", "flushall"]).await?;
    Ok(())
}
