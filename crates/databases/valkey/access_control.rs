use core::iter;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use redis::acl::Rule;
use redis::{Cmd, RedisResult, ToRedisArgs, Value};
use secrecy::{ExposeSecret, SecretString};

use crate::connection::{ADMINISTRATOR, Server, ValkeyError};

// --- [TYPES] ---------------------------------------------------------------------------

type CommandEntry = (String, i64, Vec<String>, i64, i64, i64, Vec<String>, Value, Vec<Value>, Value);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server {
    pub async fn reconcile(&self, users: &BTreeMap<&str, Vec<&SecretString>>) -> Result<(), NEVec<ValkeyError>> {
        let refused = |command| move |source| NEVec::new(ValkeyError::command(ADMINISTRATOR, command)(source));
        let listed = Cmd::acl_list().query_async::<Vec<Vec<u8>>>(&mut self.0.clone()).await.map_err(refused("ACL LIST"))?;
        let commands = redis::cmd("COMMAND").query_async::<Vec<CommandEntry>>(&mut self.0.clone()).await.map_err(refused("COMMAND"))?;
        let unscoped = unscoped(commands);
        let entry = |user: &str| listed.iter().find_map(|line| line.strip_prefix(b"user ")?.strip_prefix(user.as_bytes())?.strip_prefix(b" "));
        let changes = users.iter().filter_map(|(&user, passwords)| Some((user, change(user, passwords, entry(user), &unscoped)?))).collect::<Vec<_>>();
        let mut batch = redis::pipe();
        batch.atomic().ignore_errors();
        changes.iter().for_each(|(_, (_, command))| _ = batch.add_command(command.clone()));
        let replies = batch.acl_save().query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(refused("EXEC"))?;
        let sent = changes.iter().map(|(user, (name, _))| (*user, *name)).chain([(ADMINISTRATOR, "ACL SAVE")]);
        let failures = iter::zip(sent, replies).filter_map(|((user, command), reply)| reply.err().map(ValkeyError::command(user, command)));
        NEVec::try_from_vec(failures.collect()).map_or(Ok(()), Err)
    }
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

fn change(user: &str, passwords: &[&SecretString], held: Option<&[u8]>, unscoped: &[String]) -> Option<(&'static str, Cmd)> {
    if passwords.is_empty() {
        return held.map(|_| ("ACL DELUSER", Cmd::acl_deluser(&[user])));
    }
    let grants = if user == ADMINISTRATOR { vec![Rule::Pattern("*".to_owned()), Rule::Channel("*".to_owned()), Rule::AddCategory("all".to_owned())] } else { scoped(user, unscoped) };
    let secrets = passwords.iter().map(|password| Rule::AddHashedPass(password_hash(password)));
    let rules = iter::chain([Rule::On], secrets).chain(grants).collect::<Vec<_>>();
    let words = held.into_iter().flat_map(|words| words.split(|&byte| byte == b' ').enumerate());
    let words = words.filter_map(|(index, word)| (index != 1 || word != b"sanitize-payload").then_some(word));
    words.ne(rules.iter().flat_map(ToRedisArgs::to_redis_args)).then(|| ("ACL SETUSER", Cmd::acl_setuser_rules(user, &iter::chain([Rule::Reset], rules).collect::<Vec<_>>())))
}

fn scoped(user: &str, unscoped: &[String]) -> Vec<Rule> {
    let escaped = user.chars().flat_map(|letter| iter::chain(matches!(letter, '\\' | '*' | '?' | '[' | ']').then_some('\\'), [letter]));
    let pattern = escaped.chain([':', '*']).collect::<String>();
    let scope = [Rule::Pattern(pattern.clone()), Rule::ResetChannels, Rule::Channel(pattern), Rule::RemoveCategory("all".to_owned())];
    let granted = ["read", "write", "hash", "connection", "transaction", "scripting", "pubsub"].map(|category| Rule::AddCategory(category.to_owned()));
    let global =
        unscoped.iter().map(String::as_str).filter(|command| *command != "function").chain(["pubsub", "client|tracking", "function", "script"]).map(|command| Rule::RemoveCommand(command.to_owned()));
    let harmless = ["script|load", "script|exists", "info", "time"].map(|command| Rule::AddCommand(command.to_owned()));
    scope.into_iter().chain(granted).chain([Rule::RemoveCategory("dangerous".to_owned())]).chain(global).chain(harmless).collect()
}

pub(crate) fn password_hash(password: &SecretString) -> String { hex::encode(hmac_sha256::Hash::hash(password.expose_secret().as_bytes())) }
