use core::{assert_matches, error::Error, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Output;

use aws_sdk_s3::primitives::ByteStream;
use futures::TryStreamExt;
use futures::future::join_all;
use jiff::{SignedDuration, Timestamp};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_backup::{ArchiveId, Capture, Repository, Store, Subject};
use zirbana_backup_tests::{capture, file};
use zirbana_deployment::FailureClass;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::state::work::Work;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_postgres_tests::{PASSWORD, SharedServer};
use zirbana_provisioning::{graph::Action, outputs::Outputs};
use zirbana_state::{Files, KeyFault, Postgres, Scope, StateFailure, StateKey};
use zirbana_state_tests::holder;

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::stores::archive_store;
use crate::support::{BUSYBOX, succeeded, unique, variant};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Backups {
    unread: Vec<Unread>,
}

#[derive(Deserialize)]
struct Unread {
    id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Removed {
    archive: ArchiveId,
    was_absent: bool,
}

struct Studio {
    checkout: Checkout,
    environments: [Name; 2],
    hosts: [BTreeMap<Id<{ Kind::Machine }>, String>; 2],
    local: ClaimStore,
    store: Value,
    login: PgConnectOptions,
}

impl Studio {
    async fn on(server: &SharedServer, database: &str) -> Result<Self, Box<dyn Error>> {
        let checkout = Checkout::new(&local_docker().await?, "studio")?;
        let files = Files::new(EngineHome::User(checkout.home.path()).path(Location::Directory(Directory::Store)));
        let local = ClaimStore::new(files, &checkout.backend, None);
        let (environments, web) = ([literal!(Name, "production"), literal!(Name, "staging")], "machine:web".parse::<Id<{ Kind::Machine }>>()?);
        for environment in &environments {
            let claim = local.open(environment, Scope::everything(), &holder("ann")).await?;
            claim.update(|draft| Ok::<_, StateFailure>(draft.hosts.insert(web.clone(), unique("key")))).await?;
            claim.release().await?;
        }
        let [production, staging] = &environments;
        let hosts = [local.read(production).await?.hosts, local.read(staging).await?.hosts];
        let store = json!({ "postgresStore": { "url": format!("postgresql://postgres@127.0.0.1:{}/{database}", server.port) } });
        Ok(Self { checkout, environments, hosts, local, store, login: server.login(database) })
    }

    fn define(&self, state: Option<&Value>) -> io::Result<()> { self.checkout.define(&json!({ "environments": [{ "id": "environment:production" }], "state": state })) }

    async fn run(&self, key: &SecretString, arguments: &[&str]) -> Result<Output, Box<dyn Error>> {
        ended(self.checkout.engine(arguments)?.env("PGPASSWORD", PASSWORD).env("ZIRBANA_ROOT_KEY", key.expose_secret())).await
    }

    async fn opened_by(&self, key: &SecretString) -> Result<ClaimStore, Box<dyn Error>> {
        Ok(ClaimStore::new(Postgres::open(self.login.clone()).await?, &self.checkout.backend, Some(key.expose_secret().parse()?)))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn ended(command: &mut Command) -> Result<Output, Box<dyn Error>> { Ok(timeout(Duration::from_secs(30), command.output()).await??) }

fn sealed_file(name: &str) -> Value { json!({ "sealedFile": { "file": format!("{name}.age"), "identity": { "file": format!("{name}.identity") } } }) }

fn seal(checkout: &Checkout, name: &str, values: &Value) -> Result<(), Box<dyn Error>> {
    let identity = age::pq::Identity::generate();
    fs_err::write(checkout.home.path().join(format!("{name}.identity")), identity.to_string().expose_secret())?;
    Ok(fs_err::write(checkout.root.path().join(format!("{name}.age")), age::encrypt(&identity.to_public(), &serde_json::to_vec(values)?)?)?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[tokio::test]
async fn an_archive_goes_by_its_id_after_a_review_unless_a_protection_or_a_lock_covers_it() -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::new(&local_docker().await?, "archives")?;
    let (storage, endpoint, [writer, deletion]) = archive_store("archives", true).await?;
    let (bucket, s3) = ("archives", storage.s3());
    let declare = |name: &str| {
        let store = json!({ "s3Compatible": { "bucket": name, "endpoint": endpoint, "region": "us-east-1" } });
        checkout.define(&json!({ "environments": [{ "id": "environment:production", "backup": { "store": store, "deletion": { "credential": "ARCHIVE_DELETE" } } }] }))
    };
    declare(bucket)?;
    let run = async |credentials: [(&str, &str); 2], arguments: &[&str]| -> Result<Output, Box<dyn Error>> { ended(checkout.engine(arguments)?.envs(credentials)).await };
    let remove = async |Subject { service, name }: &Subject, id: Uuid, form: &[&str]| run(deletion, &[&["backup", "remove", "production", service, name, &id.to_string()], form].concat()).await;

    let archives = Repository::new(Store::s3(storage.clone(), bucket.to_owned()), &format!("{}/production/backups/", checkout.backend));
    let [shop, web, blog, cart] = [("main", "shop_db"), ("main", "web_db"), ("rows", "blog_db"), ("kv", "0")].map(|(service, name)| Subject { service: service.to_owned(), name: name.to_owned() });
    let (source, [unread, kept, locked]) = (file(b"archive")?, [1, 2, 3].map(Uuid::from_u128));
    let month = Timestamp::now() + SignedDuration::from_hours(30 * 24);
    archives.save(capture(&shop, kept, source.path())).await?;
    archives.save(Capture { retain_until: Some(month), ..capture(&shop, locked, source.path()) }).await?;
    for subject in [&web, &blog, &cart] {
        archives.save(capture(subject, kept, source.path())).await?;
    }
    s3.put_object().bucket(bucket).key(archives.key(&shop, unread)).body(ByteStream::from_static(b"half")).send().await?;

    let files = Files::new(EngineHome::User(checkout.home.path()).path(Location::Directory(Directory::Store)));
    let claim = ClaimStore::new(files, &checkout.backend, None).open(&literal!(Name, "production"), Scope::everything(), &holder("ann")).await?;
    let protected = |draft: &mut Snapshot| {
        let held = |kind, engine: Value, declared: Option<&str>, shares: Value| {
            json!({
                "secrets": {}, "members": {}, "shares": {},
                "ownership": { "category": ServiceKind::Resource(kind), "engine": engine, "declared": declared, "shares": shares }
            })
        };
        draft.services = serde_path_to_error::deserialize(json!({ "instances": {
            "main": held(ResourceKind::Postgres, json!({ "postgres": null }), None, json!({ "web_db": "app:web/database:db" })),
            "rows": held(ResourceKind::Postgres, json!({ "postgres": null }), Some("instance:rows"), json!({ "blog_db": "app:blog/database:db" })),
            "kv": held(ResourceKind::Kv, json!({ "key-value": "valkey" }), None, json!({ "web_cart": "app:web/kv:cart" })),
        } }))?;
        for owner in ["app:web/database:db", "instance:rows", "app:web/kv:cart"] {
            let address = owner.parse::<Address>()?;
            let object = draft.records.entry(address.clone()).or_default();
            object.intend(&address, Action::Create, Work::None, None, None)?;
            object.complete(Outputs::default());
            object.protect(true);
        }
        Ok::<_, Box<dyn Error>>(())
    };
    claim.update(protected).await?;
    claim.release().await?;

    let listed = succeeded(run(writer, &["backup", "list", "production", "--json"]).await?)?;
    let Backups { unread: unreadable } = zirbana::decoding::read(listed.as_bytes())?;
    assert_eq!(unreadable.into_iter().map(|archive| archive.id).collect::<Vec<_>>(), [unread], "{listed}");
    let tested = run(writer, &["backup", "test", "production", "main", "shop_db"]).await?;
    assert_eq!(ExitCode::try_from(tested.status), Ok(ExitCode::Unavailable), "{tested:?}");
    let refusals = [
        ("of a protected database", &web, kept),
        ("on a protected server", &blog, kept),
        ("of a protected namespace", &cart, kept),
        ("under a lock", &shop, locked),
        ("nobody saved", &shop, Uuid::nil()),
    ];
    let answers = join_all(refusals.map(async |(reason, subject, id)| remove(subject, id, &["--apply"]).await.map(|refused| (reason, refused)))).await;
    for answer in answers {
        let (reason, refused) = answer?;
        assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "the archive {reason}: {refused:?}");
    }
    for planned in join_all([(unread, "unread.json"), (kept, "kept.json")].map(async |(id, plan)| remove(&shop, id, &["--out", plan]).await)).await {
        succeeded(planned?)?;
    }
    let ids = async || storage.list_objects(bucket, "").try_filter_map(async |object| Ok(object.key)).try_collect::<BTreeSet<_>>().await;
    let before = [(&shop, unread), (&shop, kept), (&shop, locked), (&web, kept), (&blog, kept), (&cart, kept)].map(|(subject, id)| archives.key(subject, id));
    assert_eq!(ids().await?, BTreeSet::from(before.clone()), "neither a refusal nor a plan deletes anything");

    let replacement = s3.put_object().bucket(bucket).key(&before[1]).body(ByteStream::from_static(b"another")).send().await?;
    let version = replacement.version_id().ok_or("the locked bucket did not issue a replacement version")?;
    for (plan, archive, absent) in [("kept.json", kept, false), ("unread.json", unread, false), ("unread.json", unread, true)] {
        let removed = variant::<Removed>(succeeded(run(deletion, &["apply", "--plan", plan, "--json"]).await?)?.as_bytes())?;
        assert_eq!((removed.archive.id, removed.was_absent), (archive, absent), "{plan}");
    }
    let versions = s3.list_object_versions().bucket(bucket).prefix(&before[1]).send().await?;
    assert_eq!(versions.versions().iter().map(aws_sdk_s3::types::ObjectVersion::version_id).collect::<Vec<_>>(), [Some(version)], "only the replacement survives");
    let [_, left @ ..] = before;
    let (entries, remaining): (BTreeSet<_>, BTreeSet<_>) = ids().await?.into_iter().partition(|key| key.contains("/.journal/"));
    let tickets = |kind: &str| entries.iter().filter_map(|key| key.split_once(kind)?.1.split('/').next()).collect::<BTreeSet<_>>();
    let deletions = tickets("/.journal/deletion/");
    assert_eq!(deletions.len(), 2, "only the two present archives require a deletion");
    assert_eq!(tickets("/.journal/closing/"), deletions, "both deletions were answered");
    assert_eq!(remaining, BTreeSet::from(left), "the reviewed archive goes alone");
    declare("elsewhere")?;
    let refused = run(deletion, &["apply", "--plan", "unread.json"]).await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "a plan of another store: {refused:?}");
    Ok(())
}

// --- [STATE]

#[tokio::test]
async fn state_moves_with_every_environment_that_opens_and_comes_back_with_all_of_them() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let moving = async |database: &str| -> Result<(), Box<dyn Error>> {
        let (studio, key) = (Studio::on(&server, database).await?, StateKey::generate());
        let ([production, staging], [_, staged]) = (&studio.environments, &studio.hosts);
        studio.checkout.define(&json!({ "environments": [{ "id": "environment:production" }, { "id": "environment:staging", "secrets": { "state": sealed_file("absent") } }] }))?;
        let partial = studio.run(&key, &["state", "move", "--to", &studio.store.to_string()]).await?;
        assert!(!partial.status.success(), "the credentials of staging are absent: {partial:?}");
        assert_matches!(studio.local.read(production).await, Err(StateFailure::Moved { .. }), "the environment beside it moves: {partial:?}");
        assert_eq!(studio.local.read(staging).await?.hosts, *staged, "the one that cannot be opened stays");

        studio.define(None)?;
        for _ in 0..2 {
            succeeded(studio.run(&key, &["state", "move", "--to", &studio.store.to_string()]).await?)?;
        }
        assert_matches!(studio.local.read(staging).await, Err(StateFailure::Moved { .. }), "the one that opens now has followed");
        let there = studio.opened_by(&key).await?;
        assert_eq!([there.read(production).await?.hosts, there.read(staging).await?.hosts], studio.hosts, "both environments in PostgreSQL, after the move and its repetition");

        studio.define(Some(&studio.store))?;
        succeeded(studio.run(&key, &["state", "move", "--to", "local"]).await?)?;
        assert_eq!([studio.local.read(production).await?.hosts, studio.local.read(staging).await?.hosts], studio.hosts, "both environments back on this computer");
        Ok(())
    };
    server.with_database("moved", moving).await
}

#[tokio::test]
async fn moved_state_and_its_saved_plans_open_to_its_readers_alone() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let sharing = async |database: &str| -> Result<(), Box<dyn Error>> {
        let studio = Studio::on(&server, database).await?;
        let ([production, staging], checkout) = (&studio.environments, &studio.checkout);
        let [ann, bob, eve] = [StateKey::generate(), StateKey::generate(), StateKey::generate()];
        studio.define(None)?;
        succeeded(studio.run(&ann, &["state", "move", "--to", &studio.store.to_string()]).await?)?;
        studio.define(Some(&studio.store))?;
        let [added, excluded] = [studio.opened_by(&bob).await?, studio.opened_by(&eve).await?];
        assert_matches!(added.read(production).await, Err(StateFailure::Key(KeyFault::Excluded)), "a reader before anybody added them");

        let readers = [&ann, &bob].into_iter().map(|key| Ok(key.expose_secret().parse::<StateKey>()?.readers().to_string())).collect::<Result<String, StateFailure>>()?;
        checkout.write("readers.txt", &readers)?;
        succeeded(studio.run(&ann, &["state", "share", "readers.txt"]).await?)?;
        assert_eq!([added.read(production).await?.hosts, added.read(staging).await?.hosts], studio.hosts, "both environments to the reader who was added");
        assert_matches!(excluded.read(staging).await, Err(StateFailure::Key(KeyFault::Excluded)), "a reader nobody added");

        let inspect = ["state", "inspect", "production", "--json"];
        let shared = succeeded(studio.run(&ann, &inspect).await?)?;
        let given = |key: &SecretString| seal(checkout, "state", &json!({ "PGPASSWORD": PASSWORD, "ZIRBANA_ROOT_KEY": key.expose_secret() }));
        checkout.define(&json!({
            "state": studio.store,
            "secrets": { "application": sealed_file("absent-app"), "suppliers": sealed_file("absent-suppliers"), "state": sealed_file("absent-state") },
            "environments": [{ "id": "environment:production", "secrets": { "state": sealed_file("state") } }]
        }))?;
        given(&bob)?;
        let inspected = succeeded(ended(&mut checkout.engine(&inspect)?).await?)?;
        assert_eq!(inspected.parse::<Value>()?, shared.parse::<Value>()?, "production, read with the credentials of its state alone");

        let plan = "removal.json";
        checkout.define(&json!({ "state": studio.store, "secrets": { "state": sealed_file("state") }, "environments": [{ "id": "environment:production" }] }))?;
        given(&ann)?;
        succeeded(ended(&mut checkout.engine(&["destroy", "production", "--out", plan])?).await?)?;
        given(&eve)?;
        let refused = ended(&mut checkout.engine(&["apply", "--plan", plan])?).await?;
        assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::NoPerm), "a plan sealed to other readers: {refused:?}");
        given(&bob)?;
        succeeded(ended(&mut checkout.engine(&["apply", "--plan", plan])?).await?).map(drop)
    };
    server.with_database("shared", sharing).await
}

