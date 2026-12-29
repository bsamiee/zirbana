use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{Tag, Tagging};
use bollard::models::ExecConfig;
use hyper::Method;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use sysexits::ExitCode;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_backup::{ArchiveFormat, Repository, S3, Subject};
use zirbana_deployment::continuity::service_restore::{Difference, ObjectDifference, Restoration, Retained, Target};
use zirbana_deployment::continuity::{DataRestoration, Database};
use zirbana_deployment::requests::Progress;
use zirbana_docker_tests::{Store, store};
use zirbana_faults::{Fault, Line, wire};
use zirbana_object_storage::{AddressingStyle, BucketError, ObjectStorage};
use zirbana_placement::catalog::{Generated, REGION};
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::ArchiveReader;

use crate::support::machine::{Machine, WITHIN, app, handover, object_server};
use crate::support::services::secret;
use crate::support::shared::archive_store;
use crate::support::{BUSYBOX, succeeded};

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

// --- [FIXTURES] ------------------------------------------------------------------------

fn repository(machine: &Machine, storage: ObjectStorage) -> Repository {
    let format = ArchiveFormat { content_type: "application/octet-stream", metadata_name: "snapshot" };
    Repository::new(Arc::new(S3 { storage, bucket: "archives".to_owned() }), format!("{}/production/backups/", machine.backend), format)
}

fn volume(machine: &Machine, resource: &str, backup: &Value) -> std::io::Result<()> {
    let container = json!({ "id": "container:store", "image": BUSYBOX, "command": ["tail", "-f", "/dev/null"], "mounts": { "/data": resource }, "keep": { "stop": { "signal": "KILL" } } });
    machine.define(&json!([]), &json!({ "containers": [container], "volumes": [{ "id": resource }], "backup": backup }))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_protected_reader_keeps_archives_shared_with_an_unprotected_writer() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("shared-archive").await?;
    let (_storage, endpoint, [writer, deletion]) = archive_store("archives", false).await?;
    let backup = json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } }, "deletion": { "credential": "ARCHIVE_DELETE" } });
    let serve = json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } });
    let blog = app("blog", &json!({ "db": { "postgres": {} } }), &serve);
    let web = app("web", &json!({ "db": { "postgres": { "protect": true } } }), &serve);
    let declare = |apps: &[Value], overrides: Value| {
        let rows = json!({ "service": "postgres", "id": "instance:rows", "serves": apps.iter().map(|app| &app["id"]).collect::<Vec<_>>() });
        machine.define(&json!(apps), &json!({ "instances": [rows], "backup": backup, "overrides": overrides }))
    };
    declare(core::slice::from_ref(&blog), json!([]))?;
    machine.converge().await?;
    let created = succeeded(machine.engine(&["backup", "create", "--json", "production"]).envs(writer).output().await?)?;
    let kept = read::<Archived>(created.as_bytes())?.archives.into_iter().exactly_one()?;
    let Subject { service, name } = &kept.subject;
    declare(&[blog, web], json!([{ "app": "app:web", "resources": { "db": { "existing": name } } }]))?;
    machine.converge().await?;
    let refused = machine.engine(&["backup", "remove", "production", service, name, &kept.id.to_string(), "--apply"]).envs(deletion).output().await?;
    let listed = succeeded(machine.engine(&["backup", "list", "--json", "production"]).envs(writer).output().await?)?;
    assert_eq!((ExitCode::try_from(refused.status), read::<Archived>(listed.as_bytes())?.archives.as_slice()), (Ok(ExitCode::DataErr), core::slice::from_ref(&kept)), "{refused:?}");

    let running = machine.running().await?;
    let reader = running.get("app.web.serve.1").ok_or("the existing database consumer is absent")?;
    let owner = running.get("app.blog.serve.1").ok_or("the database owner is absent")?;
    let until = (Timestamp::now() + Duration::from_hours(1)).to_string();
    let mut restore = machine.engine(&["backup", "restore", "production", service, "--database", name, "--archive", &kept.id.to_string(), "--keep-until", &until, "--apply"]);
    let (_, events) = machine.changes(async { succeeded(restore.envs(writer).output().await?) }).await?;
    assert_eq!([reader, owner].map(|id| handover(&events, id, id)), [vec!["die", "start"], vec!["die", "start"]], "{events:?}");
    Ok(())
}

