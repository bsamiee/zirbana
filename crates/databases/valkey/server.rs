use core::{future::ready, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures::future::join4;
use futures::stream::{self, StreamExt, TryChunksError, TryStreamExt};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use redis::aio::MultiplexedConnection;
use redis::{AsyncCommands, AsyncConnectionConfig, Cmd, ErrorKind, FromRedisValue, RedisResult, ScanOptions, Value, cmd, pipe};
use secrecy::SecretString;

use crate::acl::{CommandOverrides, pattern};
use crate::{Changes, Endpoint, ServerSample, ValkeyError, key_prefix};

// --- [MODULES] -------------------------------------------------------------------------

mod keys;

// --- [VALUES] --------------------------------------------------------------------------

const SCAN_COUNT: usize = 1_000;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::From)]
pub struct Server(MultiplexedConnection);

impl Server {
    // --- [CONNECTIONS]

    pub async fn connect(endpoint: &Endpoint, login: (&str, &SecretString), timeout: Duration) -> Result<Self, ValkeyError> {
        let settings = AsyncConnectionConfig::new().set_connection_timeout(Some(timeout)).set_response_timeout(Some(timeout));
        let opened = async { endpoint.client(login)?.get_multiplexed_async_connection_with_config(&settings).await };
        opened.await.map(Self).map_err(|source| match source.kind() {
            ErrorKind::AuthenticationFailed => ValkeyError::Login { user: login.0.to_owned(), source },
            _ => ValkeyError::Connection { host: endpoint.host.clone(), port: endpoint.port, source },
        })
    }

    async fn request<T: FromRedisValue>(&self, name: &'static str, request: &Cmd) -> Result<T, ValkeyError> { request.query_async(&mut self.0.clone()).await.map_err(ValkeyError::command(name)) }

    pub async fn statistics(&self) -> Result<ServerSample, ValkeyError> {
        let info = self.request::<String>("INFO ALL", cmd("INFO").arg("ALL")).await?;
        Ok(ServerSample::from_info(&info, Timestamp::now()))
    }

    // --- [USERS]

    pub async fn users(&self) -> Result<BTreeSet<Vec<u8>>, ValkeyError> { self.request("ACL USERS", &Cmd::acl_users()).await }

    pub async fn reconcile(&self, changes: &Changes<'_>) -> Result<(), NEVec<ValkeyError>> {
        let refusals = match (changes.grants.as_slice(), changes.revoked_users.as_slice(), changes.retired_namespaces.as_slice()) {
            ([], [], []) => Vec::new(),
            _ => self.change_users(changes).await.map_err(NEVec::new)?,
        };
        let is_applied = !refusals.iter().any(|refusal| matches!(refusal, ValkeyError::Command { user: Some(_), .. }));
        let erasing = stream::iter(changes.erased_namespaces.iter().filter(|_| is_applied)).then(async |namespace| {
            let erased = self.erase(namespace).await;
            erased.err().map(|source| ValkeyError::Erasure { namespace: (*namespace).to_owned(), source })
        });
        let unerased = erasing.collect::<Vec<_>>().await;
        NEVec::try_from_vec(refusals.into_iter().chain(unerased.into_iter().flatten()).collect()).map_or(Ok(()), Err)
    }

    async fn change_users(&self, changes: &Changes<'_>) -> Result<Vec<ValkeyError>, ValkeyError> {
        let (overrides, entries, settings, modules) = join4(
            self.request::<CommandOverrides>("COMMAND", &cmd("COMMAND")),
            self.request::<Vec<Vec<u8>>>("ACL LIST", &Cmd::acl_list()),
            self.request::<BTreeMap<String, String>>("CONFIG GET", cmd("CONFIG").arg(("GET", "aclfile"))),
            self.request::<Vec<BTreeMap<String, Value>>>("MODULE LIST", cmd("MODULE").arg("LIST")),
        )
        .await;
        let (overrides, entries) = (overrides?, entries?);
        let is_from_file = |module: &BTreeMap<String, Value>| {
            let path = module.get("path").filter(|path| !matches!(path, Value::BulkString(path) if path.is_empty()));
            path.is_some() && path != module.get("name")
        };
        let has_acl_file = !settings.is_ok_and(|settings| settings.get("aclfile").is_some_and(String::is_empty));
        let is_rewritable = modules.is_ok_and(|modules| !modules.iter().any(is_from_file));
        let saving = match (has_acl_file, is_rewritable) {
            (true, _) => Some((("ACL SAVE", None), Cmd::acl_save())),
            (false, true) => Some((("CONFIG REWRITE", None), cmd("CONFIG").arg("REWRITE").take())),
            (false, false) => None,
        };
        let unsaved = saving.is_none().then_some(ValkeyError::Unsaved);
        let (subjects, requests): (Vec<_>, Vec<_>) = changes.requests(&overrides, &entries).chain(saving).unzip();
        let mut batch = pipe();
        requests.into_iter().for_each(|request| _ = batch.add_command(request));
        batch.atomic().ignore_errors();
        let replies = batch.query_async::<Vec<RedisResult<Value>>>(&mut self.0.clone()).await.map_err(ValkeyError::command("EXEC"))?;
        let refusals = iter::zip(subjects, replies).filter_map(|((command, user), reply)| {
            let user = user.map(|user| str::from_utf8(user).map_or_else(|_| user.escape_ascii().to_string(), str::to_owned));
            Some(ValkeyError::Command { command, user, source: reply.err()? })
        });
        Ok(refusals.chain(unsaved).collect())
    }

    // --- [KEYS]

    pub async fn other_prefixes(&self, namespaces: &BTreeSet<&str>, limit: usize) -> Result<BTreeSet<String>, ValkeyError> {
        let mut prefixes = namespaces.iter().map(|namespace| key_prefix(namespace).into_bytes()).collect::<HashSet<_>>();
        let mut scanning = self.0.clone();
        let keys = scanning.scan_options::<Vec<u8>>(ScanOptions::default().with_count(SCAN_COUNT)).await.map_err(ValkeyError::command("SCAN"))?;
        let others = keys.try_filter_map(|key| {
            let prefix = key.split_inclusive(|&byte| byte == b':').next().unwrap_or_default();
            ready(Ok(prefixes.insert(prefix.to_vec()).then(|| String::from_utf8_lossy(prefix).into_owned())))
        });
        others.take(limit).try_collect().await.map_err(ValkeyError::command("SCAN"))
    }

    async fn erase(&self, namespace: &str) -> RedisResult<()> {
        let mut scanning = self.0.clone();
        let matching = ScanOptions::default().with_pattern(pattern(namespace)).with_count(SCAN_COUNT);
        let batches = scanning.scan_options::<Vec<u8>>(matching).await?.try_chunks(SCAN_COUNT).map_err(|TryChunksError(_, source)| source);
        batches.try_for_each(async |batch| Cmd::unlink(batch).query_async(&mut self.0.clone()).await).await
    }
}
