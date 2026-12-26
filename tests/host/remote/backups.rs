use core::error::Error;
use core::time::Duration;
use std::{collections::BTreeMap, sync::Arc};

use hyper::Method;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use sqlx::AssertSqlSafe;
use sysexits::ExitCode;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_backup::Subject;
use zirbana_deployment::continuity::Database;
use zirbana_deployment::continuity::service_restore::{Difference, ObjectDifference, Restoration, Retained, Target};
use zirbana_docker_tests::{Store, store};
use zirbana_faults::{Fault, Line, wire};
use zirbana_object_storage::{AddressingStyle, ObjectStorage};
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::ArchiveReader;

use crate::support::machine::{Machine, WITHIN, app, handover};
use crate::support::succeeded;

// --- [VALUES] --------------------------------------------------------------------------

const KEY: AccessKey<'static> = AccessKey { id: "archive", secret: "archive-secret", session_token: None };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Archived {
    archives: Vec<Kept>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Kept {
    id: Uuid,
    subject: Subject,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Applied {
    #[serde(flatten)]
    review: Restoration,
    retained: [Retained; 1],
    verified: BTreeMap<String, VerifiedRestore>,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_backup_whose_reply_was_lost_can_restore_the_rows_it_captured() -> Result<(), Box<dyn Error>> {
    let (machine, line, endpoint) = (Machine::start("archived").await?, Arc::new(Line::new(Fault::KilledAfter, 0)), store(Store::Seaweedfs, KEY.id, KEY.secret)?);
    ObjectStorage::compatible(&endpoint, "us-east-1", KEY, AddressingStyle::Path).s3().create_bucket().bucket("archives").send().await?;
    let (relayed, _relay) = wire::http_over_tcp(endpoint.trim_start_matches("http://").parse()?, &line, |method, _| *method == Method::PUT).await?;
    let define = |at: &str| {
        let kept = json!({ "s3Compatible": { "bucket": "archives", "endpoint": at, "region": "us-east-1" } });
        machine.define(
            &json!([app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } }))]),
            &json!({ "backup": { "store": kept } }),
        )
    };
    let credentials = [("S3_ACCESS_KEY_ID", KEY.id), ("S3_SECRET_ACCESS_KEY", KEY.secret)];
    let backup = |command: &str| {
        let mut engine = machine.engine(&["backup", command, "--json", "production"]);
        engine.envs(credentials);
        engine
    };
    let archived = async |command: &str| -> Result<_, Box<dyn Error>> { Ok(read::<Archived>(succeeded(backup(command).output().await?)?.as_bytes())?.archives) };
    define(&format!("http://{relayed}"))?;
    machine.converge().await?;
    let rows =
        async |database: &str| -> Result<_, Box<dyn Error>> { Ok(sqlx::query_scalar::<_, String>("SELECT word FROM kept ORDER BY word").fetch_all(&mut machine.postgres(database).await?).await?) };
    sqlx::query("CREATE TABLE kept AS SELECT 'archived' AS word").execute(&mut machine.postgres("web_db").await?).await?;
    let mut upload = backup("create").spawn()?;
    let ended = timeout(WITHIN, line.until_killed(upload.wait())).await?.transpose()?;
    assert_eq!((ended, line.met()), (None, 1), "the client is still waiting for the completed upload");
    upload.kill().await?;

    define(&endpoint)?;
    let lost = archived("list").await?.into_iter().exactly_one()?;
    sqlx::raw_sql("UPDATE kept SET word = 'changed'; INSERT INTO kept VALUES ('current')").execute(&mut machine.postgres("web_db").await?).await?;
    let created = archived("create").await?.into_iter().exactly_one()?;
    assert_ne!(created.id, lost.id, "a new capture has its own identity");
    assert_eq!(created.subject, lost.subject);
    let database = Database { instance: lost.subject.service.parse()?, name: "web_db".to_owned() };
    assert_eq!(lost.subject.name, database.name);
    let older = lost.id;
    assert_eq!(archived("list").await?, [created, lost], "the new archive and the upload whose reply was lost, newest first");

    let mut admin = machine.postgres("postgres").await?;
    let (system, major, wal) =
        sqlx::query_as::<_, (i64, i32, i64)>("SELECT (pg_control_system()).system_identifier, current_setting('server_version_num')::int / 10000, pg_size_bytes(current_setting('max_wal_size'))")
            .fetch_one(&mut admin)
            .await?;
    let mut identity = async |name: &str| sqlx::query_as::<_, (i64, bool)>("SELECT oid::bigint, datallowconn FROM pg_database WHERE datname = $1").bind(name).fetch_one(&mut admin).await;
    let (original, _) = identity(&database.name).await?;
    let running = machine.running().await?;
    let writer = running.get("app.web.serve.1").ok_or("no writer is running before restore")?;
    let until = Timestamp::now() + Duration::from_hours(1);
    let plan = machine.path("restore.json");
    let mut review = backup("restore");
    review.args([database.instance.as_ref(), "--database", &database.name, "--archive", &older.to_string(), "--keep-until", &until.to_string(), "--out"]).arg(&plan);
    let (answer, changed) = machine.changes(async { succeeded(review.output().await?) }).await?;
    assert!(changed.is_empty(), "review interrupted the deployment: {changed:?}");
    let reviewed = read::<Restoration>(answer.as_bytes())?;
    let [selection] = reviewed.restores.as_slice() else { return Err("one reviewed database was expected".into()) };
    assert_eq!((reviewed.keep_until, &selection.database, selection.archive), (until, &database, older));
    let Target::Postgres { oid, .. } = selection.target else { return Err("a PostgreSQL target was expected".into()) };
    assert_eq!(i64::from(oid), original);
    let Difference::Postgres { source_system, reader, bytes, required_bytes, objects } = &selection.difference else { return Err("review omits the PostgreSQL changes".into()) };
    assert_eq!((*source_system, *reader), (system.cast_unsigned(), ArchiveReader::PgRestoreDirectoryZstdStatistics { major: major.try_into()? }));
    assert_eq!(*required_bytes, *bytes + u64::try_from(wal)?);
    assert!(objects.contains(&ObjectDifference { object: "rows of public.kept".into(), archive: json!(1), current: json!(2) }), "{objects:?}");
    assert_eq!(identity(&database.name).await?, (original, true), "review leaves the original database online");
    assert_eq!(rows(&database.name).await?, ["changed", "current"]);

    let apply = async || -> Result<_, Box<dyn Error>> {
        let output = timeout(WITHIN, machine.elsewhere(&["apply", "--json", "--plan"]).arg(&plan).envs(credentials).output()).await??;
        Ok(read::<Applied>(succeeded(output)?.as_bytes())?)
    };
    let (applied, events) = machine.changes(apply()).await?;
    assert_eq!(handover(&events, writer, writer), ["die", "start"], "the same writer stops for the database exchange and then restarts: {events:?}");
    let [former] = &applied.retained;
    assert_eq!((&applied.review, &former.database), (&reviewed, &database), "the other checkout applied the complete review");
    assert_eq!(applied.verified.get(&database.to_string()).map(|copy| copy.rows), Some(1));
    let (restored, _) = identity(&database.name).await?;
    assert_ne!(restored, original, "the recovered database has taken the serving name");
    assert_eq!(rows(&database.name).await?, ["archived"], "only the selected capture is live");
    assert_eq!(identity(&former.location).await?, (original, false), "the former database is retained offline");
    assert_eq!(machine.running().await?, running, "the same writers are back after the exchange");

    sqlx::query("INSERT INTO kept VALUES ('after')").execute(&mut machine.postgres(&database.name).await?).await?;
    let (repeated, replay_events) = machine.changes(apply()).await?;
    assert_eq!((repeated, replay_events), (applied, Vec::new()), "replay returns the original restore without interrupting a writer");
    assert_eq!(identity(&database.name).await?, (restored, true), "replay keeps the recovered database serving");
    assert_eq!(rows(&database.name).await?, ["after", "archived"], "replay preserves later writes");

    let refused = backup("forget").args([&reviewed.id.to_string(), "--apply"]).output().await?;
    let reason = String::from_utf8_lossy(&refused.stderr);
    assert_eq!((ExitCode::try_from(refused.status), reason.contains(&until.to_string())), (Ok(ExitCode::DataErr), true), "{reason}");
    let inspect: String = sqlx::query_scalar("SELECT format('CREATE DATABASE inspection TEMPLATE %I', datname) FROM pg_database WHERE oid::bigint = $1 AND NOT datallowconn")
        .bind(original)
        .fetch_one(&mut admin)
        .await?;
    sqlx::raw_sql(AssertSqlSafe(inspect)).execute(&mut admin).await?;
    let saved = rows("inspection").await;
    sqlx::query("DROP DATABASE inspection WITH (FORCE)").execute(&mut admin).await?;
    assert_eq!(saved?, ["changed", "current"], "the former database still holds the writes after capture");
    Ok(())
}
