use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use sqlx::AssertSqlSafe;
use zirbana::errors::InvalidValue;
use zirbana::resource::postgres::Extension;
use zirbana::values::SettingValue;
use zirbana_placement::postgres::{image, installation};

use super::settings::Own;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn every_extension_the_spatial_image_offers_installs_in_one_database_and_answers() -> Result<(), Box<dyn Error>> {
    let preloaded = ["postgis", "pg_stat_statements", "pgactive", "pg_textsearch", "pg_cron", "pgaudit", "pg_net", "pg_tle", "pg_ivm", "vchord"];
    let preloaded = preloaded.into_iter().map(|name| Ok(Extension::Name(name.parse()?))).collect::<Result<BTreeSet<_>, InvalidValue>>()?;
    let requested = installation([("extensions", &preloaded)])?;
    let settings = requested.parameters(&BTreeMap::from([("max_worker_processes".to_owned(), SettingValue::Integer(24))]))?;
    let own = Own::start("host-extensions", &image(&requested), &settings).await?;
    let [direct, _] = own.ports;
    sqlx::raw_sql("CREATE DATABASE extensions TEMPLATE template0").execute(&mut own.login(direct, "postgres").await?).await?;
    let mut database = own.login(direct, "extensions").await?;
    for name in sqlx::query_scalar::<_, String>("SELECT quote_ident(name) FROM pg_available_extensions ORDER BY name").fetch_all(&mut database).await? {
        let created = sqlx::raw_sql(AssertSqlSafe(format!("CREATE EXTENSION IF NOT EXISTS {name} CASCADE"))).execute(&mut database).await;
        created.map_err(|failure| format!("{name}: {failure}"))?;
    }
    let missed = sqlx::query_scalar::<_, String>("SELECT name::text FROM pg_available_extensions WHERE installed_version IS DISTINCT FROM default_version").fetch_all(&mut database).await?;
    assert_eq!(missed, Vec::<String>::new(), "extensions at another version than the image offers");
    let distances = "SELECT ST_Distance(ST_MakePoint(1,2), ST_MakePoint(4,6)), '[2,3]'::vector <-> '[2,10]'::vector";
    assert_eq!(sqlx::query_as::<_, (f64, f64)>(distances).fetch_one(&mut database).await?, (5.0, 7.0), "distances of points and vectors");
    let recorded = "SELECT count(*) FROM pg_stat_statements WHERE query LIKE '%ST_Distance%'";
    assert_eq!(sqlx::query_scalar::<_, i64>(recorded).fetch_one(&mut database).await?, 1, "statements a preloaded library recorded");
    Ok(())
}
