use core::future::ready;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::join_all;
use futures::stream::TryChunksError;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use redis::acl::{AclInfo, Rule};
use redis::aio::MultiplexedConnection;
use redis::{AsyncCommands, AsyncConnectionConfig, Client, Cmd, ErrorKind, FromRedisValue, IntoConnectionInfo, ParsingError, RedisConnectionInfo, RedisError, RedisResult, ScanOptions, Value, cmd};
use secrecy::{ExposeSecret, SecretString};

use crate::statistics::ServerSample;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ADMINISTRATOR: &str = "default";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ValkeyError {
    #[error("connection to port {port} failed: {failure}")]
    Connection { port: NonZero<u16>, failure: RedisError },
    #[error("`{command}` of user `{user}` failed: {failure}")]
    Command { user: String, command: &'static str, failure: RedisError },
    #[error("could not copy the server's dataset")]
    Snapshot { source: io::Error },
}

impl ValkeyError {
    pub(crate) fn command(user: &str, command: &'static str) -> impl FnOnce(RedisError) -> Self { move |failure| Self::Command { user: user.to_owned(), command, failure } }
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
        opened.await.map(Self).map_err(|failure| match failure.kind() {
            ErrorKind::AuthenticationFailed => ValkeyError::command(ADMINISTRATOR, "AUTH")(failure),
            _ => ValkeyError::Connection { port, failure },
        })
    }

    pub async fn reconcile(&self, users: &BTreeMap<&str, Vec<&SecretString>>) -> Result<(), NEVec<ValkeyError>> {
        let refused = |command| move |source| NEVec::new(ValkeyError::command(ADMINISTRATOR, command)(source));
        let listed = cmd("COMMAND").query_async::<Vec<Value>>(&mut self.0.clone()).await;
        let unscoped = listed.and_then(|commands| Ok(commands.iter().map(unscoped).collect::<Result<Vec<_>, _>>()?.concat())).map_err(refused("COMMAND"))?;
        let changes = join_all(users.iter().map(async |(&user, passwords)| match passwords.as_slice() {
            [] => Ok::<_, ValkeyError>(vec![((user, "ACL DELUSER"), Cmd::acl_deluser(&[user]))]),
            passwords => {
                let held = Cmd::acl_getuser(user).query_async::<Option<AclInfo>>(&mut self.0.clone()).await.map_err(ValkeyError::command(user, "ACL GETUSER"))?.unwrap_or_default();
                let hashes = passwords.iter().map(|password| Rule::AddHashedPass(password_hash(password))).collect::<Vec<_>>();
                let is_revoked = held.flags.contains(&Rule::NoPass) || held.passwords.iter().any(|password| !hashes.contains(password));
                let rules = iter::chain([Rule::Reset, Rule::On], hashes).chain(grants(user, &unscoped)).collect::<Vec<_>>();
                let ended = is_revoked.then(|| ((user, "CLIENT KILL"), cmd("CLIENT").arg(("KILL", "USER", user, "SKIPME", "yes")).take()));
                Ok(iter::chain([((user, "ACL SETUSER"), Cmd::acl_setuser_rules(user, &rules))], ended).collect())
            }
        }));
        let (sent, commands): (Vec<_>, Vec<_>) = changes.await.into_iter().collect::<Result<Vec<_>, _>>().map_err(NEVec::new)?.into_iter().flatten().unzip();
        let mut batch = redis::pipe();
        batch.atomic().ignore_errors();
        commands.into_iter().for_each(|command| _ = batch.add_command(command));
        let replies = batch.acl_save().query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(refused("EXEC"))?;
        let failures = iter::zip(sent.into_iter().chain([(ADMINISTRATOR, "ACL SAVE")]), replies).filter_map(|((user, command), reply)| reply.err().map(ValkeyError::command(user, command)));
        NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)
    }

    pub async fn statistics(&self) -> Result<ServerSample, ValkeyError> {
        let info = cmd("INFO").arg("ALL").query_async::<String>(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, "INFO"))?;
        Ok(ServerSample::from_info(&info, Timestamp::now()))
    }

    pub async fn other_data(&self, known: &BTreeSet<&str>) -> Result<BTreeSet<String>, ValkeyError> {
        const NAMED: usize = 8;
        let users = Cmd::acl_users().query_async::<Vec<String>>(&mut self.0.clone()).await.map_err(ValkeyError::command(ADMINISTRATOR, "ACL USERS"))?;
        let databases = self.statistics().await?.databases.into_keys().filter(|&id| id != 0).map(|id| format!("db{id}"));
        let mut others = users.into_iter().filter(|user| user != ADMINISTRATOR && !known.contains(user.as_str())).chain(databases).collect::<BTreeSet<_>>();
        let is_known = |key: &[u8]| known.iter().any(|user| key.strip_prefix(user.as_bytes()).is_some_and(|rest| rest.starts_with(b":")));
        let mut scanning = self.0.clone();
        let scanned = scanning.scan_options::<Vec<u8>>(ScanOptions::default().with_count(1_000)).await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))?;
        let names = scanned.try_filter(|key| ready(!is_known(key))).map_ok(|key| String::from_utf8_lossy(&key).split(':').next().unwrap_or_default().to_owned());
        let added = names.try_filter(|name| ready(others.insert(name.clone()))).take(NAMED);
        added.try_for_each(|_| ready(Ok(()))).await.map_err(ValkeyError::command(ADMINISTRATOR, "SCAN"))?;
        Ok(others)
    }

    pub async fn clear(&self, user: &str) -> Result<(), ValkeyError> {
        const BATCH: usize = 1_000;
        self.reconcile(&BTreeMap::from([(user, Vec::new())])).await.map_err(|failures| failures.into_nonempty_iter().next().0)?;
        let mut scanning = self.0.clone();
        let matching = ScanOptions::default().with_pattern(key_pattern(user)).with_count(BATCH);
        let keys = scanning.scan_options::<Vec<u8>>(matching).await.map_err(ValkeyError::command(user, "SCAN"))?;
        let batches = keys.try_chunks(BATCH).map_err(|TryChunksError(_, source)| ValkeyError::command(user, "SCAN")(source));
        batches.try_for_each(async |held| Cmd::unlink(held).query_async::<()>(&mut self.0.clone()).await.map_err(ValkeyError::command(user, "UNLINK"))).await
    }
}

