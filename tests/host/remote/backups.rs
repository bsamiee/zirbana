use core::assert_matches;
use core::error::Error;
use core::future::pending;
use core::pin::pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Output;
use std::sync::Arc;

use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{Tag, Tagging};
use bollard::models::ExecConfig;
use hyper::{Method, Uri};
use itertools::Itertools;
use jiff::Timestamp;
use rustix::process::Signal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection};
use sysexits::ExitCode;
use tempfile::{NamedTempFile, TempDir};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::decoding::read;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_backup::{Archive, ArchiveId, Extent, Need, Problem, Repository, RepositoryError, Store, Versions};
use zirbana_deployment::containers::volumes::versions::Listing;
use zirbana_deployment::continuity::recovery::{DataOutcome, Forgotten, Restore};
use zirbana_deployment::continuity::removal::Removed;
use zirbana_deployment::development::copies::Copied;
use zirbana_deployment::images::{ImageReason, ImageReport};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::state::work::continuity::{DataChange, FormerData, ObjectDifference, Restoration, RestoreOutcome, RestoreSource};
use zirbana_docker::containers::State;
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault, Pause, wire};
use zirbana_object_storage::{Endpoint, ObjectStorage, REGION};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::login;

use super::shared_files::{EXPORTED, publish};
use crate::support::checkout::{Checkout, with};
use crate::support::deployment::{Deployment, app, eventually, handover, internet};
use crate::support::machines::Machine;
use crate::support::services::{database_server, recorded_port};
use crate::support::stores::{Answer, Archives, Tenant, archive_store, archive_store_on};
use crate::support::{BUSYBOX, Invocation, Report, WITHIN, interrupt_worker, signal_worker, succeeded, variant};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RECEIPT_RESOLUTION: Duration = Duration::from_secs(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Archived {
    archives: Vec<Archive>,
    #[serde(default)]
    former: Vec<Self>,
}

#[derive(Deserialize)]
struct Rehearsed {
    checked: UnpackedFiles,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct UnpackedFiles {
    files: usize,
    bytes: u64,
    uncovered: usize,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
struct Applied {
    #[serde(flatten)]
    review: Restoration,
    retained: Vec<FormerData>,
    #[serde(default)]
    verified: BTreeMap<String, VerifiedRestore>,
}

#[derive(Debug, Deserialize)]
struct GivenUp {
    outcomes: Vec<DataOutcome>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn serving() -> Value { json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } }) }

fn keeper(mounts: &Value) -> Value { json!({ "id": "container:store", "image": BUSYBOX, "command": ["sleep", "infinity"], "mounts": mounts, "keep": { "stop": { "signal": "KILL" } } }) }

pub(super) fn archived_at(endpoint: &str) -> Value {
    json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } }, "deletion": { "credential": "ARCHIVE_DELETE" } })
}

pub(super) fn in_an_hour() -> String { (Timestamp::now() + Duration::from_hours(1)).to_string() }

// --- [COMMANDS]

pub(super) async fn finished(mut command: Command, login: [(&str, &str); 2]) -> Result<Output, Box<dyn Error>> { command.envs(internet()).envs(login).within(WITHIN).await }

pub(super) async fn archives(command: Command, login: [(&str, &str); 2]) -> Result<Vec<Archive>, Box<dyn Error>> {
    Ok(read::<Archived>(succeeded(finished(command, login).await?)?.as_bytes())?.archives)
}

async fn give_up(shop: &Deployment, login: [(&str, &str); 2]) -> Result<Vec<RestoreOutcome>, Box<dyn Error>> {
    let ended = finished(shop.engine(&["backup", "restore", "--json", "production", "--withdraw", "--apply"]), login).await?;
    Ok(variant::<GivenUp>(succeeded(ended)?.as_bytes())?.outcomes.into_iter().map(|entry| entry.outcome).collect())
}

fn identities(archives: &[Archive]) -> Vec<Uuid> { archives.iter().map(|archive| archive.id).collect() }

fn announces(uri: &Uri, event: &str) -> bool { uri.path().split_once("/.journal/").and_then(|(_, entry)| entry.split_once('/')).is_some_and(|(_, stated)| stated.starts_with(event)) }

