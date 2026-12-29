use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::process::Stdio;

use base64::prelude::{BASE64_STANDARD, Engine};
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::json;
use tempfile::NamedTempFile;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana_backup::{Repository, Store, Versions};
use zirbana_deployment::continuity::rehearsal::{self, Restored};
use zirbana_deployment::definition::target::Target;
use zirbana_deployment::host::Run;
use zirbana_deployment::host::duty::VARIABLE;
use zirbana_deployment::state::record::Record;
use zirbana_placement::catalog::{Generated, instance};
use zirbana_postgres::docker::Container;
use zirbana_postgres::{Hosting, Server};
use zirbana_postgres_tests::login;

use crate::support::ENGINE;
use crate::support::services::{self, LocalServices, credential, decoded, postgres, recorded_port};
use crate::support::stores;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_timer_with_nothing_but_its_variable_keeps_the_latest_rows_and_the_command_restores_them() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-recovery").await?;
    let document = case.document(&json!({"docs": {"db": {"postgres": {}}, "cart": {"kv": {}}}}), &services::shared(ResourceKind::Postgres, &[]));
    case.apply_document(&document).await?;
    let (held, name) = (case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?, instance(ServiceKind::Resource(ResourceKind::Postgres)));
    let instances = case.recorded().await?;
    let store_name =
        instances.iter().find(|(_, instance)| instance.share_secret("docs_cart", Generated::Password).is_some()).map(|(store, _)| store.clone()).ok_or("the record holds no key-value store")?;
    let recorded = postgres(&held)?;
    let mut app = login(recorded.administrator.port, "docs_db", credential(&held, "docs_db", Generated::Password)?, "docs_db").await?;
    sqlx::raw_sql("CREATE TABLE note (id int PRIMARY KEY); INSERT INTO note SELECT generate_series(1, 37)").execute(&mut app).await?;

    let store = instances.get(&store_name).ok_or("the key-value store has no record")?;
    let session = stores::login(recorded_port(store, zirbana_valkey::PORT)?, "docs_cart", credential(store, "docs_cart", Generated::Password)?).await?;
    stores::call::<()>(&session, &["MSET", "docs_cart:cart:1", "kept", "docs_cart:session:1", "omitted"]).await?;

    let (storage, endpoint, [writer, deletion]) = stores::archive_store("archives", false).await?;
    let environment = case.project.name.strip_prefix(&format!("{}.", case.backend)).ok_or("the project names no environment")?;
    let destination = json!({"s3Compatible": {"bucket": "archives", "endpoint": endpoint, "region": "us-east-1"}});
    let subjects = [(&name, "docs_db"), (&store_name, "0")];
    let sources = subjects.map(|(service, name)| json!({"data": {"database": {"instance": service, "name": name}}, "subject": {"service": service, "name": name}}));
    let archiving = |sources: serde_json::Value, record: Record| {
        json!({"archive": {
            "backend": case.backend, "environment": environment, "store": destination,
            "sources": sources, "record": record, "credentials": BTreeMap::from(writer),
        }})
    };
    let sql = BASE64_STANDARD.encode("DELETE FROM note WHERE id > 5");
    let originals = json!({
        "app:docs/database:db": {"data": {"database": {"instance": name, "name": "docs_db"}}, "changes": {"rows": {"sanitize": {"notes.sql": sql}, "omit": []}}},
        "app:docs/kv:cart": {"data": {"database": {"instance": store_name, "name": "0"}}, "changes": {"keys": {"namespace": "docs_cart", "copies": {"omit": ["session:*"]}}}},
    });
    let (scheduled, sanitizing) = (archiving(json!({ "live": sources }), Record { instances }), archiving(json!({ "sanitized": originals }), Record::default()));
    let retention = json!({"prune": {
        "backend": case.backend, "environment": environment, "store": destination,
        "kept": [{
            "folder": "backups", "schedule": {"every": "5m", "keep": "1us"},
            "subjects": subjects.map(|(service, name)| json!({"service": service, "name": name})),
        }],
        "credential": "ARCHIVE_DELETE", "credentials": BTreeMap::from(deletion),
    }});
    let fired = async |duty: &serde_json::Value| {
        let mut engine = Command::new(ENGINE);
        engine.args(["internal", "maintain"]).env_clear().env(VARIABLE, duty.to_string()).stdin(Stdio::null()).kill_on_drop(true);
        let output = timeout(Duration::from_mins(2), engine.output()).await.map_err(|_| format!("the engine did not end within two minutes with {duty}"))??;
        Ok::<_, Box<dyn Error>>((output.status.code(), String::from_utf8(output.stderr)?))
    };
    let unread = format!("{}/{environment}/backups/{name}/docs_db/{}", case.backend, Uuid::nil());
    storage.s3().put_object().bucket("archives").key(&unread).send().await?;
    for (statement, expected) in [("INSERT INTO note VALUES (38)", 69), ("INSERT INTO note VALUES (39)", 0)] {
        sqlx::raw_sql(statement).execute(&mut app).await?;
        let (saved, message) = fired(&scheduled).await?;
        assert_eq!(saved, Some(0), "{message} after {statement}");
        let (status, failure) = fired(&retention).await?;
        let is_told = ["`backup remove`".to_owned(), format!("backup list {environment}")].map(|command| failure.contains(&command));
        assert_eq!((status, is_told), (Some(expected), [expected != 0; 2]), "{failure} after {statement}");
        storage.s3().delete_object().bucket("archives").key(&unread).send().await?;
        sleep(Duration::from_secs(1)).await;
    }
    let listed = async |service: &Name| {
        let objects = storage.list_objects("archives", &format!("{}/{environment}/backups/{service}/", case.backend)).try_collect::<Vec<_>>().await?;
        let (entries, kept): (Vec<_>, Vec<_>) = objects.into_iter().partition(|object| object.key().is_some_and(|key| key.contains("/.journal/")));
        let names = entries.iter().filter_map(|object| Some(object.key()?.split_once("/.journal/")?.1));
        let Some([closing, deletion]) = names.sorted_unstable().collect_array() else {
            return Err(format!("{entries:?} where pruning records one deletion for {service}").into());
        };
        let ticket = |name: &str, kind: &str| name.strip_prefix(kind).and_then(|ids| ids.split('/').next()?.parse::<Uuid>().ok());
        assert_eq!((ticket(closing, "closed/"), ticket(deletion, "deleting/").is_some()), (ticket(deletion, "deleting/"), true), "{closing} answers {deletion}");
        Ok::<_, Box<dyn Error>>(kept)
    };
    let (kept, copies) = (listed(&name).await?, listed(&store_name).await?);
    let ([object], [_]) = (kept.as_slice(), copies.as_slice()) else { return Err(format!("{kept:?} and {copies:?} where the schedule keeps one archive each").into()) };
    let archive = storage.s3().get_object().bucket("archives").set_key(object.key.clone()).send().await?.body.collect().await?.into_bytes();
    let container = Some(Container { docker: &case.docker, project: &case.project, name: name.as_ref() });
    let server = Server { hosting: Hosting::SelfHosted { pooler: recorded.hosting.pooler(), former_administrator: None, container }, ..recorded };
    let latest = Box::pin(server.recover(Cursor::new(archive), "docs_restored")).await?;
    let run = Run::new("restore", Timestamp::now());
    let recovery = Box::pin(rehearsal::recover(&run, &decoded(&document)?, &Target::Local, &case.host, &"app:docs/database:db".parse()?)).await?;
    let Restored::Postgres { restored: rehearsed, .. } = recovery.restored else { return Err(format!("{recovery:?} of a PostgreSQL database").into()) };
    for (restored, whence) in [(latest, "from the archive of the timer"), (rehearsed, "by the command")] {
        assert_eq!((restored.rows, restored.changed), (39, Vec::new()), "rows and differences {whence}");
    }

    let (made, message) = fired(&sanitizing).await?;
    assert_eq!(made, Some(0), "{message}");
    let sanitized = Repository::new(Store::s3(storage, "archives".to_owned()), format!("{}/{environment}/sanitized/", case.backend));
    let found = sanitized.list(None, Versions::Current, NonZero::<usize>::MIN).await?.archives;
    let contents = async |kind: &str| -> Result<Vec<u8>, Box<dyn Error>> {
        let archive = found.iter().filter(|archive| archive.subject.name == kind).exactly_one().map_err(|archives| format!("{} sanitized archives of the {kind}", archives.count()))?;
        Ok(fs_err::read(sanitized.download(archive, NamedTempFile::new()?).await?.path())?)
    };
    let restored = Box::pin(server.recover(Cursor::new(contents("database").await?), "docs_sanitized")).await?;
    let keys = contents("kv").await?;
    let holds = |word: &str| keys.windows(word.len()).any(|window| window == word.as_bytes());
    assert_eq!((restored.rows, ["cart:1", "session:1"].map(holds)), (5, [true, false]), "rows and keys of the sanitized archives");
    Ok(())
}
