use core::{array, assert_matches};

use futures::future::join_all;
use jiff::Timestamp;
use rstest::rstest;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{SelfHostedService, cache, local};
use zirbana_deployment::continuity::rehearsal::{Rehearsal, Restored};
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::{Query, SeriesFilter};
use zirbana_valkey::{ADMINISTRATOR, PORT};

use crate::support::checkout::Checkout;
use crate::support::programs::tenant;
use crate::support::services::{self, administrator, credential, database_server, recorded_port};
use crate::support::stores::{Answer, Tenant, call, holding, login};
use crate::support::{Invocation, WITHIN};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::valkey_and_seaweedfs(&[])]
#[case::redis_and_rustfs(&[SelfHostedService::Redis, SelfHostedService::Rustfs])]
#[tokio::test]
async fn acknowledged_writes_survive_a_crash_and_new_containers_and_servers_whose_volumes_are_gone_start_empty_at_their_ports(#[case] engines: &[SelfHostedService]) -> Outcome {
    const PAGES: &str = "shop_pages";
    const RESERVATION: &str = "shop_pages:reservation";
    let trial = Checkout::new("durable").await?;
    trial.declare(&trial.backend().apps(tenant("shop").resources("pages", cache())).local(local().self_hosted(engines.iter().copied())))?;
    trial.converge().await?;
    let (docker, state) = (&trial.docker, trial.state().await?);
    let shop = Tenant::recorded(&state, "shop")?;
    let server = state.services.instances.values().find(|server| server.logins.contains_key(PAGES)).ok_or("no cache is recorded")?;
    let (port, password) = (recorded_port(server, PORT)?, credential(server, PAGES)?);
    let ask = async |words: &[&str]| -> Outcome<Option<String>> { Ok(call(&login(port, PAGES, password).await?, words).await?) };
    shop.write("first").await?;
    ask(&["SET", RESERVATION, "pending"]).await?;
    call::<()>(&login(port, ADMINISTRATOR, administrator(server)?).await?, &["SAVE"]).await?;
    ask(&["DEL", RESERVATION]).await?;

    let servers = docker.components().await?;
    let restarted = servers.values().map(async |id| -> Outcome {
        docker.kill(id).await?;
        docker.launch(id).await?;
        let server = docker.container(id).await?.ok_or("a container left with its crash")?;
        Ok(docker.wait_ready_as_recorded(&server).await?)
    });
    join_all(restarted).await.into_iter().collect::<Result<(), _>>()?;
    assert_eq!(shop.read().await?, holding(["first"; 3]), "row, key and object after every server crashed");
    assert_eq!(ask(&["GET", RESERVATION]).await?, None, "a key deleted after the last snapshot of the cache, after its crash");

    let remove = async || -> Outcome { Ok(join_all(docker.components().await?.values().map(|id| docker.remove(id))).await.into_iter().collect::<Result<(), _>>()?) };
    shop.write("second").await?;
    remove().await?;
    trial.converge().await?;
    assert!(docker.components().await?.keys().eq(servers.keys()), "servers after their containers were removed");
    assert_eq!(shop.read().await?, holding(["second"; 3]), "row, key and object in the containers made again, through the logins from before");
    assert_eq!(ask(&["GET", RESERVATION]).await?, None, "that key in the cache made again");

    remove().await?;
    join_all(state.volumes.stored.values().map(|recorded| docker.remove_volume(&recorded.volume))).await.into_iter().collect::<Result<(), _>>()?;
    trial.converge().await?;
    let next = trial.state().await?;
    let shop = Tenant::recorded(&next, "shop")?;
    assert_eq!(shop.read().await?, array::repeat(Answer::Nothing), "row, key and object once the volumes are gone");
    assert_eq!(next.services.ports(None), state.services.ports(None), "ports the app already knows");
    shop.write("third").await?;
    trial.converge().await?;
    assert_eq!(shop.read().await?, holding(["third"; 3]), "row, key and object written to the new volumes, after another apply");
    Ok(())
}

#[rstest]
#[case::valkey(None)]
#[case::redis(Some(SelfHostedService::Redis))]
#[tokio::test]
async fn a_rehearsal_loads_live_rows_and_keys_into_another_server_and_one_that_admits_nobody_is_down(#[case] engine: Option<SelfHostedService>) -> Outcome {
    let trial = Checkout::new("rehearsed").await?;
    trial.declare(&trial.backend().apps(tenant("shop")).local(local().self_hosted(engine)))?;
    trial.converge().await?;
    let (state, history) = (trial.state().await?, trial.path("observations.sqlite3"));
    let shop = Tenant::recorded(&state, "shop")?;
    shop.write("first").await?;
    for name in ["second", "third"] {
        shop.set(name, "beside").await?;
    }
    let rehearsed = async |source: &str| trial.answer::<Rehearsal>(&["backup", "test", "--live", source]).await;
    let (rows, keys) = (rehearsed("app:shop/database:db").await?, rehearsed("app:shop/kv:cart").await?);
    assert_matches!(rows.trial.checked, Restored::Postgres { restored: VerifiedRestore { rows: 1, .. }, .. }, "{rows}");
    assert_matches!(keys.trial.checked, Restored::KeyValue { keys: 3, .. }, "{keys}");

    let sampled = async || -> Outcome<_> {
        let output = trial.engine(&["metrics", "--retain", "--history"]).arg(&history).within(WITHIN).await?;
        let up = Query { filter: SeriesFilter { metric: Some("postgres.up".to_owned()), ..SeriesFilter::default() }, ..Query::default() };
        let series = TelemetryStore::new(&history).read(&up, Timestamp::now()).await.map_err(|error| format!("{error}: {output:?}"))?.records;
        Ok(series.iter().map(|series| series.samples.last().and_then(|sample| sample.value)).collect::<Vec<_>>())
    };
    assert_eq!(sampled().await?, [Some(1.0)], "`postgres.up` of a server that admits its administrator");
    let server = services::postgres(database_server(&state)?)?;
    server.with_cluster("shop_db", async |connection| Ok(sqlx::raw_sql("ALTER DATABASE postgres ALLOW_CONNECTIONS false").execute(connection).await?)).await?;
    assert_eq!(sampled().await?, [Some(0.0)], "`postgres.up` once it admits nobody, though its health check passes");
    Ok(())
}