async fn relayed(endpoint: &str, point: &Arc<Failpoint>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<(String, AbortOnDropHandle<io::Result<()>>)> {
    let (address, relay) = wire::http_over_tcp(endpoint.trim_start_matches("http://").parse().map_err(io::Error::other)?, point, is_effect).await?;
    Ok((format!("http://{address}"), relay))
}

// --- [CONTENTS]

pub(super) async fn run_in(machine: &Machine, component: &str, script: &str) -> Result<String, Box<dyn Error>> {
    let (components, subject) = (machine.components().await?, component.parse::<Address>()?);
    let container = components.iter().find_map(|(address, id)| subject.contains(address).then_some(id)).ok_or_else(|| format!("`{component}` is not among what runs: {components:?}"))?;
    let command = ExecConfig { cmd: Some(["sh", "-c", script].map(str::to_owned).into()), ..ExecConfig::default() };
    Ok(String::from_utf8(machine.docker.output(container, command).await?)?.trim().to_owned())
}

async fn write(machine: &Machine, mark: &str) -> Result<(), Box<dyn Error>> { run_in(machine, "container:store", &format!("echo {mark} > /data/mark")).await.map(drop) }

async fn mark(machine: &Machine) -> Result<String, Box<dyn Error>> { run_in(machine, "container:store", "cat /data/mark").await }

async fn object(storage: &ObjectStorage, key: &str) -> Result<Vec<u8>, Box<dyn Error>> { Ok(storage.s3().get_object().bucket("archives").key(key).send().await?.body.collect().await?.to_vec()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_database_returns_to_what_a_lost_upload_had_archived_and_its_later_rows_stay_beside_it() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("returned").await?;
    let [web] = &shop.machines;
    let Archives { endpoint, writer, deletion, .. } = archive_store("archives", false).await?;
    let apps = [("web", json!({})), ("desk", json!({ "protect": true })), ("blog", json!({}))].map(|(name, options)| app(name, &json!({ "db": { "postgres": options } }), &serving()));
    let define = |endpoint: &str| {
        let shared = json!({ "app": "app:desk", "resources": { "db": { "existing": "web_db" } } });
        let server = json!({ "id": "instance:rows", "service": "postgres", "serves": ["app:web", "app:desk", "app:blog"] });
        shop.define(&json!(apps.as_slice()), &json!({ "instances": [server], "overrides": [shared], "backup": archived_at(endpoint) }))
    };
    let rows =
        async |database: &str| -> Result<Vec<String>, Box<dyn Error>> { Ok(sqlx::query_scalar("SELECT word FROM kept ORDER BY word").fetch_all(&mut shop.postgres(web, database).await?).await?) };
    let change = async |sql: &'static str| -> Result<(), Box<dyn Error>> { Ok(sqlx::raw_sql(sql).execute(&mut shop.postgres(web, "web_db").await?).await.map(drop)?) };
    define(&endpoint)?;
    shop.converge().await?;
    change("CREATE TABLE kept AS SELECT 'archived' AS word").await?;
    let state = shop.state().await?;
    let server = database_server(&state)?;
    let (user, password) = server.login("blog_db").ok_or("the neighbor has no login")?;
    let mut neighbor = login(web.forward(recorded_port(server, PORT)?).await?, user, password, "blog_db").await?;
    sqlx::raw_sql("CREATE TABLE kept AS SELECT 'blog' AS word").execute(&mut neighbor).await?;

    let point = Fault::CrashAfter.at(0);
    let (losing, _relay) = relayed(&endpoint, &point, |method, _| *method == Method::PUT).await?;
    define(&losing)?;
    let create = ["backup", "create", "--json", "production", "rows/web_db"];
    let upload = finished(shop.engine(&create), writer);
    assert_matches!(timeout(WITHIN, point.run(upload)).await?, None, "the client is gone while its upload completes");
    define(&endpoint)?;
    let list = async || archives(shop.engine(&["backup", "list", "--json", "production"]), writer).await;
    let lost = list().await?.into_iter().exactly_one()?;
    change("UPDATE kept SET word = 'changed'; INSERT INTO kept VALUES ('current')").await?;
    let created = archives(shop.engine(&create), writer).await?;
    assert_eq!(identities(&list().await?), [identities(&created), vec![lost.id]].concat(), "the new archive, then the one whose reply was lost");
    let id = lost.id.to_string();
    let refused = finished(shop.engine(&["backup", "remove", "production", "rows/web_db", &id, "--apply"]), deletion).await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "an app that only reads the database protects its archives: {refused:?}");

    let (plan, until) = (shop.path("restore.json"), in_an_hour());
    let mut review = shop.engine(&["backup", "restore", "--json", "production", "rows/web_db", &id, "--keep-until", &until, "--out"]);
    review.arg(&plan);
    let running = web.components().await?;
    let (answer, interrupted) = web.changes(async { succeeded(finished(review, writer).await?) }).await?;
    let Restore::Data(reviewed) = variant::<Restore>(answer.as_bytes())? else { return Err(format!("a restore of data: {answer}").into()) };
    let [entry] = reviewed.entries.as_slice() else { return Err(format!("a review of one database: {reviewed:?}").into()) };
    let RestoreSource::Archive { archive, .. } = &entry.source else { return Err(format!("a restore from an archive: {entry:?}").into()) };
    let DataChange::Postgres { objects, .. } = &entry.change else { return Err(format!("a review without the rows it changes: {entry:?}").into()) };
    assert_eq!((archive.id, interrupted, rows("web_db").await?), (lost.id, Vec::new(), vec!["changed".to_owned(), "current".to_owned()]), "a review selects the archive and interrupts nobody");
    assert!(objects.contains(&ObjectDifference { object: "rows of public.kept".into(), archive: json!(1), current: json!(2) }), "{objects:?}");

    let apply = async || -> Result<Applied, Box<dyn Error>> {
        let mut command = shop.elsewhere(&["apply", "--json", "--plan"]);
        command.arg(&plan);
        variant(succeeded(finished(command, writer).await?)?.as_bytes())
    };
    let (applied, events) = web.changes(apply()).await?;
    let restarted = web.components().await?;
    assert_eq!((&applied.review, restarted.keys().collect::<Vec<_>>()), (&*reviewed, running.keys().collect()), "another checkout carries out the review");
    let (apps, servers): (Vec<_>, Vec<_>) = running.iter().zip(&restarted).partition(|((address, _), _)| matches!(address.root(), Segment::App(_)));
    let apps = apps.into_iter().map(|((_, former), (_, next))| handover(&events, former, next)).collect::<Vec<_>>();
    let (stays, replaced) = (Vec::new(), vec!["die", "start"]);
    assert_eq!(apps, [stays, replaced.clone(), replaced], "`blog` runs on. Copies of both apps that use the database go before the exchange, and new ones come after it: {events:?}");
    let kept: String = sqlx::query_scalar("SELECT word FROM kept").fetch_one(&mut neighbor).await?;
    assert_eq!(kept, "blog", "a session of the neighbor goes on through the exchange beside it");
    assert!(servers.iter().all(|(former, next)| former == next), "no server is made again: {servers:?}");
    assert_eq!(
        (applied.verified.values().map(|copy| copy.rows).collect::<Vec<_>>(), rows("web_db").await?),
        (vec![1], vec!["archived".to_owned()]),
        "the rows of the archive, counted before the exchange"
    );

    change("INSERT INTO kept VALUES ('after')").await?;
    let (repeated, events) = web.changes(apply()).await?;
    assert_eq!((repeated, events, rows("web_db").await?), (applied.clone(), Vec::new(), vec!["after".to_owned(), "archived".to_owned()]), "a repeated restore changes nothing");
    let refused = finished(shop.engine(&["backup", "forget", "production", &reviewed.id.to_string(), "--apply"]), writer).await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "the former rows stay until {until}: {refused:?}");
    let former = applied.retained.into_iter().exactly_one()?;
    let mut server = shop.postgres(web, "postgres").await?;
    let is_open: bool = sqlx::query_scalar("SELECT datconnlimit <> 0 FROM pg_database WHERE datname = $1").bind(&former.location).fetch_one(&mut server).await?;
    assert!(!is_open, "somebody can still write to the rows the restore replaced: {former:?}");
    let copy = format!(r#"CREATE DATABASE inspection TEMPLATE "{}""#, former.location);
    sqlx::raw_sql(AssertSqlSafe(copy)).execute(&mut server).await?;
    assert_eq!((former.data.to_string().as_str(), rows("inspection").await?), ("rows/web_db", vec!["changed".to_owned(), "current".to_owned()]), "what the restore replaced");
    Ok(())
}

#[tokio::test]
async fn copies_on_a_machine_without_the_data_go_for_a_restore_and_start_on_the_restored_rows() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "app:web/process:serve";
    let shop = Deployment::on("everywhere", ["web", "edge"]).await?;
    let [web, edge] = &shop.machines;
    let Archives { endpoint, writer, .. } = archive_store("archives", false).await?;
    let environment = json!({
        "networks": shop.networks(),
        "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:web"] }],
        "place": [{ "workload": "instance:rows", "on": "machine:web" }, { "workload": SERVE, "on": ["machine:web", "machine:edge"], "replicas": 2 }],
        "backup": archived_at(&endpoint)
    });
    shop.define(&json!([app("web", &json!({ "db": { "postgres": {} } }), &serving())]), &environment)?;
    shop.converge().await?;
    let rows = async || -> Result<i64, Box<dyn Error>> { Ok(sqlx::query_scalar("SELECT count(*) FROM kept").fetch_one(&mut shop.postgres(web, "web_db").await?).await?) };
    let change = async |sql: &'static str| -> Result<(), Box<dyn Error>> { Ok(sqlx::raw_sql(sql).execute(&mut shop.postgres(web, "web_db").await?).await.map(drop)?) };
    change("CREATE TABLE kept AS SELECT 'archived' AS word").await?;
    succeeded(finished(shop.engine(&["backup", "create", "production"]), writer).await?)?;
    change("INSERT INTO kept VALUES ('later')").await?;

    let process = SERVE.parse::<Address>()?;
    let copy = async |machine: &Machine| -> Result<String, Box<dyn Error>> {
        let components = machine.components().await?;
        let mut copies = components.iter().filter(|(address, _)| process.contains(address));
        let (Some((_, id)), None) = (copies.next(), copies.next()) else { return Err(format!("one copy on {}: {components:?}", machine.name()).into()) };
        Ok(id.clone())
    };
    let (former_here, former_there) = (copy(web).await?, copy(edge).await?);
    let restore = finished(shop.engine(&["backup", "restore", "production", "--keep-until", &in_an_hour(), "--apply"]), writer);
    let ((_, there), here) = Box::pin(web.changes(Box::pin(edge.changes(async { succeeded(restore.await?) })))).await?;
    let turns = [handover(&here, &former_here, &copy(web).await?), handover(&there, &former_there, &copy(edge).await?)];
    assert_eq!((turns, rows().await?), ([["die", "start"]; 2].map(Vec::from), 1), "each machine gives its copy up and gets a new one: {here:?}, {there:?}");
    let state = shop.state().await?;
    assert!(state.replicas.get(&process).is_some_and(|replicas| replicas.serving().count() == 2), "the state names both copies: {:?}", state.replicas);
    Ok(())
}