fn unscoped(command: &Value) -> Result<Vec<String>, ParsingError> {
    match command.as_sequence() {
        Some([name, _, flags, _, _, _, categories, _, keys, subcommands, ..]) => {
            let (flags, categories) = (Vec::<String>::from_redis_value_ref(flags)?, Vec::<String>::from_redis_value_ref(categories)?);
            let reaches_data = categories.iter().any(|category| matches!(category.as_str(), "@read" | "@write"));
            let keys = Vec::<BTreeMap<String, Value>>::from_redis_value_ref(keys)?;
            let is_key = |place: &BTreeMap<String, Value>| place.get("flags").and_then(Value::as_sequence).is_none_or(|marks| !marks.contains(&Value::SimpleString("not_key".to_owned())));
            let names_keys = keys.iter().any(is_key) || flags.iter().any(|flag| flag == "movablekeys");
            let own = (reaches_data && !names_keys).then(|| String::from_redis_value_ref(name)).transpose()?;
            let nested = subcommands.as_sequence().unwrap_or_default().iter().map(unscoped).collect::<Result<Vec<_>, _>>()?;
            Ok(own.into_iter().chain(nested.into_iter().flatten()).collect())
        }
        _ => Err(format!("{command:?} describes no command").into()),
    }
}

fn key_pattern(user: &str) -> String {
    let escaped = user.chars().flat_map(|letter| iter::chain(matches!(letter, '\\' | '*' | '?' | '[' | ']').then_some('\\'), [letter]));
    escaped.chain([':', '*']).collect()
}

fn grants(user: &str, unscoped: &[String]) -> Vec<Rule> {
    match user {
        ADMINISTRATOR => vec![Rule::AllKeys, Rule::Channel("*".to_owned()), Rule::AllCommands],
        _ => {
            let pattern = key_pattern(user);
            let scope = [Rule::Pattern(pattern.clone()), Rule::ResetChannels, Rule::Channel(pattern)];
            let granted = ["read", "write", "hash", "connection", "transaction", "scripting", "pubsub"].map(|category| Rule::AddCategory(category.to_owned()));
            let global = unscoped.iter().map(String::as_str).chain(["pubsub", "client|tracking", "function", "script"]).map(|command| Rule::RemoveCommand(command.to_owned()));
            let harmless = ["script|load", "script|exists", "info", "time"].map(|command| Rule::AddCommand(command.to_owned()));
            scope.into_iter().chain(granted).chain([Rule::RemoveCategory("dangerous".to_owned())]).chain(global).chain(harmless).collect()
        }
    }
}

pub(crate) fn password_hash(password: &SecretString) -> String { hex::encode(hmac_sha256::Hash::hash(password.expose_secret().as_bytes())) }