#[tokio::test]
async fn a_run_from_before_a_move_of_the_state_goes_on_under_its_id_after_it() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    let resuming = async |database: &str| -> Result<(), Box<dyn Error>> {
        let (studio, key) = (Studio::on(&server, database).await?, StateKey::generate());
        studio.define(None)?;
        let rejected = ended(&mut studio.checkout.engine(&["apply", "production", "app:absent", "--progress", "json"])?).await?;
        let first = rejected.stderr.split(|&byte| byte == b'\n').next().ok_or("no run identity")?;
        let Progress::Run { id, .. } = zirbana::decoding::read::<Progress>(first)? else { return Err(String::from_utf8(rejected.stderr)?.into()) };
        succeeded(studio.run(&key, &["state", "move", "--to", &studio.store.to_string()]).await?)?;

        studio.define(Some(&studio.store))?;
        let operation = async |action: &str| -> Result<RunReport, Box<dyn Error>> {
            let output = studio.run(&key, &["run", action, &id.to_string(), "production", "--json"]).await?;
            Ok(zirbana::decoding::read(succeeded(output)?.as_bytes())?)
        };
        let before = operation("follow").await?;
        assert_eq!(operation("resume").await?.run.id, id, "the run that was resumed");
        let after = operation("follow").await?;
        assert!(after.updated_at > before.updated_at, "the run went on: {before} then {after}");
        for report in [before, after] {
            let RunState::Failed { failure } = report.status else { return Err(report.to_string().into()) };
            assert_eq!((failure.run.as_ref().map(|handle| handle.id), failure.class), (Some(id), FailureClass::Refused), "the run still refuses the unknown app");
        }
        Ok(())
    };
    server.with_database("resumed", resuming).await
}

// --- [SEALED_FILES]

#[tokio::test]
async fn a_command_of_an_app_gets_the_value_its_sealed_file_has_now() -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::new(&local_docker().await?, "sealed")?;
    let web = json!({ "id": "app:web", "source": { "image": { "reference": BUSYBOX } }, "settings": { "message": { "secret": { "name": "APP_MESSAGE" } } } });
    checkout.define(&json!({ "apps": [web], "local": { "secrets": sealed_file("app") } }))?;
    let mut messages = Vec::new();
    for message in ["first", "rotated"] {
        seal(&checkout, "app", &json!({ "APP_MESSAGE": message }))?;
        messages.push(succeeded(ended(&mut checkout.engine(&["exec", "app:web", "--", "printenv", "ZIRBANA_MESSAGE"])?).await?)?);
    }
    assert_eq!(messages, ["first\n", "rotated\n"], "what the command reads before and after an edit of the file");
    Ok(())
}