#[tokio::test]
async fn an_archive_loads_and_a_server_starts_on_a_machine_without_the_image_while_its_publisher_is_out_of_reach() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::on("kept-image", ["web", "spare"]).await?;
    let ([web, spare], registry, published) = (&shop.machines, Service::registry(None)?, ServiceEngine::Postgres.image());
    let stored = shop.network.join(&registry.container)?;
    let host = format!("{}:{}", stored.address, registry.port);
    let Archives { endpoint, writer, .. } = archive_store("archives", false).await?;
    let define = |homes: &[(&str, &str)]| {
        let apps = homes.iter().map(|(name, _)| app(name, &json!({ "db": { "postgres": {} } }), &serving())).collect_vec();
        let instances = homes.iter().map(|(name, _)| json!({ "id": format!("instance:{name}"), "service": "postgres", "serves": [format!("app:{name}")] })).collect_vec();
        let placed = |(name, on): &(&str, &str)| [format!("instance:{name}"), format!("app:{name}/process:serve")].map(|workload| json!({ "workload": workload, "on": format!("machine:{on}") }));
        let place = homes.iter().flat_map(placed).collect_vec();
        let environment = json!({ "registry": format!("{host}/apps"), "networks": shop.networks(), "instances": instances, "place": place, "backup": archived_at(&endpoint) });
        shop.define_in(&json!({ "registries": { host.as_str(): "http" } }), &json!(apps), &environment)
    };
    define(&[("web", "web")])?;
    shop.converge().await?;
    sqlx::raw_sql("CREATE TABLE kept AS SELECT 'archived' AS word").execute(&mut shop.postgres(web, "web_db").await?).await?;
    let archive = archives(shop.engine(&["backup", "create", "--json", "production"]), writer).await?.into_iter().exactly_one()?;

    let (digest, subject) = (published.digest.to_string(), archive.subject.to_string());
    let report = read::<ImageReport>(succeeded(finished(shop.engine(&["images", "--json"]), writer).await?)?.as_bytes())?;
    let (needed, absent): (Vec<_>, Vec<_>) = report.repositories.into_iter().map(|repository| (repository.needed, repository.absent)).unzip();
    let (_, needs) = needed.into_iter().flatten().filter(|(image, _)| image.ends_with(&digest)).exactly_one().map_err(|other| format!("{} images {digest}", other.count()))?;
    let subjects = needs.iter().filter_map(|need| match &need.reason {
        ImageReason::Archive { subject, .. } => Some(subject.as_str()),
        ImageReason::Definition | ImageReason::Release(_) | ImageReason::Plan { .. } => None,
    });
    let subjects = subjects.collect_vec();
    assert_eq!((absent.iter().all(BTreeSet::is_empty), subjects), (true, vec![subject.as_str()]), "the registry of the environment has the image, for its archives alone: {needs:?}");

    spare.exec(&["sh", "-c", r#"echo "0.0.0.0 $0" >>/etc/hosts"#, published.reference.registry()])?;
    spare.exec(&["docker", "image", "rm", "--force", &digest])?;
    let pulled = spare.exec(&["docker", "pull", "--quiet", &published.to_string()]);
    assert!(pulled.is_err(), "the publisher still answers this machine: {pulled:?}");
    let test = shop.engine(&["backup", "test", "--json", "production", "web/web_db", &archive.id.to_string(), "--machine", "machine:spare"]);
    let tested = read::<Value>(succeeded(finished(test, writer).await?)?.as_bytes())?;
    assert_eq!(tested.pointer("/checked/restored/rows"), Some(&json!(1)), "{tested}");

    spare.exec(&["docker", "image", "rm", "--force", &digest])?;
    define(&[("web", "web"), ("desk", "spare")])?;
    shop.converge().await?;
    let running = spare.components().await?.into_keys().map(|address| address.to_string()).collect_vec();
    assert!(running.iter().any(|address| address.starts_with("instance:desk")), "a server starts there from the copy: {running:?}");
    Ok(())
}

#[tokio::test]
async fn programs_on_two_machines_stand_still_until_the_files_they_share_are_captured_and_then_go_on() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "app:web/process:serve";
    const COUNT: &str = "cd /data && dd if=/dev/urandom of=$HOSTNAME.padding bs=1M count=64 && count=0
        while :; do count=$((count + 1)); for file in first last; do echo $count >$HOSTNAME.new && mv $HOSTNAME.new $HOSTNAME.$file; done; done";
    let shop = Deployment::on("moment", ["web", "edge", "files"]).await?;
    let [web, edge, files] = &shop.machines;
    files.export(EXPORTED)?;
    let Archives { storage, endpoint, writer, .. } = archive_store("archives", false).await?;
    let counting = json!({ "serve": { "entry": ["sh", "-c", COUNT], "mounts": { "/data": "volume:uploads" }, "keep": { "stop": { "signal": "KILL" } } } });
    let environment = json!({
        "sharedFilesystems": [{ "id": "shared-filesystem:media", "source": { "nfsExport": { "location": format!("{}:{EXPORTED}", files.address()) } } }],
        "volumes": [{ "id": "volume:uploads", "storage": "shared-filesystem:media", "access": "shared" }],
        "place": [{ "workload": SERVE, "on": ["machine:web", "machine:edge"], "replicas": 2 }],
        "backup": archived_at(&endpoint)
    });
    shop.define(&json!([app("web", &json!({}), &counting)]), &environment)?;
    shop.converge().await?;
    let reached = async || -> Result<u64, Box<dyn Error>> {
        let count = async |machine: &Machine| -> Result<u64, Box<dyn Error>> { Ok(run_in(machine, SERVE, "cat /data/$HOSTNAME.last").await?.parse()?) };
        Ok(count(web).await? + count(edge).await?)
    };
    eventually(&reached).await?;
    let running = [web.components().await?, edge.components().await?];

    let created = archives(shop.engine(&["backup", "create", "--json", "production", "volume:uploads"]), writer).await?;
    let archive = created.iter().exactly_one().map_err(|_| "one volume has one archive")?;
    let repository = Repository::new(Store::s3(storage, "archives".to_owned()), &format!("{}/production/backups/", shop.backend));
    let (file, unpacked) = (repository.download(archive, NamedTempFile::new()?).await?, TempDir::new()?);
    succeeded(Command::new("tar").arg("-xf").arg(file.path()).arg("-C").arg(unpacked.path()).output().await?)?;
    let written = |kind: &str| -> Result<Vec<u64>, Box<dyn Error>> {
        let files = fs_err::read_dir(unpacked.path())?.map_ok(|entry| entry.path()).collect::<Result<BTreeSet<_>, _>>()?;
        files.iter().filter(|path| path.extension().is_some_and(|extension| extension == kind)).map(|path| Ok(fs_err::read_to_string(path)?.trim().parse()?)).collect()
    };
    let (first, last) = (written("first")?, written("last")?);
    let steps = first.iter().zip(&last).map(|(first, last)| first.checked_sub(*last)).collect::<Vec<_>>();
    assert!(steps.len() == 2 && steps.iter().all(|step| matches!(step, Some(0 | 1))), "the files of a program are from one moment: {first:?} and {last:?}");

    let captured = last.iter().sum::<u64>();
    eventually(async || Ok((reached().await? > captured).ok_or("the programs stand still after their files were captured")?)).await?;
    assert_eq!([web.components().await?, edge.components().await?], running, "nobody is started again for an archive");
    Ok(())
}

#[tokio::test]
async fn a_leader_stopped_while_it_captures_shared_files_wakes_their_program_and_archives_them_once_it_leads_again() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "app:web/process:serve";
    const VOLUMES: [&str; 2] = ["volume:media", "volume:papers"];
    let mut shop = Deployment::on("led", ["web", "files"]).await?.with_shared_state().await?;
    let Archives { storage, endpoint, writer, joined: _joined, .. } = archive_store_on(&shop.network, "archives").await?;
    shop.author.credentials.extend(writer.map(|(name, value)| (name.to_owned(), value.to_owned())));
    let [web, files] = &shop.machines;
    files.export(EXPORTED)?;
    let [media, papers] = VOLUMES;
    let serve = json!({ "serve": { "entry": ["sleep", "infinity"], "mounts": { "/media": media, "/papers": papers }, "keep": { "stop": { "signal": "KILL" } } } });
    let environment = json!({
        "sharedFilesystems": [{ "id": "shared-filesystem:files", "source": { "nfsExport": { "location": format!("{}:{EXPORTED}", files.address()) } } }],
        "volumes": VOLUMES.map(|volume| json!({ "id": volume, "storage": "shared-filesystem:files", "access": "shared" })).as_slice(),
        "place": [{ "workload": SERVE, "on": "machine:web" }],
        "backup": {
            "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } },
            "schedule": { "every": "1d", "keep": "30d" }
        }
    });
    shop.define(&json!([app("web", &json!({}), &serve)]), &environment)?;
    shop.converge().await?;
    run_in(web, SERVE, "echo written >/media/word && echo written >/papers/word").await?;
    let repository = Repository::new(Store::s3(storage, "archives".to_owned()), &format!("{}/production/backups/", shop.backend));
    let archived = async || -> Result<BTreeSet<String>, Box<dyn Error>> { Ok(repository.list(None, Versions::Current).await?.archives.into_iter().map(|archive| archive.subject.service).collect()) };

    let pause = Pause::before(0);
    let interception = web.intercept(&pause.point, |method, uri| *method == Method::POST && uri.path().ends_with("/pause"))?;
    shop.install_controller(web).await?;
    let held = timeout(WITHIN, pause.during(pending::<()>())).await?.map_err(|unreached| unreached.to_string())?;
    shop.stop_controller(web, || held.resume()).await?;
    drop(interception);
    let before = archived().await?;
    assert!(before.len() < VOLUMES.len(), "the leader begins no other volume once it has to stop, and it has archived {before:?}\n{}", shop.controller_journals());
    eventually(async || run_in(web, SERVE, "cat /media/word").await).await?;

    web.exec(&["systemctl", "start", &shop.controller_unit()])?;
    let whole = async || {
        let archived = archived().await?;
        Ok(archived.iter().eq(VOLUMES).ok_or_else(|| format!("{archived:?} have an archive, and not each volume"))?)
    };
    eventually(whole).await.map_err(|error| format!("{error}\n{}", shop.controller_journals()))?;
    eventually(async || run_in(web, SERVE, "cat /papers/word").await).await?;
    Ok(())
}

