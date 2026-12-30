use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::future::join_all;
use jiff::Timestamp;
use redis::RedisResult;
use rstest::rstest;
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana::decoding::read;
use zirbana_deployment::state::Snapshot;
use zirbana_placement::catalog::Generated;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::{Query, SeriesFilter};

use crate::support::checkout::{Checkout, with};
use crate::support::endpoint::local_docker;
use crate::support::services::{database_server, postgres};
use crate::support::stores::{Answer, Tenant, call, login};
use crate::support::succeeded;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Rehearsal {
    checked: Restored,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Restored {
    Postgres { restored: Contents },
    KeyValue { keys: u64 },
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Contents {
    rows: u64,
}

struct Cache<'record> {
    port: NonZero<u16>,
    user: &'record str,
    password: &'record SecretString,
    administrator: &'record SecretString,
}

impl<'record> Cache<'record> {
    const KEY: &'static str = "shop_pages:reservation";

    fn recorded(state: &'record Snapshot) -> Result<Self, Box<dyn Error>> {
        let server = state.services.instances.values().find(|server| server.shares.contains_key("shop_pages")).ok_or("no cache is recorded")?;
        let (user, password) = server.login("shop_pages").ok_or("the app has no login at its cache")?;
        let port = server.members.values().find_map(|member| member.ports.values().copied().next()).ok_or("the cache has no port")?;
        Ok(Self { port, user, password, administrator: server.secrets.get(&Generated::Password).ok_or("the cache has no administrator")? })
    }

    async fn forget_after_a_snapshot(&self) -> RedisResult<()> {
        let session = login(self.port, self.user, self.password).await?;
        call::<()>(&session, &["SET", Self::KEY, "pending"]).await?;
        call::<()>(&login(self.port, zirbana_valkey::ADMINISTRATOR, self.administrator).await?, &["SAVE"]).await?;
        call::<()>(&session, &["DEL", Self::KEY]).await
    }

    async fn reservation(&self) -> RedisResult<Option<String>> { call(&login(self.port, self.user, self.password).await?, &["GET", Self::KEY]).await }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn define(backend: &Checkout, resources: &Value, self_hosted: &Value) -> std::io::Result<()> {
    backend.define(&json!({ "apps": [{ "id": "app:shop", "source": { "node": { "path": "./shop" } }, "resources": resources }], "local": { "selfHosted": self_hosted } }))
}

fn held(mark: &str) -> [Answer; 3] { [Answer::Holds(mark.to_owned()), Answer::Holds(mark.to_owned()), Answer::Holds(mark.to_owned())] }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::valkey_and_seaweedfs(json!([]))]
#[case::redis_and_rustfs(json!(["redis", "rustfs"]))]
#[tokio::test]
async fn acknowledged_writes_survive_a_crash_and_new_containers_and_a_cache_brings_no_old_snapshot_back(#[case] self_hosted: Value) -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "durable")?;
    define(&backend, &with(Tenant::resources(&json!({})), &json!({ "pages": { "cache": {} } })), &self_hosted)?;
    backend.converge().await?;
    let state = backend.state().await?;
    let (shop, cache) = (Tenant::recorded(&state, "shop")?, Cache::recorded(&state)?);
    shop.write("first").await?;
    cache.forget_after_a_snapshot().await?;

    let docker = &backend.docker;
    let crashed = backend.running().await?;
    let restarted = join_all(crashed.values().map(async |id| {
        docker.kill(id).await?;
        docker.launch(id).await?;
        let server = docker.container(id).await?.ok_or("a container left with its crash")?;
        Ok::<_, Box<dyn Error>>(docker.wait_ready_as_recorded(&backend.project, &server).await?)
    }));
    restarted.await.into_iter().collect::<Result<(), _>>()?;
    assert_eq!(shop.read().await?, held("first"), "row, key and object after every server crashed");
    assert_eq!(cache.reservation().await?, None, "a key deleted after the last snapshot of the cache, after its crash");

    shop.write("second").await?;
    join_all(crashed.values().map(|id| docker.remove(id))).await.into_iter().collect::<Result<(), _>>()?;
    backend.converge().await?;
    let replaced = backend.running().await?;
    assert_eq!(replaced.keys().collect::<Vec<_>>(), crashed.keys().collect::<Vec<_>>(), "servers after their containers were removed");
    assert_eq!(shop.read().await?, held("second"), "row, key and object in the containers made again, through the logins from before");
    assert_eq!(cache.reservation().await?, None, "that key in the cache made again");
    Ok(())
}

#[rstest]
#[case::valkey(json!([]))]
#[case::redis(json!(["redis"]))]
#[tokio::test]
async fn a_rehearsal_loads_the_live_rows_and_keys_of_one_app_into_another_server(#[case] self_hosted: Value) -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "rehearsed")?;
    define(&backend, &Tenant::resources(&json!({})), &self_hosted)?;
    backend.converge().await?;
    let shop = Tenant::recorded(&backend.state().await?, "shop")?;
    shop.write("first").await?;
    for name in ["second", "third"] {
        shop.set(name, "beside").await?;
    }
    let mut rehearsed = Vec::new();
    for source in ["app:shop/database:db", "app:shop/kv:cart"] {
        let copy = backend.engine(&["backup", "test", "--live", source, "--json"])?.output().await?;
        rehearsed.push(read::<Rehearsal>(succeeded(copy)?.as_bytes())?.checked);
    }
    assert_eq!(rehearsed, [Restored::Postgres { restored: Contents { rows: 1 } }, Restored::KeyValue { keys: 3 }], "what another server loaded");
    Ok(())
}

#[tokio::test]
async fn a_server_that_admits_nobody_is_down_though_its_health_check_passes() -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "refusing")?;
    define(&backend, &json!({ "db": { "postgres": {} } }), &json!([]))?;
    backend.converge().await?;
    let state = backend.state().await?;
    let server = postgres(database_server(&state)?)?;
    let history = backend.home.path().join("observations.sqlite3");
    let sampled = async || {
        let output = backend.engine(&["metrics", "--retain", "--history"])?.arg(&history).output().await?;
        let up = Query { filter: SeriesFilter { metric: Some("postgres.up".to_owned()), ..SeriesFilter::default() }, ..Query::default() };
        let series = TelemetryStore::new(&history).read(&up, Timestamp::now()).await.map_err(|error| format!("{error}: {output:?}"))?.records;
        Ok::<_, Box<dyn Error>>(series.iter().map(|series| series.samples.last().and_then(|sample| sample.value)).collect::<Vec<_>>())
    };
    assert_eq!(sampled().await?, [Some(1.0)], "`postgres.up` of a server that admits its administrator");
    server.with_session("shop_db", async |connection| Ok(sqlx::raw_sql("ALTER DATABASE postgres ALLOW_CONNECTIONS false").execute(connection).await?)).await?;
    assert_eq!(sampled().await?, [Some(0.0)], "`postgres.up` once it admits nobody");
    Ok(())
}