#[tokio::test]
async fn a_saved_removal_cannot_follow_a_renamed_volume() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("renamed-archive").await?;
    let (_storage, endpoint, [writer, deletion]) = archive_store("archives", false).await?;
    let backup = json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } }, "deletion": { "credential": "ARCHIVE_DELETE" } });
    let declare = |volumes: Value, mounts: Value| {
        let store = json!({ "id": "container:store", "image": BUSYBOX, "command": ["tail", "-f", "/dev/null"], "mounts": mounts, "keep": { "stop": { "signal": "KILL" } } });
        machine.define(&json!([]), &json!({ "containers": [store], "volumes": volumes, "backup": backup }))
    };
    let (files, archive) = ("volume:files", "volume:archive");
    declare(json!([{ "id": files }]), json!({ "/data": files }))?;
    machine.converge().await?;
    let created = succeeded(machine.engine(&["backup", "create", "--json", "production", "--resource", files]).envs(writer).output().await?)?;
    let kept = read::<Archived>(created.as_bytes())?.archives.into_iter().exactly_one()?;
    let removal = machine.path("remove.json");
    succeeded(machine.engine(&["backup", "remove", "production", "--resource", files, "--archive", &kept.id.to_string(), "--out"]).arg(&removal).envs(deletion).output().await?)?;

    declare(json!([{ "id": archive, "aliases": [files] }]), json!({ "/data": archive }))?;
    machine.converge().await?;
    declare(json!([{ "id": archive }]), json!({ "/data": archive }))?;
    let refused = machine.elsewhere(&["apply", "--json", "--plan"]).arg(&removal).envs(deletion).output().await?;
    let list = async |address: &str| machine.engine(&["backup", "list", "--json", "production", "--resource", address]).envs(writer).output().await;
    let current = read::<Archived>(succeeded(list(archive).await?)?.as_bytes())?;
    assert_eq!((ExitCode::try_from(refused.status), current.archives.as_slice()), (Ok(ExitCode::DataErr), core::slice::from_ref(&kept)), "{refused:?}");

    declare(json!([{ "id": archive }, { "id": files }]), json!({ "/data": archive, "/new": files }))?;
    machine.converge().await?;
    let occupied = list(files).await?;
    assert_eq!(ExitCode::try_from(occupied.status), Ok(ExitCode::DataErr), "{occupied:?}");
    let another = "volume:another";
    declare(json!([{ "id": archive }, { "id": another, "aliases": [files] }]), json!({ "/data": archive, "/new": another }))?;
    machine.converge().await?;
    let renamed = read::<Archived>(succeeded(list(another).await?)?.as_bytes())?;
    let original = read::<Archived>(succeeded(list(archive).await?)?.as_bytes())?;
    assert_eq!((renamed.archives, original.archives), (Vec::new(), vec![kept]));
    Ok(())
}