#[tokio::test]
async fn a_program_stands_still_for_each_shared_volume_it_writes_to_and_a_pause_by_somebody_else_is_waited_for_or_named() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "app:web/process:serve";
    const VOLUMES: [&str; 2] = ["volume:media", "volume:papers"];
    const COUNT: &str = "count=0
        while :; do count=$((count + 1)); for file in first last; do for folder in /media /papers; do echo $count >$folder/new && mv $folder/new $folder/$file; done; done; done";
    const OVERLAP: Duration = Duration::from_secs(15);
    let shop = Deployment::on("turns", ["web", "files"]).await?;
    let [web, files] = &shop.machines;
    files.export(EXPORTED)?;
    let Archives { storage, endpoint, writer, .. } = archive_store("archives", false).await?;
    let [media, papers] = VOLUMES;
    let counting = json!({ "serve": { "entry": ["sh", "-c", COUNT], "mounts": { "/media": media, "/papers": papers }, "keep": { "stop": { "signal": "KILL" } } } });
    let environment = json!({
        "sharedFilesystems": [{ "id": "shared-filesystem:files", "source": { "nfsExport": { "location": format!("{}:{EXPORTED}", files.address()) } } }],
        "volumes": VOLUMES.map(|volume| json!({ "id": volume, "storage": "shared-filesystem:files", "access": "shared" })).as_slice(),
        "place": [{ "workload": SERVE, "on": "machine:web" }],
        "backup": archived_at(&endpoint)
    });
    shop.define(&json!([app("web", &json!({}), &counting)]), &environment)?;
    shop.converge().await?;
    eventually(async || run_in(web, SERVE, "cat /media/last /papers/last").await).await?;
    let (process, running) = (SERVE.parse::<Address>()?, web.components().await?);
    let program = running.iter().find_map(|(address, id)| process.contains(address).then_some(id)).ok_or_else(|| format!("nobody writes to the volumes: {running:?}"))?;
    let state = async || Ok::<_, Box<dyn Error>>(web.docker.container(program).await?.map(|held| held.state));
    let paused = async || Ok::<_, Box<dyn Error>>((state().await? == Some(State::Paused)).ok_or("the program runs")?);
    let create = |volumes: &[&str]| finished(shop.engine(&[&["backup", "create", "--json", "production"][..], volumes].concat()), writer);
    let turns = |events: &[String]| {
        let own = events.iter().filter_map(|event| event.split_once(' ')).filter(|(_, held)| held.starts_with(program.as_str()));
        own.map(|(action, _)| action.to_owned()).collect_vec()
    };

    let first = Pause::before(0);
    let archiving = async {
        let _interception = web.intercept(&first.point, |method, uri| *method == Method::POST && uri.path().ends_with("/pause"))?;
        let mut creating = pin!(create(&[]));
        let held = timeout(WITHIN, first.during(creating.as_mut())).await??;
        drop(timeout(OVERLAP, eventually(&paused)).await);
        held.resume();
        Ok::<_, Box<dyn Error>>(read::<Archived>(succeeded(creating.await?)?.as_bytes())?.archives)
    };
    let (created, events) = web.changes(archiving).await?;
    assert_eq!(turns(&events), ["pause", "unpause", "pause", "unpause"], "no volume is read in the pause of another one: {events:?}");
    let repository = Repository::new(Store::s3(storage, "archives".to_owned()), &format!("{}/production/backups/", shop.backend));
    let mut steps = BTreeMap::new();
    for archive in &created {
        let (file, unpacked) = (repository.download(archive, NamedTempFile::new()?).await?, TempDir::new()?);
        succeeded(Command::new("tar").arg("-xf").arg(file.path()).arg("-C").arg(unpacked.path()).output().await?)?;
        let [first, last] = ["first", "last"].try_map(|file| Ok::<_, Box<dyn Error>>(fs_err::read_to_string(unpacked.path().join(file))?.trim().parse::<u64>()?))?;
        steps.insert(archive.subject.service.as_str(), first.checked_sub(last));
    }
    assert!(steps.keys().eq(&VOLUMES) && steps.values().all(|step| matches!(step, Some(0 | 1))), "both volumes are in the archive, each as it was at one moment: {steps:?}");

    let first = Pause::before(0);
    let archiving = async {
        let _interception = web.intercept(&first.point, |method, uri| *method == Method::POST && uri.path().ends_with("/pause"))?;
        let mut creating = pin!(create(&[media]));
        let held = timeout(WITHIN, first.during(creating.as_mut())).await??;
        let overlapping = async { eventually(paused).await.map(|()| held.resume()) };
        let (beside, overlapped) = tokio::join!(create(&[papers]), overlapping);
        overlapped?;
        succeeded(beside?)?;
        succeeded(creating.await?)
    };
    let (_, events) = web.changes(archiving).await?;
    assert_eq!(turns(&events), ["pause", "unpause", "pause", "unpause"], "two commands that both saw the program running do not share a pause: {events:?}");

    web.docker.api().pause_container(program).await?;
    let mut waiting = pin!(create(&[media]));
    let ended = timeout(OVERLAP, waiting.as_mut()).await;
    assert!(ended.is_err(), "the program could go on at any moment, and the backup does not wait for that: {ended:?}");
    web.docker.api().unpause_container(program).await?;
    succeeded(waiting.await?)?;

    web.docker.api().pause_container(program).await?;
    let refused = create(&[media]).await?;
    let is_named = String::from_utf8_lossy(&[refused.stdout.as_slice(), &refused.stderr].concat()).contains("stay paused");
    assert_eq!((ExitCode::try_from(refused.status), is_named, state().await?), (Ok(ExitCode::DataErr), true, Some(State::Paused)), "who paused the program decides when it goes on: {refused:?}");
    Ok(())
}

#[tokio::test]
async fn a_version_that_nobody_kept_comes_back_from_its_archive_under_its_name() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "app:web/process:serve";
    let shop = Deployment::on("version", ["web", "files"]).await?;
    let [web, files] = &shop.machines;
    files.export(EXPORTED)?;
    let Archives { endpoint, writer, .. } = archive_store("archives", false).await?;
    let reader = json!({ "serve": { "entry": ["sleep", "infinity"], "mounts": { "/data": "volume:dataset" }, "keep": { "stop": { "signal": "KILL" } } } });
    let environment = json!({
        "sharedFilesystems": [{ "id": "shared-filesystem:media", "source": { "nfsExport": { "location": format!("{}:{EXPORTED}", files.address()) } } }],
        "volumes": [{ "id": "volume:dataset", "storage": "shared-filesystem:media", "access": { "versions": { "keep": "1s" } } }],
        "place": [{ "workload": SERVE, "on": "machine:web" }],
        "backup": archived_at(&endpoint)
    });
    shop.define(&json!([app("web", &json!({}), &reader)]), &environment)?;
    shop.converge().await?;
    let selected = async || -> Result<(String, usize), Box<dyn Error>> {
        let Listing { versions, .. } = shop.answer(&["volume", "versions", "production", "volume:dataset"]).await?;
        let selected = versions.iter().find(|(_, version)| version.selected).map(|(id, _)| id.to_string());
        Ok((selected.ok_or("no version is selected")?, versions.len()))
    };

    publish(&shop, "one").await?;
    let (first, _) = selected().await?;
    let created = archives(shop.engine(&["backup", "create", "--json", "production", "volume:dataset"]), writer).await?;
    assert_eq!(created.len(), 1, "the selected version has one archive: {created:?}");
    publish(&shop, "two").await?;
    let (second, _) = selected().await?;
    eventually(async || {
        succeeded(timeout(WITHIN, shop.engine(&["volume", "select", "production", "volume:dataset", &second, "--apply"]).output()).await??)?;
        let left = selected().await?;
        Ok((left == (second.clone(), 1)).ok_or_else(|| format!("the first version is still there after the second that `keep` gives it: {left:?}"))?)
    })
    .await?;

    let refused = finished(shop.engine(&["backup", "restore", "production", "volume:dataset", "--keep-until", &in_an_hour(), "--apply"]), writer).await?;
    let names_the_way_back = String::from_utf8_lossy(&refused.stderr).contains("archive:UUID");
    assert_eq!((refused.status.success(), names_the_way_back), (false, true), "a restore never changes the files of a published version: {refused:?}");
    succeeded(finished(shop.engine(&["volume", "publish", "production", "volume:dataset", "archive:latest", "--apply"]), writer).await?)?;
    assert_eq!((selected().await?, run_in(web, SERVE, "cat /data/first").await?), ((first, 2), "one".to_owned()), "the version of the archive, and who reads it");
    Ok(())
}

