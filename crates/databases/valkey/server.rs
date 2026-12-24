use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use nonempty_collections::NEVec;
use redis::acl::Rule;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Client, Cmd, ErrorKind, IntoConnectionInfo, RedisConnectionInfo, RedisError, RedisResult, ToRedisArgs, Value, cmd};
use secrecy::{ExposeSecret, SecretString};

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
pub struct Server(pub(crate) MultiplexedConnection);

type CommandEntry = (String, i64, Vec<String>, i64, i64, i64, Vec<String>, Value, Vec<Value>, Value);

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
        let commands = cmd("COMMAND").query_async::<Vec<CommandEntry>>(&mut self.0.clone()).await.map_err(refused("COMMAND"))?;
        let unscoped = unscoped(commands);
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
}

impl Server {
    pub async fn clear(&self, user: &str) -> Result<(), ValkeyError> {
        const PAGE: usize = 1_000;
        let mut cursor = 0;
        loop {
            let mut scan = cmd("SCAN");
            scan.arg(cursor).arg("MATCH").arg(key_pattern(user)).arg("COUNT").arg(PAGE);
            let (next, keys) = scan.query_async::<(u64, Vec<Vec<u8>>)>(&mut self.0.clone()).await.map_err(ValkeyError::command(user, "SCAN"))?;
            if !keys.is_empty() {
                Cmd::unlink(keys).query_async::<u64>(&mut self.0.clone()).await.map_err(ValkeyError::command(user, "UNLINK"))?;
            }
            cursor = next;
            if cursor == 0 {
                return Ok(());
            }
        }
    }
}

fn key_pattern(user: &str) -> String {
    let escaped = user.chars().flat_map(|letter| iter::chain(matches!(letter, '\\' | '*' | '?' | '[' | ']').then_some('\\'), [letter]));
    escaped.chain([':', '*']).collect()
}

fn unscoped(commands: Vec<CommandEntry>) -> Vec<String> {
    let is_unscoped = |(name, _, flags, first_key, _, _, categories, _, keys, _): CommandEntry| {
        let reaches_data = flags.iter().any(|flag| matches!(flag.as_str(), "readonly" | "write"));
        (reaches_data && first_key == 0 && keys.is_empty() && !categories.iter().any(|category| category == "@dangerous")).then(|| name.to_lowercase())
    };
    let mut names = commands.into_iter().filter_map(is_unscoped).collect::<Vec<_>>();
    names.sort_unstable();
    names
}

fn changes(user: &str, passwords: &[&SecretString], held: Option<&[u8]>, unscoped: &[String]) -> Vec<(&'static str, Cmd)> {
    let words = || held.into_iter().flat_map(|words| words.split(|&byte| byte == b' '));
    if passwords.is_empty() {
        return held.map(|_| ("ACL DELUSER", Cmd::acl_deluser(&[user]))).into_iter().collect();
    }
    let grants = if user == ADMINISTRATOR { vec![Rule::Pattern("*".to_owned()), Rule::Channel("*".to_owned()), Rule::AddCategory("all".to_owned())] } else { scoped(user, unscoped) };
    let secrets = passwords.iter().map(|password| Rule::AddHashedPass(password_hash(password)));
    let rules = iter::chain([Rule::On], secrets).chain(grants).collect::<Vec<_>>();
    let wanted = rules.iter().flat_map(ToRedisArgs::to_redis_args).collect::<Vec<_>>();
    let is_revoked = words().any(|word| (word.starts_with(b"#") || word == b"nopass") && !wanted.iter().any(|kept| kept == word));
    let is_current = words().enumerate().filter_map(|(index, word)| (index != 1 || word != b"sanitize-payload").then_some(word)).eq(&wanted);
    let set = (!is_current).then(|| ("ACL SETUSER", Cmd::acl_setuser_rules(user, &iter::chain([Rule::Reset], rules).collect::<Vec<_>>())));
    let ended = is_revoked.then(|| ("CLIENT KILL", cmd("CLIENT").arg(("KILL", "USER", user, "SKIPME", "yes")).clone()));
    set.into_iter().chain(ended).collect()
}

fn scoped(user: &str, unscoped: &[String]) -> Vec<Rule> {
    let pattern = key_pattern(user);
    let scope = [Rule::Pattern(pattern.clone()), Rule::ResetChannels, Rule::Channel(pattern), Rule::RemoveCategory("all".to_owned())];
    let granted = ["read", "write", "hash", "connection", "transaction", "scripting", "pubsub"].map(|category| Rule::AddCategory(category.to_owned()));
    let global =
        unscoped.iter().map(String::as_str).filter(|command| *command != "function").chain(["pubsub", "client|tracking", "function", "script"]).map(|command| Rule::RemoveCommand(command.to_owned()));
    let harmless = ["script|load", "script|exists", "info", "time"].map(|command| Rule::AddCommand(command.to_owned()));
    scope.into_iter().chain(granted).chain([Rule::RemoveCategory("dangerous".to_owned())]).chain(global).chain(harmless).collect()
}

pub(crate) fn password_hash(password: &SecretString) -> String { hex::encode(hmac_sha256::Hash::hash(password.expose_secret().as_bytes())) }