#[tokio::test]
async fn a_removal_retry_finishes_the_proof_without_deleting_a_replacement() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("remove-proof").await?;
    let (storage, endpoint, [writer, deletion]) = archive_store("archives", false).await?;
    let store = json!({ "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } });
    let resource = "volume:files";
    volume(&machine, resource, &json!({ "store": store, "deletion": { "credential": "ARCHIVE_DELETE" } }))?;
    machine.converge().await?;
    let created = succeeded(machine.engine(&["backup", "create", "--json", "production", "--resource", resource]).envs(writer).output().await?)?;
    let Kept { subject, id } = read::<Archived>(created.as_bytes())?.archives.into_iter().exactly_one()?;
    let held = repository(&machine, storage.clone());
    let archive = held.find(&subject, id).await?.ok_or("missing archive")?;
    held.rehearsed(&archive).await?;
    let plan = async |file: &str| {
        let mut remove = machine.engine(&["backup", "remove", "production", "--resource", resource, "--archive", &id.to_string(), "--out", file]);
        succeeded(remove.envs(deletion).output().await?)
    };
    plan("delete.json").await?;
    let line = Arc::new(Line::new(Fault::KilledBefore, 0));
    let (relayed, _relay) = wire::http_over_tcp(endpoint.trim_start_matches("http://").parse()?, &line, |method, uri| *method == Method::DELETE && uri.path().contains("/.rehearsed/")).await?;
    let [(_, access), (_, secret)] = deletion;
    let key = AccessKey { id: access, secret, session_token: None };
    let interrupted = repository(&machine, ObjectStorage::compatible(&format!("http://{relayed}"), REGION, key, AddressingStyle::Path));
    let version = archive.version.as_deref();
    assert_matches!(timeout(WITHIN, line.until_killed(interrupted.remove(&subject, id, version))).await?, None);
    plan("markers.json").await?;
    let apply = async |file: &str| machine.engine(&["apply", "--plan", file]).envs(deletion).output().await;
    succeeded(apply("delete.json").await?)?;
    assert!(!held.unfinished_removal(&subject, id, version).await?);
    let replacement = Uuid::new_v4();
    let path = held.key(&subject, id);
    storage.s3().put_object().bucket("archives").key(&path).body(ByteStream::from(replacement.as_bytes().to_vec())).send().await?;
    let refused = apply("markers.json").await?;
    let found = storage.s3().get_object().bucket("archives").key(path).send().await?.body.collect().await?.into_bytes();
    assert_eq!((ExitCode::try_from(refused.status), Uuid::from_slice(&found)?), (Ok(ExitCode::DataErr), replacement), "{refused:?}");
    Ok(())
}

#[tokio::test]
async fn pruning_leaves_a_rehearsal_reserved_until_it_publishes_its_proof() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rehearsal").await?;
    let (storage, endpoint, [writer, deletion]) = archive_store("archives", false).await?;
    let line = Arc::new(Line::new(Fault::Held, 0));
    let (relayed, _relay) = wire::http_over_tcp(endpoint.trim_start_matches("http://").parse()?, &line, |method, uri| *method == Method::PUT && uri.path().contains("/.rehearsed/")).await?;
    let store = json!({ "s3Compatible": { "bucket": "archives", "endpoint": format!("http://{relayed}"), "region": REGION } });
    let resource = "volume:files";
    volume(&machine, resource, &json!({ "store": store }))?;
    machine.converge().await?;
    let created = succeeded(machine.engine(&["backup", "create", "--json", "production", "--resource", resource]).envs(writer).output().await?)?;
    let kept = read::<Archived>(created.as_bytes())?.archives.into_iter().exactly_one()?;
    volume(&machine, resource, &json!({ "store": store, "deletion": { "credential": "ARCHIVE_DELETE" }, "schedule": { "every": "1d", "keep": "7d" } }))?;
    let mut test = machine.engine(&["backup", "test", "production", "--resource", resource, "--machine", "machine:web"]);
    let mut testing = core::pin::pin!(test.envs(writer).output());
    assert_matches!(timeout(WITHIN, line.until_killed(&mut testing)).await?, None);
    let repository = repository(&machine, storage);
    let request = repository.pending(&kept.subject).await?.into_iter().exactly_one()?;
    let prune = async || machine.engine(&["backup", "prune", "production", "--apply"]).envs(deletion).output().await;
    let refused = timeout(WITHIN, prune()).await??;
    let pending = repository.pending(&kept.subject).await?;
    line.release();
    succeeded(timeout(WITHIN, testing).await??)?;
    assert_eq!((ExitCode::try_from(refused.status), pending, repository.pending(&kept.subject).await?), (Ok(ExitCode::TempFail), BTreeSet::from([request]), BTreeSet::new()), "{refused:?}");
    let abandoned = Uuid::new_v4();
    repository.reserve_subject(&kept.subject, abandoned).await?;
    succeeded(prune().await?)?;
    assert_eq!(repository.pending(&kept.subject).await?, BTreeSet::new());
    Ok(())
}