#[tokio::test]
async fn every_kind_of_data_comes_back_whole_and_a_checkout_gets_only_what_the_app_lets_out() -> Result<(), Box<dyn Error>> {
    const KINDS: [&str; 3] = ["app:web/bucket:files", "app:web/database:db", "app:web/kv:cart"];
    const SANITIZED: &str = "UPDATE kept SET mark = 'sanitized';";
    let [files, _, cart] = KINDS;
    let shop = Deployment::start("kinds").await?;
    let [web] = &shop.machines;
    let Archives { storage, endpoint, writer, .. } = archive_store("archives", false).await?;
    let copied = json!({
        "db": { "postgres": { "copies": { "sanitize": "sanitize" } } },
        "cart": { "kv": { "copies": { "omit": ["session:*"] } } },
        "files": { "bucket": { "copies": { "omit": ["exports/*"] } } },
        "ledger": { "postgres": {} },
    });
    fs_err::create_dir(shop.root.path().join("sanitize"))?;
    fs_err::write(shop.root.path().join("sanitize/kept.sql"), SANITIZED)?;
    let app = app("web", &with(Tenant::resources(&json!({})), &copied), &serving());
    shop.define(&json!([app]), &json!({ "backup": archived_at(&endpoint) }))?;
    shop.converge().await?;
    let data = Tenant::recorded(&shop.state().await?, "web")?.through(web).await?;
    let held = |mark: &str| [(); 3].map(|()| Answer::Holds(mark.to_owned()));
    data.write("archived").await?;
    data.set("session:1", "signed in").await?;
    let (objects, bucket) = (data.files.storage(), data.files.name());
    let export = async |author: &str| objects.s3().put_object().bucket(bucket).key("exports/all").metadata("author", author).body(ByteStream::from_static(b"everything")).send().await;
    export("archived").await?;

    let captured = archives(shop.engine(&["backup", "create", "--json", "production"]), writer).await?;
    assert_eq!(captured.len(), 4, "each resource has an archive of its own: {captured:?}");
    data.write("later").await?;
    export("later").await?;
    let until = in_an_hour();
    succeeded(finished(shop.engine(&["backup", "restore", "production", "--keep-until", &until, "--apply"]), writer).await?)?;
    let ([rows, carts, _], [.., later]) = (held("archived"), held("later"));
    assert_eq!(data.read().await?, [rows, carts, later], "without a selection, databases and keys return together and files stay");

    let restore = ["backup", "restore", "production", files, "--keep-until", &until];
    let plan = shop.path("files.json");
    let mut review = shop.engine(&restore);
    review.arg("--out").arg(&plan);
    succeeded(finished(review, writer).await?)?;
    let tag = Tag::builder().key("editor").value("intervening").build()?;
    objects.s3().put_object_tagging().bucket(bucket).key("kept").tagging(Tagging::builder().tag_set(tag.clone()).build()?).send().await?;
    let mut stale = shop.elsewhere(&["apply", "--plan"]);
    stale.arg(&plan);
    let (refused, events) = web.changes(finished(stale, writer)).await?;
    let tags = objects.s3().get_object_tagging().bucket(bucket).key("kept").send().await?;
    let unchanged = (Ok(ExitCode::DataErr), Vec::new(), core::slice::from_ref(&tag));
    assert_eq!((ExitCode::try_from(refused.status), events, tags.tag_set()), unchanged, "a tag nobody reviewed keeps the bucket and its app as they are: {refused:?}");
    succeeded(finished(shop.engine(&[&restore[..], &["--apply"]].concat()), writer).await?)?;
    let exported = objects.s3().head_object().bucket(bucket).key("exports/all").send().await?;
    let author = exported.metadata().and_then(|metadata| metadata.get("author")).map(String::as_str);
    assert_eq!((data.read().await?, author), (held("archived"), Some("archived")), "objects return with what is said about them");

    let sanitized = archives(shop.engine(&["backup", "create", "--sanitized", "--json", "production"]), writer).await?;
    let sources = sanitized.iter().map(|archive| archive.subject.service.as_str()).collect::<BTreeSet<_>>();
    assert_eq!(sources, BTreeSet::from(KINDS), "nobody said what the ledger lets out");
    let repository = Repository::new(Store::s3(storage, "archives".to_owned()), &format!("{}/production/sanitized/", shop.backend));
    let holds = async |kind: &str, words: [&str; 2]| -> Result<[bool; 2], Box<dyn Error>> {
        let archive = sanitized.iter().filter(|archive| archive.subject.service == kind).exactly_one().map_err(|archives| format!("{} sanitized archives of {kind}", archives.count()))?;
        let contents = fs_err::read(repository.download(archive, NamedTempFile::new()?).await?.path())?;
        Ok(words.map(|word| contents.windows(word.len()).any(|window| window == word.as_bytes())))
    };
    assert_eq!([holds(cart, ["kept", "session:1"]).await?, holds(files, ["kept", "exports/all"]).await?], [[true, false]; 2], "carts and files, without sessions and exports");

    let checkout = Checkout::of_backend(shop.backend.clone()).await?;
    checkout.write("sanitize/kept.sql", SANITIZED)?;
    checkout.define(&json!({ "apps": [app], "environments": [{ "id": "environment:production", "backup": archived_at(&endpoint) }] }))?;
    let _session = checkout.session_process().await?;
    let answer = succeeded(finished(checkout.engine(&["copy", "production", "--json"]), writer).await?)?;
    assert_eq!(read::<Copied>(answer.as_bytes())?.empty, BTreeSet::from(["app:web/database:ledger".parse()?]), "the developer hears what they do not get");
    let up = checkout.up().await?;
    let branch = Tenant::recorded(&checkout.state().await?, "web")?;
    let [_, carts, stored] = held("archived");
    assert_eq!(branch.read().await?, [Answer::Holds("sanitized".to_owned()), carts, stored], "the app of the checkout reads changed rows, and carts and files as they were");
    branch.write("developed").await?;
    assert_eq!([branch.read().await?, data.read().await?], [held("developed"), held("archived")], "nothing the developer writes reaches production");
    up.interrupted().await
}

#[tokio::test]
async fn a_restore_shares_its_volume_with_no_other_command_and_hands_it_back_when_it_fails() -> Result<(), Box<dyn Error>> {
    const FILES: &str = "volume:files";
    let shop = Deployment::start("handed-back").await?;
    let [web] = &shop.machines;
    let Archives { storage, endpoint, writer, .. } = archive_store("archives", false).await?;
    let define = |endpoint: &str| shop.define(&json!([]), &json!({ "containers": [keeper(&json!({ "/data": FILES }))], "volumes": [{ "id": FILES }], "backup": archived_at(endpoint) }));
    let create = || shop.engine(&["backup", "create", "--json", "production", FILES]);
    let until = in_an_hour();
    let restore = |archive: Uuid| shop.engine(&["backup", "restore", "--json", "production", FILES, &archive.to_string(), "--keep-until", &until]);
    let apply = async |archive: Uuid| {
        let mut command = restore(archive);
        command.arg("--apply");
        finished(command, writer).await
    };
    define(&endpoint)?;
    shop.converge().await?;
    write(web, "archived").await?;
    let archive = archives(create(), writer).await?.into_iter().exactly_one()?;
    let rehearsing = shop.engine(&["backup", "test", "--json", "production", FILES, &archive.id.to_string(), "--machine", "machine:web"]);
    let rehearsed = read::<Rehearsed>(succeeded(finished(rehearsing, writer).await?)?.as_bytes())?.checked;
    let bytes = u64::try_from("archived\n".len())?;
    assert_eq!(rehearsed, UnpackedFiles { files: 1, bytes, uncovered: 0 }, "the archive holds the one file, and it came back");
    write(web, "current").await?;

    let running = web.components().await?;
    let container = running.values().exactly_one().map_err(|_| format!("one container writes the files: {running:?}"))?;
    web.docker.api().pause_container(container).await?;
    let (paused, events) = web.changes(apply(archive.id)).await?;
    web.docker.api().unpause_container(container).await?;
    assert_eq!((ExitCode::try_from(paused.status), events), (Ok(ExitCode::DataErr), Vec::new()), "somebody paused the writer for a reason of their own: {paused:?}");

    let upload = Pause::before(0);
    let (slow, _uploads) = relayed(&endpoint, &upload.point, |method, uri| *method == Method::PUT && !uri.path().contains("/.journal/")).await?;
    define(&slow)?;
    let mut creating = pin!(finished(create(), writer));
    let uploading = timeout(WITHIN, upload.during(creating.as_mut())).await??;
    let (beside, events) = web.changes(apply(archive.id)).await?;
    uploading.resume();
    succeeded(creating.await?)?;
    assert_eq!((ExitCode::try_from(beside.status), events, mark(web).await?.as_str()), (Ok(ExitCode::TempFail), Vec::new(), "current"), "a restore beside a backup of the same files: {beside:?}");

    let saving = Pause::before(0);
    let (slow, _reservations) = relayed(&endpoint, &saving.point, |method, uri| *method == Method::PUT && announces(uri, "reservation/archive/")).await?;
    define(&slow)?;
    let plan = shop.path("files.json");
    let mut review = restore(archive.id);
    review.arg("--out").arg(&plan);
    let planned = succeeded(finished(review, writer).await?)?;
    let Restore::Data(reviewed) = variant::<Restore>(planned.as_bytes())? else { return Err(format!("a restore of data: {planned}").into()) };
    let spaces = reviewed.entries.iter().map(|entry| entry.space.map(|space| (space.bytes, space.available.is_some()))).collect::<Vec<_>>();
    assert_eq!(spaces, [Some((bytes, true))], "the plan says what the files need and that it read the room they have");
    let replay = || {
        let mut command = shop.elsewhere(&["apply", "--plan"]);
        command.arg(&plan);
        finished(command, writer)
    };
    let mut restoring = pin!(replay());
    let stopped = timeout(WITHIN, saving.during(restoring.as_mut())).await??;
    let (backup, release) = tokio::join!(finished(create(), writer), finished(shop.engine(&["apply", "production"]), writer));
    let beside = [backup?, release?];
    let refused = beside.each_ref().map(|output| ExitCode::try_from(output.status));
    assert_eq!((refused, web.components().await?), ([Ok(ExitCode::TempFail), Ok(ExitCode::TempFail)], BTreeMap::new()), "nothing archives half a restore or starts its writers: {beside:?}");
    let repository = Repository::new(Store::s3(storage, "archives".to_owned()), &format!("{}/production/backups/", shop.backend));
    let refused = repository.remove(&archive.subject, &ArchiveId::from(&archive)).await;
    let Err(RepositoryError::Archive { problem: Problem::Needed(Need::Reserved { request }), .. }) = refused else {
        return Err(format!("removing an archive under restoration returned {refused:?}").into());
    };
    repository.release(&archive.subject, request).await?;
    stopped.resume();
    let failed = restoring.await?;
    assert_eq!((ExitCode::try_from(failed.status), web.components().await?, mark(web).await?.as_str()), (Ok(ExitCode::TempFail), running, "current"), "the writer has its files back: {failed:?}");

    write(web, "later").await?;
    let (stale, events) = web.changes(replay()).await?;
    assert_eq!(
        (ExitCode::try_from(stale.status), events, mark(web).await?.as_str()),
        (Ok(ExitCode::DataErr), Vec::new(), "later"),
        "the plan saved the files as they were before the writer went on: {stale:?}"
    );
    let restored = variant::<Applied>(succeeded(apply(archive.id).await?)?.as_bytes())?;
    assert_eq!(mark(web).await?, "archived");
    let former = restored.review.entries.iter().flat_map(|entry| &entry.former_archives).exactly_one().map_err(|former| format!("{} archives of the replaced files", former.count()))?;
    succeeded(apply(former.id).await?)?;
    assert_eq!(mark(web).await?, "later", "what a restore replaced can return");
    Ok(())
}

