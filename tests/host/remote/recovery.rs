use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::process::Output;

use async_trait::async_trait;
use aws_sdk_s3::primitives::ByteStream;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::reference::{Address, Kind};
use zirbana_accounts::{ObjectReference, aws_sdk::AccessKey, hostinger::Client};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, reply};
use zirbana_backup::Archive;
use zirbana_deployment::continuity::data::Data;
use zirbana_deployment::continuity::loading::Change;
use zirbana_deployment::continuity::recovery::{Entry, Restoration, RestoreScope};
use zirbana_deployment::host::progress::{Phase, Progress};
use zirbana_docker_tests::{Service, docker};
use zirbana_object_storage::{BucketChanges, Endpoint, ObjectStorage};
use zirbana_placement::catalog::{Generated, REGION};

use super::reach::supplied;
use crate::support::machine::{Machine, WITHIN, app, internet, object_server, with};
use crate::support::services::secret;
use crate::support::{BUSYBOX, Report, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const KEY: AccessKey<'static> = AccessKey { id: "archive", secret: "archive-secret", session_token: None };
const REPLACE: &[&str] = &["apply", "production", "--recover-machine", "machine:web", "--json"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Capture {
    archives: [Archive; 2],
}

#[derive(Deserialize)]
struct Resumed {
    applied: Report,
}

#[derive(Debug)]
struct Servers {
    supplier: Shelf,
    host: String,
}

#[async_trait]
impl Cloud for Servers {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let answer = self.supplier.answer(request).await;
        let Ok(mut body) = read::<Value>(answer.body()) else { return answer };
        let servers = match &mut body {
            Value::Array(servers) => servers.as_mut_slice(),
            server => core::slice::from_mut(server),
        };
        servers.iter_mut().filter_map(|server| server.pointer_mut("/ipv4/0/address")).for_each(|address| *address = json!(self.host));
        reply(answer.status(), body.to_string())
    }

    async fn reset(&self) -> Outcome { self.supplier.reset().await }

    fn is_near(&self) -> bool { false }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn environment(purpose: &str, run: impl AsyncFnOnce(&Machine, Value) -> Outcome) -> Outcome {
    supplied(
        purpose,
        |machine| Servers { supplier: Shelf::hostinger(|objects| objects.stock("data-centers", "api/vps/v1/data-centers", &json!([{ "id": 521 }]))), host: machine.private.clone() },
        "HOSTINGER_API_TOKEN",
        async |machine| {
            machine.exec(&["/usr/sbin/sshd", "-o", &format!("ListenAddress={}:2222", machine.private), "-o", "PidFile=/run/server.pid"])?;
            let endpoint = Service::seaweedfs(KEY.id, KEY.secret)?.url();
            ObjectStorage::compatible(&Endpoint::compatible(&endpoint, REGION), KEY).s3().create_bucket().bucket("archives").send().await?;
            let destination = json!({ "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } });
            let connection = with(machine.named("machine:web").get("connection").cloned().unwrap_or_default(), &json!({ "port": 2222 }));
            let order = json!({ "price": "hostingercom-vps-kvm2-usd-1m", "template": 6523, "postInstallScript": 1 });
            let web = json!({ "id": "machine:web", "capacity": { "hostinger.vps": { "dataCenter": 521, "plan": "hostingercom-vps-kvm2", "order": order } }, "connection": connection });
            run(machine, json!({ "machines": [web], "backup": { "store": destination } })).await
        },
    )
}

async fn execute(machine: &Machine, arguments: &[&str]) -> Outcome<Output> {
    let mut command = machine.engine(arguments);
    command.envs(internet()).env("HOSTINGER_API_TOKEN", "token").env("S3_ACCESS_KEY_ID", KEY.id).env("S3_SECRET_ACCESS_KEY", KEY.secret);
    Ok(timeout(WITHIN, command.output()).await??)
}

async fn lose(machine: &Machine) -> Outcome<(ObjectReference, Client)> {
    let address = "machine:web".parse::<Address>()?;
    let original = machine.state().await?.held(&address)?.ok_or("missing server")?;
    let supplier = Client::connect("token")?;
    let server = supplier.get::<Value>(["vps", "v1", "virtual-machines", &original.identity.id], &[]).await?;
    let subscription = server.get("subscription_id").and_then(Value::as_str).ok_or("missing subscription")?;
    supplier.delete(["billing", "v1", "subscriptions", subscription, "auto-renewal", "disable"]).await?;
    let containers = machine.docker.project_containers(&machine.project).await?;
    let removing = containers.iter().filter_map(|held| held.id.as_deref()).map(|id| machine.docker.remove(id));
    join_all(removing).await.into_iter().collect::<Result<(), _>>()?;
    join_all(machine.volumes().await?.iter().map(|volume| machine.docker.remove_volume(volume))).await.into_iter().collect::<Result<(), _>>()?;
    Ok((original, supplier))
}

async fn replace(machine: &Machine) -> Outcome<Report> {
    let (original, _) = lose(machine).await?;
    let replaced = Report::read(&execute(machine, REPLACE).await?)?;
    let replacement = machine.state().await?.held(&"machine:web".parse()?)?.ok_or("missing replacement")?;
    assert_ne!(replacement.identity, original.identity, "recovery must order a new server after the supplier loses the original");
    Ok(replaced)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_saved_machine_restore_cannot_overwrite_writes_to_an_already_recovered_volume() -> Outcome {
    environment("recover-volumes", async |machine, environment| {
        let volumes = ["drafts", "pages"].map(|name| json!({ "id": format!("volume:{name}") }));
        let command = ["tail", "-f", "/dev/null"];
        let keep = json!({ "stop": { "signal": "KILL" } });
        let editor = json!({ "id": "container:editor", "image": BUSYBOX, "command": command, "mounts": { "/data": "volume:drafts" }, "keep": keep });
        let publish = json!({ "entry": command, "mounts": { "/drafts": "volume:drafts", "/data": "volume:pages" }, "keep": keep });
        let declare = |apps: &[Value], selected: &[Value]| machine.define(&json!(apps), &with(environment.clone(), &json!({ "volumes": selected, "containers": [editor] })));
        let built = json!({ "source": { "dockerfile": { "path": "site/Dockerfile" } } });
        let apps = [with(app("web", &json!({}), &json!({ "publish": publish })), &built)];
        let root = machine.author.path();
        Command::new("git").args(["init", "--quiet"]).arg(root).kill_on_drop(true).status().await?.exit_ok()?;
        fs_err::create_dir(root.join("site"))?;
        fs_err::write(root.join("site/Dockerfile"), format!("FROM {BUSYBOX}\nCOPY version /version\n"))?;
        let edit_version = |text: &str| fs_err::write(root.join("site/version"), text);
        edit_version("released")?;
        declare(&apps, &volumes)?;
        let mark = |name: &str, script: &str| -> Outcome<Uuid> { Ok(docker(&["exec", &machine.project.container_name(name), "sh", "-c", script], "")?.trim().parse()?) };
        let write = "tee /data/mark < /proc/sys/kernel/random/uuid";
        let read = "cat /data/mark";
        Report::read(&execute(machine, &["apply", "production", "--json"]).await?)?.whole()?;
        let publisher = "app.web.publish.1";
        let drafts = mark("editor", write)?;
        let pages = mark(publisher, write)?;
        succeeded(execute(machine, &["backup", "create", "production"]).await?)?;
        let until = (Timestamp::now() + Duration::from_hours(1)).to_string();
        let restore = ["backup", "restore", "production", "--keep-until", &until];
        let edit = [&restore[..], &["--resource", "volume:drafts", "--apply"]].concat();
        let live = mark("editor", write)?;
        let editor_name = machine.project.container_name("editor");
        machine.docker.api().pause_container(&editor_name).await?;
        let (paused, while_paused) = machine.changes(execute(machine, &edit)).await?;
        machine.docker.api().unpause_container(&editor_name).await?;
        assert_eq!((ExitCode::try_from(paused.status), while_paused, mark("editor", read)?), (Ok(ExitCode::DataErr), Vec::new(), live), "{paused:?}");
        let replaced = replace(machine).await?;
        assert_eq!((replaced.failures, machine.running().await?), (Vec::<String>::new(), BTreeMap::new()));
        succeeded(execute(machine, &[&restore[..], &["--out", "all.json"]].concat()).await?)?;
        succeeded(execute(machine, &edit).await?)?;
        assert_eq!(mark("editor", read)?, drafts);
        let updated = mark("editor", write)?;
        let [remaining, _] = &volumes;
        declare(&[], core::slice::from_ref(remaining))?;
        let (missing, deployment) = machine.changes(execute(machine, &["apply", "production", "--json"])).await?;
        assert_eq!((ExitCode::try_from(missing.status), deployment), (Ok(ExitCode::DataErr), Vec::new()), "{missing:?}");
        declare(&apps, &volumes)?;
        let refused = async || -> Outcome {
            let (stale, changes) = machine.changes(execute(machine, &["apply", "--plan", "all.json"])).await?;
            assert_eq!((ExitCode::try_from(stale.status), changes), (Ok(ExitCode::DataErr), Vec::new()), "{stale:?}");
            Ok(())
        };
        refused().await?;
        assert_eq!(mark("editor", read)?, updated);
        succeeded(execute(machine, &["backup", "create", "production"]).await?)?;
        let again = replace(machine).await?;
        assert_eq!((again.failures, machine.running().await?), (Vec::<String>::new(), BTreeMap::new()));
        refused().await?;
        succeeded(execute(machine, &edit).await?)?;
        assert_eq!(mark("editor", read)?, updated);
        edit_version("edited")?;
        let before = machine.running().await?;
        succeeded(execute(machine, &[&restore[..], &["--apply"]].concat()).await?)?;
        let mut after = machine.running().await?;
        after.remove(publisher).ok_or("the app using both volumes did not resume")?;
        assert_eq!((after, mark(publisher, "cat /drafts/mark")?, mark(publisher, read)?), (before, updated, pages));
        assert_eq!(docker(&["exec", &machine.project.container_name(publisher), "cat", "/version"], "")?, "released", "a restore starts the release that ran, not the files as they are now");
        Ok(())
    })
}

#[test]
fn one_restore_returns_the_database_and_bucket_before_either_app_resumes() -> Outcome {
    environment("recover-services", async |machine, environment| {
        let serve = json!({ "serve": { "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } } });
        let writer = app("web", &json!({ "db": { "postgres": {} }, "files": { "bucket": { "name": "media" } } }), &serve);
        let reader = app("desk", &json!({ "db": { "postgres": {} } }), &serve);
        let postgres = json!({ "id": "instance:rows", "service": "postgres", "serves": ["app:web", "app:desk"] });
        let database = "web_db";
        let declare = |existing: &str| {
            let shared = json!({ "app": "app:desk", "resources": { "db": { "existing": existing } } });
            machine.define(&json!([writer, reader]), &with(environment.clone(), &json!({ "instances": [postgres], "overrides": [shared] })))
        };
        declare(database)?;
        Report::read(&execute(machine, &["apply", "production", "--json"]).await?)?.whole()?;
        let objects = async || -> Outcome<_> {
            let state = machine.state().await?;
            let held = object_server(&state)?;
            let key = AccessKey { id: secret(held, Generated::AccessKeyId)?.expose_secret(), secret: secret(held, Generated::SecretAccessKey)?.expose_secret(), session_token: None };
            let port = held.ports.values().exactly_one().map_err(|_| "expected one object server port")?;
            let bucket = held.shares.keys().exactly_one().map_err(|_| "expected one bucket")?;
            Ok((ObjectStorage::compatible(&Endpoint::compatible(&format!("http://127.0.0.1:{port}"), REGION), key), bucket.clone()))
        };
        let (source, bucket) = objects().await?;
        let capture = ["backup", "create", "production", "--json"];
        succeeded(execute(machine, &capture).await?)?;
        let mark = Uuid::now_v7().to_string();
        sqlx::query("CREATE TABLE pages AS SELECT $1::text AS mark").bind(&mark).execute(&mut machine.postgres(database).await?).await?;
        source.s3().put_object().bucket(&bucket).key("page").body(ByteStream::from(mark.clone().into_bytes())).send().await?;
        let saved = read::<Capture>(succeeded(execute(machine, &capture).await?)?.as_bytes())?;
        let apps = ["app.web.serve.1", "app.desk.serve.1"];
        let running = async || -> Outcome<_> {
            let containers = machine.running().await?;
            Ok(apps.into_iter().filter(|name| containers.contains_key(*name)).collect::<BTreeSet<_>>())
        };
        let replaced = replace(machine).await?;
        assert_eq!((replaced.failures, running().await?), (Vec::<String>::new(), BTreeSet::new()));
        let until = (Timestamp::now() + Duration::from_hours(1)).to_string();
        let restore = ["backup", "restore", "production", "--keep-until", &until, "--json", "--out", "services.json"];
        let review = read::<Restoration>(succeeded(execute(machine, &restore).await?)?.as_bytes())?;
        let [rows, files] = review.entries.as_slice() else { return Err("expected one database and one bucket in recovery".into()) };
        assert_eq!(review.scope, RestoreScope::MachineRecovery);
        assert!([&rows.archive, &files.archive].into_iter().all(|selected| saved.archives.contains(selected)), "{review:?}");
        let Entry { data: Data::Bucket { owner, .. }, change: Change::Bucket { restore: changes }, .. } = files else { return Err("missing bucket operations".into()) };
        let applied = execute(machine, &["apply", "--plan", "services.json", "--json", "--progress", "json"]).await?;
        let progress = str::from_utf8(&applied.stderr)?.lines().map(|line| read::<Progress>(line.as_bytes())).collect::<Result<Vec<_>, _>>()?;
        read::<Resumed>(succeeded(applied)?.as_bytes())?.applied.whole()?;
        let [Progress::BucketRestore { address, conditions }, events @ ..] = progress.as_slice() else { return Err("the submission omitted its bucket conditions".into()) };
        assert_eq!((address, conditions, changes.changes()), (owner, changes.conditions(), BucketChanges { added: 1, ..BucketChanges::default() }));
        let events = events.iter().filter_map(|event| match event {
            Progress::RunEvent { event, .. } => Some(event),
            _ => None,
        });
        let first = events.clone().find(|event| matches!(event.phase, Phase::Started { .. }) && event.address.kind() == Kind::Process).ok_or("neither app restarted")?;
        let completed = events.take_while(|event| event.sequence < first.sequence).filter(|event| matches!(event.phase, Phase::Completed));
        assert!(rows.owners.iter().chain([owner]).all(|owner| completed.clone().any(|event| event.address == *owner)), "{progress:?}");
        let row = sqlx::query_scalar::<_, String>("SELECT mark FROM pages").fetch_one(&mut machine.postgres(database).await?).await?;
        let (storage, _) = objects().await?;
        let restored = storage.s3().get_object().bucket(&bucket).key("page").send().await?.body.collect().await?.into_bytes();
        assert_eq!((running().await?, &row, restored.as_ref()), (BTreeSet::from(apps), &mark, mark.as_bytes()));

        sqlx::query("CREATE DATABASE independent").execute(&mut machine.postgres(database).await?).await?;
        declare("independent")?;
        Report::read(&execute(machine, &["apply", "production", "--json"]).await?)?.whole()?;
        let (_, supplier) = lose(machine).await?;
        let refused = execute(machine, REPLACE).await?;
        let orders = supplier.get::<Vec<Value>>(["vps", "v1", "virtual-machines"], &[]).await?;
        assert_eq!((ExitCode::try_from(refused.status), orders), (Ok(ExitCode::DataErr), Vec::new()), "{refused:?}");
        Ok(())
    })
}