#[tokio::test]
async fn a_rejected_restore_cannot_reuse_a_copy_from_before_writers_resumed() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("volume-retry").await?;
    let (storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
    let line = Arc::new(Line::new(Fault::Held, 1));
    let (relayed, _relay) = wire::http_over_tcp(endpoint.trim_start_matches("http://").parse()?, &line, |method, uri| *method == Method::PUT && uri.path().contains("/.reserved/")).await?;
    let store = json!({ "s3Compatible": { "bucket": "archives", "endpoint": format!("http://{relayed}"), "region": REGION } });
    let files = "volume:files";
    volume(&machine, files, &json!({ "store": store }))?;
    machine.converge().await?;
    let mark = async |script: &str| -> Result<Uuid, Box<dyn Error>> {
        let command = ExecConfig { cmd: Some(["sh", "-c", script].map(str::to_owned).into()), ..ExecConfig::default() };
        Ok(str::from_utf8(&machine.docker.output(&machine.project.container_name("store"), command).await?)?.trim().parse()?)
    };
    let write = "tee /data/mark < /proc/sys/kernel/random/uuid";
    let initial = mark(write).await?;
    let created = succeeded(machine.engine(&["backup", "create", "--json", "production", "--resource", files]).envs(writer).output().await?)?;
    let kept = read::<Archived>(created.as_bytes())?.archives.into_iter().exactly_one()?;
    let former = mark(write).await?;
    let plan = machine.path("volume.json");
    let until = (Timestamp::now() + Duration::from_hours(1)).to_string();
    let mut restore = machine.engine(&["backup", "restore", "--json", "production", "--resource", files, "--keep-until", &until, "--out"]);
    succeeded(restore.arg(&plan).envs(writer).output().await?)?;
    let apply = async || machine.elsewhere(&["apply", "--plan"]).arg(&plan).envs(writer).output().await;
    let mut applying = core::pin::pin!(apply());
    assert_matches!(timeout(WITHIN, line.until_killed(&mut applying)).await?, None);
    let repository = repository(&machine, storage);
    let reservation = repository.pending(&kept.subject).await?.into_iter().exactly_one()?;
    repository.discard_reservation(&kept.subject, reservation).await?;
    line.release();
    let rejected = timeout(WITHIN, applying).await??;
    assert_eq!((ExitCode::try_from(rejected.status), mark("cat /data/mark").await?), (Ok(ExitCode::TempFail), former), "{rejected:?}");
    let later = mark(write).await?;
    machine.converge().await?;
    let (stale, changes) = machine.changes(async { Ok(apply().await?) }).await?;
    assert_eq!((ExitCode::try_from(stale.status), changes, mark("cat /data/mark").await?), (Ok(ExitCode::DataErr), Vec::new(), later), "{stale:?}");
    let mut fresh = machine.engine(&["backup", "restore", "production", "--resource", files, "--keep-until", &until, "--apply"]);
    succeeded(fresh.envs(writer).output().await?)?;
    assert_eq!(mark("cat /data/mark").await?, initial);
    Ok(())
}