#[tokio::test]
async fn a_killed_restore_is_given_up_in_any_stage_and_half_written_files_wait_for_another() -> Result<(), Box<dyn Error>> {
    const FILES: &str = "volume:files";
    let shop = Deployment::start("given-up").await?;
    let [web] = &shop.machines;
    let Archives { endpoint, writer, .. } = archive_store("archives", false).await?;
    let define = |endpoint: &str| shop.define(&json!([]), &json!({ "containers": [keeper(&json!({ "/data": FILES }))], "volumes": [{ "id": FILES }], "backup": archived_at(endpoint) }));
    define(&endpoint)?;
    shop.converge().await?;
    write(web, "archived").await?;
    let archive = archives(shop.engine(&["backup", "create", "--json", "production", FILES]), writer).await?.into_iter().exactly_one()?;
    write(web, "current").await?;
    let (running, until, id) = (web.components().await?, in_an_hour(), archive.id.to_string());
    let restore = || {
        let mut command = shop.engine(&["backup", "restore", "production", FILES, &id, "--keep-until", &until, "--apply"]);
        command.envs(internet()).envs(writer);
        command
    };

    let uploads: [(&str, fn(&Method, &Uri) -> bool); 3] = [
        ("reserves the archive", |method, uri| *method == Method::PUT && announces(uri, "reservation/")),
        ("saves the files it replaces", |method, uri| *method == Method::PUT && !uri.path().contains("/.journal/")),
        ("reserves what it saved", |method, uri| *method == Method::PUT && announces(uri, "reservation/archive/")),
    ];
    for (stage, is_effect) in uploads {
        let point = Fault::CrashAfter.at(0);
        let (losing, _requests) = relayed(&endpoint, &point, is_effect).await?;
        define(&losing)?;
        assert!(interrupt_worker(&point, &mut restore(), Signal::KILL).await?, "a restore dies while it {stage}");
        define(&endpoint)?;
        assert_eq!((give_up(&shop, writer).await?, web.components().await?, mark(web).await?.as_str()), (vec![RestoreOutcome::Undone], running.clone(), "current"), "given up while it {stage}");
    }

    let point = Fault::CrashAfter.at(0);
    {
        let _interception = web.intercept(&point, |method, uri| *method == Method::PUT && uri.path().ends_with("/archive"))?;
        assert!(interrupt_worker(&point, &mut restore(), Signal::KILL).await?, "a restore dies while it writes the files")
    };
    let refused = finished(shop.engine(&["apply", "production"]), writer).await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "nothing starts beside half a restore: {refused:?}");
    assert_eq!((give_up(&shop, writer).await?, web.components().await?), (vec![RestoreOutcome::Lost], BTreeMap::new()), "the writer stays away from files nobody finished");
    let held = Report::read(&finished(shop.engine(&["apply", "--json", "production"]), writer).await?)?;
    assert_eq!(
        (held.failures.as_slice(), held.withheld.contains_key("container:store"), web.components().await?),
        ([].as_slice(), true, BTreeMap::new()),
        "an apply says that the writer waits, and leaves it stopped as well: {held:?}"
    );
    succeeded(finished(shop.engine(&["backup", "restore", "production", "--keep-until", &until, "--apply"]), writer).await?)?;
    assert_eq!(mark(web).await?, "archived", "a restore without a selection finishes what was given up");
    Ok(())
}

