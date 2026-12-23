use core::num::NonZero;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use super::{Access, Servers, refused};
use crate::servers::{Endpoint, Role};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct PoolSpec<'input> {
    pub database: &'input str,
    pub user: &'input str,
    pub size: NonZero<u32>,
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    pub endpoint: Endpoint,
    pub database: String,
}

impl Servers {
    pub async fn apply_pool(&self, server: &str, request: Uuid, spec: &PoolSpec<'_>) -> Result<Pool, ProviderError> {
        let client = &self.client;
        let cluster = self.owned(server, request).await?.ok_or_else(|| refused(server, "the recorded cluster is absent"))?;
        cluster.has_pools().ok_or_else(|| refused(server, "connection pools require a PostgreSQL cluster"))?;
        let name = pool_name(request, spec.database, spec.user);
        let settings = Settings { mode: "transaction", db: spec.database, user: spec.user, size: spec.size };
        let fulfils = |pool: &NativePool| pool.name == name && pool.mode == settings.mode && pool.db == spec.database && pool.user.as_deref() == Some(spec.user);
        let pool = match client.find::<Answer>(["databases", server, "pools", &name]).await? {
            Some(Answer { pool }) if fulfils(&pool) => {
                if pool.size != spec.size {
                    client.submit(Method::PUT, ["databases", server, "pools", &name], Some(&settings)).await?;
                }
                pool
            }
            Some(_) => return Err(refused(server, "the pool points to another database, role, or mode")),
            None => {
                let Answer { pool } = client.write::<Answer>(Method::POST, ["databases", server, "pools"], &Create { name: &name, settings }).await?;
                (fulfils(&pool) && pool.size == spec.size).then_some(pool).ok_or_else(|| refused(server, "the provider returned a different pool").unconfirmed())?
            }
        };
        let access = if spec.private { pool.private_connection } else { pool.connection };
        access
            .and_then(|access| Some((access.endpoint(Role::Primary, spec.private)?, access.database)))
            .map(|(endpoint, database)| Pool { endpoint, database: database.filter(|database| !database.is_empty()).unwrap_or(pool.name) })
            .ok_or_else(|| refused(server, "the pool has no connection on the selected network"))
    }

    pub async fn remove_pool(&self, server: &str, request: Uuid, database: &str, user: &str) -> Result<(), ProviderError> {
        match self.owned(server, request).await? {
            None => Ok(()),
            Some(_) => self.client.delete(["databases", server, "pools", &pool_name(request, database, user)]).await,
        }
    }
}

fn pool_name(request: Uuid, database: &str, user: &str) -> String { format!("pool-{}", Uuid::new_v5(&request, format!("{database}\0{user}").as_bytes()).simple()) }

#[derive(Deserialize)]
struct Answer {
    pool: NativePool,
}

#[derive(Deserialize)]
struct NativePool {
    name: String,
    mode: String,
    db: String,
    user: Option<String>,
    size: NonZero<u32>,
    connection: Option<Access>,
    private_connection: Option<Access>,
}

#[derive(Clone, Copy, Serialize)]
struct Settings<'input> {
    mode: &'static str,
    db: &'input str,
    user: &'input str,
    size: NonZero<u32>,
}

#[derive(Serialize)]
struct Create<'input> {
    name: &'input str,
    #[serde(flatten)]
    settings: Settings<'input>,
}
