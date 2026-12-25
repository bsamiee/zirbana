use core::future::ready;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::TryStreamExt;
use futures::stream::TryChunksError;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use redis::acl::Rule;
use redis::aio::MultiplexedConnection;
use redis::{AsyncCommands, AsyncConnectionConfig, Client, Cmd, ErrorKind, IntoConnectionInfo, RedisConnectionInfo, RedisError, RedisResult, ScanOptions, ToRedisArgs, Value, cmd};
use secrecy::{ExposeSecret, SecretString};

use crate::statistics::ServerSample;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ADMINISTRATOR: &str = "default";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ValkeyError {
    #[error("connection to port {port} failed")]
    Connection { port: NonZero<u16>, source: RedisError },
    #[error("`{command}` of user `{user}` failed")]
    Command { user: String, command: &'static str, source: RedisError },
    #[error("could not copy the server's dataset")]
    Snapshot { source: io::Error },
}

impl ValkeyError {
    pub(crate) fn command(user: &str, command: &'static str) -> impl FnOnce(RedisError) -> Self { move |source| Self::Command { user: user.to_owned(), command, source } }
}

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    pub async fn connect(port: NonZero<u16>, password: &SecretString, timeout: Duration) -> Result<Self, ValkeyError> {
        let opened = async {
            let address = (Ipv4Addr::LOCALHOST.to_string(), port.get()).into_connection_info()?;
            let settings = RedisConnectionInfo::default().set_username(ADMINISTRATOR).set_password(password.expose_secret());
            let client = Client::open(address.set_redis_settings(settings))?;
            client.get_multiplexed_async_connection_with_config(&AsyncConnectionConfig::new().set_connection_timeout(Some(timeout)).set_response_timeout(Some(timeout))).await
        };
        opened.await.map(Self).map_err(|source| match source.kind() {
            ErrorKind::AuthenticationFailed => ValkeyError::command(ADMINISTRATOR, "AUTH")(source),
            _ => ValkeyError::Connection { port, source },
        })
    }

    pub async fn reconcile(&self, users: &BTreeMap<&str, Vec<&SecretString>>) -> Result<(), NEVec<ValkeyError>> {
        let refused = |command| move |source| NEVec::new(ValkeyError::command(ADMINISTRATOR, command)(source));
        let listed = Cmd::acl_list().query_async::<Vec<Vec<u8>>>(&mut self.0.clone()).await.map_err(refused("ACL LIST"))?;
        let unscoped = unscoped(cmd("COMMAND").query_async(&mut self.0.clone()).await.map_err(refused("COMMAND"))?);
        let entry = |user: &str| listed.iter().find_map(|line| line.strip_prefix(b"user ")?.strip_prefix(user.as_bytes())?.strip_prefix(b" "));
        let changes = users.iter().flat_map(|(&user, passwords)| changes(user, passwords, entry(user), &unscoped).into_iter().map(move |change| (user, change))).collect::<Vec<_>>();
        let mut batch = redis::pipe();
        batch.atomic().ignore_errors();
        changes.iter().for_each(|(_, (_, command))| _ = batch.add_command(command.clone()));
        let replies = batch.acl_save().query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(refused("EXEC"))?;
        let sent = changes.iter().map(|(user, (name, _))| (*user, *name)).chain([(ADMINISTRATOR, "ACL SAVE")]);
        let failures = iter::zip(sent, replies).filter_map(|((user, command), reply)| reply.err().map(ValkeyError::command(user, command)));
        NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)
    }

    pub async fn statistics(&self) -> Result<ServerSample, ValkeyError> {
        let info = cmd("INFO").arg("ALL").query_async::<String>(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, "INFO"))?;
        Ok(ServerSample::from_info(&info, Timestamp::now()))
    }

    pub async fn other_data(&self, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, ValkeyError> {
        const NAMED: usize = 8;
        let users = Cmd::acl_users().query_async::<Vec<String>>(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, "ACL USERS"))?;
        let keyspaces = cmd("INFO").arg("keyspace").query_async::<String>(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, "INFO"))?;
        let keyspaces = keyspaces.lines().filter_map(|line| line.split_once(':')).map(|(name, _)| name.to_owned()).filter(|name| name.starts_with("db") && name != "db0");
        let mut scanning = self.0.clone();
        let scanned = scanning.scan_options::<Vec<u8>>(ScanOptions::default().with_count(1_000)).await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))?;
        let mut others = users.into_iter().filter(|user| user != ADMINISTRATOR && !known.contains(user.as_str())).chain(keyspaces).collect::<BTreeSet<_>>();
        let mut unnamed = pin!(scanned.map_ok(|key| String::from_utf8_lossy(&key).split(':').next().unwrap_or_default().to_owned()).try_filter(|prefix| ready(!known.contains(prefix.as_str()))));
        while others.len() < NAMED
            && let Some(prefix) = unnamed.try_next().await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))?
        {
            others.insert(prefix);
        }
        Ok(others)
    }

    pub async fn clear(&self, user: &str) -> Result<(), ValkeyError> {
        const BATCH: usize = 1_000;
        let mut scanning = self.0.clone();
        let matching = ScanOptions::default().with_pattern(key_pattern(user)).with_count(BATCH);
        let keys = scanning.scan_options::<Vec<u8>>(matching).await.map_err(ValkeyError::command(user, "SCAN"))?;
        let batches = keys.try_chunks(BATCH).map_err(|TryChunksError(_, source)| ValkeyError::command(user, "SCAN")(source));
        batches.try_for_each(async |held| Cmd::unlink(held).query_async::<()>(&mut self.0.clone()).await.map_err(ValkeyError::command(user, "UNLINK"))).await
    }
}