#[tokio::test]
async fn a_restore_killed_while_a_server_takes_its_copy_is_finished_or_given_up_and_former_data_goes_once_its_time_is_over() -> Result<(), Box<dyn Error>> {
    const HOLD: &str = "BEGIN; LOCK TABLE pg_shdescription IN SHARE MODE";
    const WAITING: &str = "SELECT pid FROM pg_locks WHERE relation = 'pg_shdescription'::regclass AND NOT granted";
    let shop = Deployment::start("exchanged").await?;
    let [web] = &shop.machines;
    let Archives { endpoint, writer, .. } = archive_store("archives", false).await?;
    let servers = [("kv", "keys"), ("postgres", "rows"), ("bucket", "files")].map(|(service, name)| json!({ "service": service, "id": format!("instance:{name}") }));
    shop.define(&json!([app("web", &Tenant::resources(&json!({})), &serving())]), &json!({ "instances": servers.as_slice(), "backup": archived_at(&endpoint) }))?;
    shop.converge().await?;
    let data = Tenant::recorded(&shop.state().await?, "web")?.through(web).await?;
    let holding = |marks: [&str; 3]| marks.map(|mark| Answer::Holds(mark.to_owned()));
    let programs = async || -> Result<BTreeSet<Address>, Box<dyn Error>> { Ok(web.components().await?.into_keys().collect()) };
    data.write("archived").await?;
    succeeded(finished(shop.engine(&["backup", "create", "production"]), writer).await?)?;
    data.write("current").await?;
    let restore = |until: Timestamp| {
        let mut command = shop.engine(&["backup", "restore", "--json", "production", "--keep-until", &until.to_string(), "--apply"]);
        command.envs(internet()).envs(writer);
        command
    };

    let until = Timestamp::now() + Duration::from_secs(30);
    let point = Fault::CrashAfter.at(0);
    {
        let _interception = web.intercept(&point, |method, uri| *method == Method::POST && uri.path().ends_with("/restart"))?;
        assert!(interrupt_worker(&point, &mut restore(until), Signal::KILL).await?, "a restore dies while the key-value server starts on its copy")
    };
    let restored = variant::<Applied>(succeeded(finished(restore(until), writer).await?)?.as_bytes())?;
    assert_eq!(data.read().await?, holding(["archived", "archived", "current"]), "the repeated command finishes both servers and leaves the files");
    let [rows, keys] = restored.retained.as_slice() else { return Err(format!("both servers keep what they held: {:?}", restored.retained).into()) };
    assert_eq!([rows, keys].map(|former| former.data.to_string()), ["rows/web_db", "keys"]);

    data.write("later").await?;
    let running = programs().await?;
    let stopping = Pause::before(0);
    let interception = web.intercept(&stopping.point, |method, uri| *method == Method::POST && uri.path().ends_with("/stop"))?;
    let mut restoring = restore(Timestamp::now() + Duration::from_hours(1)).spawn()?;
    let loaded = timeout(WITHIN, stopping.during(restoring.wait())).await??;
    let mut holder = shop.postgres(web, "postgres").await?;
    sqlx::raw_sql(HOLD).execute(&mut holder).await?;
    loaded.resume();
    let exchanging = eventually(async || {
        let session: Option<i32> = sqlx::query_scalar(WAITING).fetch_optional(&mut shop.postgres(web, "postgres").await?).await?;
        Ok(session.ok_or("the restore does not exchange its databases")?)
    });
    let exchange = exchanging.await?;
    signal_worker(restoring.id(), Signal::KILL)?;
    timeout(WITHIN, restoring.wait()).await??;
    drop(interception);
    sqlx::query("SELECT pg_terminate_backend($1)").bind(exchange).execute(&mut holder).await?;
    holder.close().await?;
    assert_eq!(
        (give_up(&shop, writer).await?, data.read().await?, programs().await?),
        (vec![RestoreOutcome::Undone, RestoreOutcome::Undone], holding(["later"; 3]), running.clone()),
        "neither server took its copy, and the app runs again"
    );

    let point = Fault::CrashBefore.at(0);
    {
        let _interception = web.intercept(&point, |method, uri| *method == Method::POST && uri.path().ends_with("/restart"))?;
        assert!(interrupt_worker(&point, &mut restore(Timestamp::now() + Duration::from_hours(1)), Signal::KILL).await?, "a restore dies between its two servers")
    };
    assert_eq!(
        (give_up(&shop, writer).await?, data.read().await?, programs().await?),
        (vec![RestoreOutcome::Restored, RestoreOutcome::Undone], holding(["archived", "later", "later"]), running.clone()),
        "the rows were exchanged, the key-value server never took its copy, and the app runs again"
    );

    let point = Fault::CrashBefore.at(0);
    {
        let started = Arc::new(AtomicBool::new(false));
        let _interception = web.intercept(&point, move |method, uri| {
            started.fetch_or(*method == Method::POST && uri.path().ends_with("/restart"), Ordering::Relaxed);
            *method == Method::DELETE && started.load(Ordering::Relaxed)
        })?;
        assert!(interrupt_worker(&point, &mut restore(Timestamp::now() + Duration::from_hours(1)), Signal::KILL).await?, "a restore dies once the key-value server answers with its copy")
    };
    assert_eq!(
        (give_up(&shop, writer).await?, data.read().await?, programs().await?),
        (vec![RestoreOutcome::Restored; 2], holding(["archived", "archived", "later"]), running),
        "a server that serves its copy keeps it, and the app runs again"
    );
    data.write("after").await?;

    sleep(Duration::try_from(until.duration_since(Timestamp::now())).unwrap_or_default()).await;
    let forgotten = finished(shop.engine(&["backup", "forget", "--json", "production", &restored.review.id.to_string(), "--apply"]), writer).await?;
    assert_eq!(variant::<Forgotten>(succeeded(forgotten)?.as_bytes())?.removed, restored.retained);
    let databases = sqlx::query_scalar::<_, String>("SELECT datname::text FROM pg_database WHERE datname = $1").bind(&rows.location);
    let database = databases.fetch_optional(&mut shop.postgres(web, "postgres").await?).await?;
    let folder = run_in(web, "instance:keys", &format!("[ -e '{}' ] || echo gone", keys.location)).await?;
    assert_eq!((database, folder.as_str(), data.read().await?), (None, "gone", holding(["after"; 3])), "what the first restore replaced is gone, and what serves stays");
    Ok(())
}

#[tokio::test]
async fn a_restore_names_the_queue_whose_jobs_came_later_and_keeps_them_without_their_rows_once_that_is_accepted() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("unsent").await?;
    let [web] = &shop.machines;
    let Archives { endpoint, writer, .. } = archive_store("archives", false).await?;
    let queue = json!({ "queue": { "name": "orders" } });
    let apps = [("web", json!({ "db": { "postgres": {} }, "orders": queue })), ("mail", json!({ "db": { "postgres": {} }, "inbox": { "receive": queue } }))];
    let apps = apps.map(|(name, resources)| app(name, &resources, &serving()));
    let server = json!({ "id": "instance:rows", "service": "postgres", "serves": ["app:web", "app:mail"] });
    shop.define(&json!(apps.as_slice()), &json!({ "instances": [server], "backup": archived_at(&endpoint) }))?;
    shop.converge().await?;
    let change = async |sql: &'static str| -> Result<(), Box<dyn Error>> { Ok(sqlx::raw_sql(sql).execute(&mut shop.postgres(web, "web_db").await?).await.map(drop)?) };
    let placed = async || -> Result<Vec<i32>, Box<dyn Error>> { Ok(sqlx::query_scalar("SELECT id FROM placed ORDER BY id").fetch_all(&mut shop.postgres(web, "web_db").await?).await?) };
    let programs = async || -> Result<BTreeSet<Address>, Box<dyn Error>> { Ok(web.components().await?.into_keys().collect()) };
    let arrived = async |orders: &[&str]| -> Result<(), Box<dyn Error>> {
        let observed = eventually(async || {
            let jobs: Vec<String> = sqlx::query_scalar("SELECT message #>> '{}' FROM jobs.job ORDER BY 1").fetch_all(&mut shop.postgres(web, "mail_db").await?).await?;
            Ok((jobs == orders).ok_or_else(|| format!("{orders:?} are on their way, and {jobs:?} arrived"))?)
        });
        observed.await
    };
    let restore = async |accepted: &[&str]| -> Result<Output, Box<dyn Error>> {
        let until = in_an_hour();
        let restore = ["backup", "restore", "production", "rows/web_db", "--keep-until", &until, "--apply"];
        finished(shop.engine(&[&restore[..], accepted].concat()), writer).await
    };
    change("CREATE TABLE placed (id int)").await?;
    succeeded(finished(shop.engine(&["backup", "create", "production", "rows/web_db"]), writer).await?)?;
    change("INSERT INTO placed VALUES (1); SELECT jobs.send('orders', '1')").await?;
    arrived(&["1"]).await?;

    let running = programs().await?;
    let refused = restore(&[]).await?;
    let is_told = String::from_utf8_lossy(&refused.stderr).contains("--unsent orders");
    assert_eq!((ExitCode::try_from(refused.status), is_told), (Ok(ExitCode::DataErr), true), "order 1 is at `mail`, and the archive lacks its row: {refused:?}");
    assert_eq!((placed().await?, programs().await?), (vec![1], running), "a refused restore leaves the rows and starts their app again");

    succeeded(restore(&["--unsent", "orders"]).await?)?;
    assert_eq!(placed().await?, Vec::<i32>::new(), "the rows of the archive");
    change("INSERT INTO placed VALUES (2); SELECT jobs.send('orders', '2')").await?;
    arrived(&["1", "2"]).await
}