#[tokio::test]
async fn a_stale_bucket_restore_leaves_its_writer_running_through_metadata_drift() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("bucket-restore").await?;
    let endpoint = store(Store::Seaweedfs, KEY.id, KEY.secret)?;
    ObjectStorage::compatible(&endpoint, REGION, KEY, AddressingStyle::Path).s3().create_bucket().bucket("archives").send().await?;
    let destination = json!({ "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } });
    let consumers = ["web", "worker"];
    let files = json!({ "files": { "bucket": { "name": "media" } } });
    let serve = json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } });
    let apps = consumers.map(|name| app(name, &files, &serve));
    machine.define(&json!(apps), &json!({ "backup": { "store": destination } }))?;
    machine.converge().await?;
    let state = machine.state().await?;
    let held = object_server(&state)?;
    let key = AccessKey { id: secret(held, Generated::AccessKeyId)?.expose_secret(), secret: secret(held, Generated::SecretAccessKey)?.expose_secret(), session_token: None };
    let port = held.ports.values().exactly_one().map_err(|_| "expected one object server port")?;
    let storage = ObjectStorage::compatible(&format!("http://127.0.0.1:{port}"), REGION, key, AddressingStyle::Path);
    let bucket = held.shares.keys().exactly_one().map_err(|_| "expected one bucket")?;
    let update = async |author: &str| storage.s3().put_object().bucket(bucket).key("page").metadata("author", author).body(ByteStream::from_static(b"page")).send().await;
    let credentials = [("S3_ACCESS_KEY_ID", KEY.id), ("S3_SECRET_ACCESS_KEY", KEY.secret)];
    let backup = |operation: &str| {
        let mut command = machine.engine(&["backup", operation, "production", "--resource", "bucket:media", "--json"]);
        command.envs(credentials);
        command
    };
    update("archived").await?;
    succeeded(backup("create").output().await?)?;
    let author = Uuid::new_v4().to_string();
    let reviewed = update(&author).await?;
    let etag = reviewed.e_tag().ok_or("the reviewed object has no ETag")?;
    let plan = machine.path("bucket.json");
    let until = (Timestamp::now() + Duration::from_hours(1)).to_string();
    let restore = async |path: &std::path::Path| -> Result<_, Box<dyn Error>> {
        let output = backup("restore").args(["--keep-until", &until, "--out"]).arg(path).output().await?;
        Ok(read::<DataRestoration>(succeeded(output)?.as_bytes())?)
    };
    let apply = async |path: &std::path::Path| machine.elsewhere(&["apply", "--json", "--progress", "json", "--plan"]).arg(path).envs(credentials).output().await;
    let preview = restore(&plan).await?;
    let bucket_plan = preview.bucket().ok_or("the preview has no bucket conditions")?;
    let tag = Tag::builder().key("editor").value("intervening").build()?;
    let tags = Tagging::builder().tag_set(tag.clone()).build()?;
    storage.s3().put_object_tagging().bucket(bucket).key("page").tagging(tags).send().await?;
    let running = machine.running().await?;
    let [web, worker] = consumers.map(|name| running.get(&format!("app.{name}.serve.1")).ok_or_else(|| format!("no bucket writer for {name}")));
    let writers = [web?, worker?];
    let (refused, events) = machine.changes(async { Ok(apply(&plan).await?) }).await?;
    let first = str::from_utf8(&refused.stderr)?.lines().next().ok_or("the submission omitted its bucket conditions")?;
    let Progress::BucketRestore { address, conditions } = read::<Progress>(first.as_bytes())? else { return Err(first.into()) };
    assert_eq!((&address, &conditions), (preview.owner(), bucket_plan.conditions()));
    let observed = storage.s3().head_object().bucket(bucket).key("page").send().await?;
    let observed_tags = storage.s3().get_object_tagging().bucket(bucket).key("page").send().await?;
    assert_eq!(observed.metadata().and_then(|metadata| metadata.get("author")), Some(&author));
    assert_eq!((observed.e_tag(), observed.version_id(), observed_tags.tag_set()), (Some(etag), reviewed.version_id(), core::slice::from_ref(&tag)));
    assert_eq!((ExitCode::try_from(refused.status), events), (Ok(ExitCode::DataErr), Vec::new()), "{refused:?}");

    let fresh = machine.path("fresh.json");
    let current = restore(&fresh).await?;
    assert_eq!(preview.archive, current.archive);
    assert_matches!(bucket_plan.covers(current.bucket().ok_or("missing bucket review")?), Err(BucketError::Changed(_)));
    let (_, transitions) = machine.changes(async { succeeded(apply(&fresh).await?) }).await?;
    let restored = storage.s3().head_object().bucket(bucket).key("page").send().await?;
    let archived_author = restored.metadata().and_then(|metadata| metadata.get("author")).map(String::as_str);
    assert_eq!((writers.map(|id| handover(&transitions, id, id)), archived_author), ([vec!["die", "start"], vec!["die", "start"]], Some("archived")));
    Ok(())
}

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
    assert_eq!((reviewed.keep_until, &selection.database, selection.archive.id), (until, &database, older));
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
    assert_eq!((&repeated, replay_events), (&applied, Vec::new()), "replay returns the original restore without interrupting a writer");
    assert_eq!(identity(&database.name).await?, (restored, true), "replay keeps the recovered database serving");
    assert_eq!(rows(&database.name).await?, ["after", "archived"], "replay preserves later writes");

    let refused = backup("forget").args([&reviewed.id.to_string(), "--apply"]).output().await?;
    assert_eq!((ExitCode::try_from(refused.status), identity(&former.location).await?), (Ok(ExitCode::DataErr), (original, false)), "{refused:?}");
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