#[rstest]
#[case::valkey_and_seaweedfs(json!([]))]
#[case::redis_and_rustfs(json!(["redis", "rustfs"]))]
#[tokio::test]
async fn servers_whose_volumes_are_gone_start_empty_at_their_ports_and_keep_what_comes_after(#[case] self_hosted: Value) -> Result<(), Box<dyn Error>> {
    let backend = Checkout::new(&local_docker().await?, "lost")?;
    define(&backend, &Tenant::resources(&json!({})), &self_hosted)?;
    backend.converge().await?;
    let state = backend.state().await?;
    Tenant::recorded(&state, "shop")?.write("lost").await?;
    let ports = |state: &Snapshot| {
        let members = state.services.instances.iter().flat_map(|(name, server)| server.members.values().map(move |member| (name.to_string(), member.ports.clone())));
        members.collect::<BTreeMap<_, _>>()
    };

    let docker = &backend.docker;
    join_all(backend.running().await?.values().map(|id| docker.remove(id))).await.into_iter().collect::<Result<(), _>>()?;
    join_all(state.volumes.anonymous.values().map(|recorded| docker.remove_volume(&recorded.volume))).await.into_iter().collect::<Result<(), _>>()?;
    backend.converge().await?;
    let next = backend.state().await?;
    let shop = Tenant::recorded(&next, "shop")?;
    assert_eq!(shop.read().await?, [Answer::Nothing, Answer::Nothing, Answer::Nothing], "row, key and object once the volumes are gone");
    assert_eq!(ports(&next), ports(&state), "ports the app already knows");

    shop.write("after").await?;
    backend.converge().await?;
    assert_eq!(shop.read().await?, held("after"), "row, key and object written to the new volumes, after another apply");
    Ok(())
}