#[tokio::test]
async fn an_expired_archive_goes_once_it_is_neither_the_last_proven_copy_nor_reserved_by_a_restore() -> Result<(), Box<dyn Error>> {
    const FILES: &str = "volume:files";
    let shop = Deployment::start("expired").await?;
    let [web] = &shop.machines;
    let Archives { endpoint, writer, deletion, joined: _joined, .. } = archive_store_on(&shop.network, "archives").await?;
    let define = |endpoint: &str| {
        let backup = with(archived_at(endpoint), &json!({ "schedule": { "every": "1d", "keep": "1us" } }));
        shop.define(&json!([]), &json!({ "containers": [keeper(&json!({ "/data": FILES }))], "volumes": [{ "id": FILES }], "backup": backup }))
    };
    define(&endpoint)?;
    Report::read(&finished(shop.engine(&["apply", "--json", "production"]), writer).await?)?.whole()?;
    let unit = format!("{}{}.service", service_prefix(&shop.project), HostDuty::Backup);
    let scheduled = async |contents: &str| -> Result<(), Box<dyn Error>> {
        write(web, contents).await?;
        web.exec(&["sh", "-c", &format!("systemctl start {unit} || {{ journalctl --no-pager --lines 30 --unit {unit} >&2; exit 1; }}")])?;
        Ok(())
    };
    scheduled("older").await?;
    sleep(RECEIPT_RESOLUTION).await;
    scheduled("newer").await?;
    let list = async || archives(shop.engine(&["backup", "list", "--json", "production"]), writer).await;
    let made = list().await?;
    let [newer, older] = made.as_array().ok_or_else(|| format!("the machine makes one archive each time its unit starts: {made:?}"))?;
    let [(_, id), (_, secret)] = writer;
    let storage = Endpoint::new(&endpoint, REGION).open(AccessKey { id, secret, session_token: None });
    let repository = Repository::new(Store::s3(storage, "archives".to_owned()), &format!("{}/production/backups/", shop.backend));
    repository.reserve(older, Uuid::new_v4(), Extent::Subject).await?;
    let prune = async || finished(shop.engine(&["backup", "prune", "production", "--apply"]), deletion).await;
    let test = |archive: Uuid| finished(shop.engine(&["backup", "test", "production", FILES, &archive.to_string(), "--machine", "machine:web"]), writer);

    let proof = Pause::before(0);
    let (slow, _proofs) = relayed(&endpoint, &proof.point, |method, uri| *method == Method::PUT && announces(uri, "rehearsal/")).await?;
    define(&slow)?;
    let mut testing = pin!(test(older.id));
    let proving = timeout(WITHIN, proof.during(testing.as_mut())).await??;
    let beside = prune().await?;
    proving.resume();
    succeeded(testing.await?)?;
    assert_eq!(ExitCode::try_from(beside.status), Ok(ExitCode::TempFail), "pruning beside the proof of an archive: {beside:?}");
    succeeded(prune().await?)?;
    assert_eq!(identities(&list().await?), [newer.id, older.id], "the older archive is the only one that was shown to come back");
    succeeded(test(newer.id).await?)?;

    let point = Fault::CrashAfter.at(0);
    let (losing, _requests) = relayed(&endpoint, &point, |method, uri| *method == Method::PUT && announces(uri, "reservation/subject/")).await?;
    define(&losing)?;
    let mut restore = shop.engine(&["backup", "restore", "production", FILES, &older.id.to_string(), "--keep-until", &in_an_hour(), "--apply"]);
    assert!(interrupt_worker(&point, restore.envs(writer), Signal::KILL).await?, "a restore dies once it reserved its archive");
    define(&endpoint)?;
    for _ in 0..2 {
        succeeded(prune().await?)?;
        assert_eq!(identities(&list().await?), [newer.id, older.id], "an open restore still needs the older archive");
    }
    succeeded(finished(shop.engine(&["backup", "restore", "production", "--withdraw", "--apply"]), writer).await?)?;
    succeeded(prune().await?)?;
    assert_eq!(
        (identities(&list().await?), mark(web).await?.as_str()),
        (vec![newer.id], "newer"),
        "somebody gave that restore up, a newer copy is proven, and a request the environment never knew holds nothing"
    );
    Ok(())
}

#[tokio::test]
async fn a_reviewed_removal_takes_that_archive_alone_through_a_renamed_volume_and_a_lost_reply() -> Result<(), Box<dyn Error>> {
    const FILES: &str = "volume:files";
    const LIBRARY: &str = "volume:library";
    let shop = Deployment::start("removed").await?;
    let Archives { storage, endpoint, writer, deletion, .. } = archive_store("archives", false).await?;
    let define = |endpoint: &str, volumes: &Value, mounts: &Value| shop.define(&json!([]), &json!({ "containers": [keeper(mounts)], "volumes": volumes, "backup": archived_at(endpoint) }));
    let list = async |address: &str| finished(shop.engine(&["backup", "list", "--json", "production", address]), writer).await;
    let review = async |address: &str, archive: Uuid, plan: &str| {
        let mut command = shop.engine(&["backup", "remove", "production", address, &archive.to_string(), "--out"]);
        command.arg(shop.path(plan));
        succeeded(finished(command, deletion).await?)
    };
    let replay = |plan: &str| {
        let mut command = shop.elsewhere(&["apply", "--json", "--plan"]);
        command.arg(shop.path(plan));
        command
    };
    define(&endpoint, &json!([{ "id": FILES }]), &json!({ "/data": FILES }))?;
    shop.converge().await?;
    let archive = archives(shop.engine(&["backup", "create", "--json", "production", FILES]), writer).await?.into_iter().exactly_one()?;
    review(FILES, archive.id, "former.json").await?;

    define(&endpoint, &json!([{ "id": LIBRARY, "aliases": [FILES] }]), &json!({ "/data": LIBRARY }))?;
    shop.converge().await?;
    let (both, mounts) = (json!([{ "id": LIBRARY }, { "id": FILES }]), json!({ "/data": LIBRARY, "/new": FILES }));
    define(&endpoint, &both, &mounts)?;
    shop.converge().await?;
    let [namesake, renamed] = [list(FILES).await?, list(LIBRARY).await?];
    let refused = finished(replay("former.json"), deletion).await?;
    let answers = [&namesake, &refused].map(|output| ExitCode::try_from(output.status));
    assert_eq!(answers, [Ok(ExitCode::DataErr), Ok(ExitCode::DataErr)], "a new volume under the former name has no part in the archive: {namesake:?} {refused:?}");
    assert_eq!(read::<Archived>(succeeded(renamed)?.as_bytes())?.archives, core::slice::from_ref(&archive));

    let point = Fault::CrashAfter.at(0);
    let (losing, _relay) = relayed(&endpoint, &point, |method, _| *method == Method::DELETE).await?;
    define(&losing, &both, &mounts)?;
    review(LIBRARY, archive.id, "current.json").await?;
    assert!(interrupt_worker(&point, replay("current.json").envs(deletion), Signal::KILL).await?, "the removal dies before it hears that the archive is gone");
    let repeated = succeeded(finished(replay("current.json"), deletion).await?)?;
    assert!(variant::<Removed>(repeated.as_bytes())?.was_absent, "{repeated}");
    let key = Repository::new(Store::s3(storage.clone(), "archives".to_owned()), &format!("{}/production/backups/", shop.backend)).key(&archive.subject, archive.id);
    storage.s3().put_object().bucket("archives").key(&key).body(ByteStream::from_static(b"another")).send().await?;
    let refused = finished(replay("current.json"), deletion).await?;
    assert_eq!((ExitCode::try_from(refused.status), object(&storage, &key).await?), (Ok(ExitCode::DataErr), b"another".to_vec()), "nobody reviewed what stands there now: {refused:?}");
    Ok(())
}

#[tokio::test]
async fn an_environment_reaches_the_archives_of_a_store_it_left_until_the_last_one_is_gone() -> Result<(), Box<dyn Error>> {
    const FILES: &str = "volume:files";
    let shop = Deployment::start("left").await?;
    let [web] = &shop.machines;
    let Archives { endpoint: first, writer, deletion, .. } = archive_store("archives", false).await?;
    let second = archive_store("archives", false).await?.endpoint;
    let define = |backup: &Value| shop.define(&json!([]), &with(json!({ "containers": [keeper(&json!({ "/data": FILES }))], "volumes": [{ "id": FILES }] }), backup));
    let save = async |contents: &str| {
        write(web, contents).await?;
        Ok::<_, Box<dyn Error>>(archives(shop.engine(&["backup", "create", "--json", "production", FILES]), writer).await?.into_iter().exactly_one()?.id)
    };
    let list = async || {
        let listed = succeeded(finished(shop.engine(&["backup", "list", "--json", "production"]), writer).await?)?;
        let Archived { archives, former } = read(listed.as_bytes())?;
        Ok::<_, Box<dyn Error>>((identities(&archives), former.iter().map(|former| identities(&former.archives)).collect::<Vec<_>>()))
    };
    define(&json!({ "backup": archived_at(&first) }))?;
    shop.converge().await?;
    let older = save("older").await?;

    define(&json!({ "backup": archived_at(&second) }))?;
    let plan = shop.plan().await?.to_string();
    assert!([first.as_str(), &format!("{}/production/", shop.backend)].iter().all(|named| plan.contains(named)), "the plan names what stays where: {plan}");
    shop.converge().await?;
    let newer = save("newer").await?;
    assert_eq!(list().await?, (vec![newer], vec![vec![older]]));

    define(&json!({}))?;
    shop.converge().await?;
    assert_eq!(list().await?, (Vec::new(), vec![vec![newer], vec![older]]), "the store left last comes first");
    succeeded(finished(shop.engine(&["backup", "remove", "production", FILES, &newer.to_string(), "--apply"]), deletion).await?)?;
    assert_eq!(list().await?, (Vec::new(), vec![vec![older]]), "a store is forgotten with its last archive");

    let restore = shop.engine(&["backup", "restore", "production", FILES, &older.to_string(), "--keep-until", &in_an_hour(), "--apply"]);
    succeeded(finished(restore, writer).await?)?;
    assert_eq!(mark(web).await?, "older");
    Ok(())
}