fn unscoped(commands: Vec<(String, i64, Vec<String>, i64, i64, i64, Vec<String>, Value, Vec<Value>, Value)>) -> BTreeSet<String> {
    let reaching = commands.into_iter().filter(|(_, _, flags, first_key, _, _, categories, _, keys, _)| {
        let reaches_data = flags.iter().any(|flag| matches!(flag.as_str(), "readonly" | "write"));
        reaches_data && *first_key == 0 && keys.is_empty() && !categories.iter().any(|category| category == "@dangerous")
    });
    reaching.map(|(name, ..)| name.to_lowercase()).collect()
}

fn changes(user: &str, passwords: &[&SecretString], held: Option<&[u8]>, unscoped: &BTreeSet<String>) -> Vec<(&'static str, Cmd)> {
    match (passwords, held) {
        ([], held) => held.map(|_| ("ACL DELUSER", Cmd::acl_deluser(&[user]))).into_iter().collect(),
        (passwords, held) => {
            let grants = if user == ADMINISTRATOR { vec![Rule::Pattern("*".to_owned()), Rule::Channel("*".to_owned()), Rule::AddCategory("all".to_owned())] } else { scoped(user, unscoped) };
            let secrets = passwords.iter().map(|password| Rule::AddHashedPass(password_hash(password)));
            let rules = iter::chain([Rule::On], secrets).chain(grants).collect::<Vec<_>>();
            let wanted = rules.iter().flat_map(ToRedisArgs::to_redis_args).collect::<Vec<_>>();
            let words = held.into_iter().flat_map(|words| words.split(|&byte| byte == b' ')).enumerate();
            let stated = words.filter_map(|(index, word)| (index != 1 || word != b"sanitize-payload").then_some(word)).collect::<Vec<_>>();
            let set = (stated != wanted).then(|| ("ACL SETUSER", Cmd::acl_setuser_rules(user, &iter::chain([Rule::Reset], rules).collect::<Vec<_>>())));
            let is_revoked = stated.iter().any(|word| (word.starts_with(b"#") || word == b"nopass") && !wanted.iter().any(|kept| kept == word));
            let ended = is_revoked.then(|| ("CLIENT KILL", cmd("CLIENT").arg(("KILL", "USER", user, "SKIPME", "yes")).clone()));
            set.into_iter().chain(ended).collect()
        }
    }
}

fn key_pattern(user: &str) -> String {
    let escaped = user.chars().flat_map(|letter| iter::chain(matches!(letter, '\\' | '*' | '?' | '[' | ']').then_some('\\'), [letter]));
    escaped.chain([':', '*']).collect()
}

fn scoped(user: &str, unscoped: &BTreeSet<String>) -> Vec<Rule> {
    let pattern = key_pattern(user);
    let scope = [Rule::Pattern(pattern.clone()), Rule::ResetChannels, Rule::Channel(pattern), Rule::RemoveCategory("all".to_owned())];
    let granted = ["read", "write", "hash", "connection", "transaction", "scripting", "pubsub"].map(|category| Rule::AddCategory(category.to_owned()));
    let global =
        unscoped.iter().map(String::as_str).filter(|command| *command != "function").chain(["pubsub", "client|tracking", "function", "script"]).map(|command| Rule::RemoveCommand(command.to_owned()));
    let harmless = ["script|load", "script|exists", "info", "time"].map(|command| Rule::AddCommand(command.to_owned()));
    scope.into_iter().chain(granted).chain([Rule::RemoveCategory("dangerous".to_owned())]).chain(global).chain(harmless).collect()
}

pub(crate) fn password_hash(password: &SecretString) -> String { hex::encode(hmac_sha256::Hash::hash(password.expose_secret().as_bytes())) }
