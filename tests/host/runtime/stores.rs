use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use aws_sdk_s3::primitives::ByteStream;
use futures::TryStreamExt;
use futures::future::join_all;
use jiff::{SignedDuration, Timestamp};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sysexits::ExitCode;
use tokio::process::Command;
use uuid::Uuid;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_backup::{Capture, Repository, Store, Subject};
use zirbana_backup_tests::{capture, file};
use zirbana_declarations::{
    ArchiveDeletion, Backend, PostgresStore, S3Compatible, SealedFile, SealedFileIdentity, SecretSources, app, backups, environment, image, local, postgres_store, s3_compatible, sealed_file, secret,
};
use zirbana_deployment::FailureClass;
use zirbana_deployment::continuity::Backups;
use zirbana_deployment::continuity::removal::Removed;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::state::record::{Engine, Instance, Ownership};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_object_storage::REGION;
use zirbana_postgres_tests::{PASSWORD, SharedServer};
use zirbana_provisioning::record::Request;
use zirbana_state::{Files, KeyFault, Postgres, Scope, StateFailure, StateKey};
use zirbana_state_tests::holder;

use crate::support::checkout::Checkout;
use crate::support::stores::archive_store;
use crate::support::{BUSYBOX, Invocation, WITHIN, unique, variant};

// --- [TYPES] ---------------------------------------------------------------------------

struct Studio {
    checkout: Checkout,
    environments: [Name; 2],
    hosts: [BTreeMap<Id<{ Kind::Machine }>, String>; 2],
    local: ClaimStore,
    url: String,
    login: PgConnectOptions,
}

impl Studio {
    async fn on(server: &SharedServer, database: &str) -> Outcome<Self> {
        let checkout = Checkout::new("studio").await?;
        let local = beside(&checkout);
        let (environments, web) = ([literal!(Name, "production"), literal!(Name, "staging")], "machine:web".parse::<Id<{ Kind::Machine }>>()?);
        for environment in &environments {
            let claim = local.open(environment, Scope::everything(), &holder("ann")).await?;
            claim.update(|draft| Ok::<_, StateFailure>(draft.hosts.insert(web.clone(), unique("key")))).await?;
            claim.release().await?;
        }
        let hosts = hosts(&local, &environments).await?;
        let url = format!("postgresql://postgres@127.0.0.1:{}/{database}", server.port);
        Ok(Self { checkout, environments, hosts, local, url, login: server.login(database) })
    }

    // --- [DEFINITIONS]

    fn store(&self) -> PostgresStore { postgres_store(&self.url) }

    fn backend(&self) -> Backend { self.checkout.backend().environments(environment("production")) }

    // --- [COMMANDS]

    fn engine(&self, key: &SecretString, arguments: &[&str]) -> Command {
        let mut command = self.checkout.engine(arguments);
        command.env("PGPASSWORD", PASSWORD).env("ZIRBANA_ROOT_KEY", key.expose_secret());
        command
    }

    fn moving(&self, key: &SecretString) -> io::Result<Command> { Ok(self.engine(key, &["state", "move", "--to", &self.store().document()?.to_string()])) }

    async fn opened_by(&self, key: &SecretString) -> Outcome<ClaimStore> { Ok(ClaimStore::new(Postgres::open(self.login.clone()).await?, &self.checkout.backend, Some(key.expose_secret().parse()?))) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn beside(checkout: &Checkout) -> ClaimStore {
    let files = Files::new(EngineHome::User(checkout.home.path()).path(Location::Store));
    ClaimStore::new(files, &checkout.backend, None)
}

async fn hosts(store: &ClaimStore, [production, staging]: &[Name; 2]) -> Result<[BTreeMap<Id<{ Kind::Machine }>, String>; 2], StateFailure> {
    Ok([store.read(production).await?.hosts, store.read(staging).await?.hosts])
}

fn sealed(name: &str) -> SealedFile { sealed_file(format!("{name}.age"), SealedFileIdentity::file(format!("{name}.identity"))) }

fn seal(checkout: &Checkout, name: &str, values: &Value) -> Outcome {
    let identity = age::pq::Identity::generate();
    fs_err::write(checkout.path(&format!("{name}.identity")), identity.to_string().expose_secret())?;
    Ok(fs_err::write(checkout.root.path().join(format!("{name}.age")), age::encrypt(&identity.to_public(), &serde_json::to_vec(values)?)?)?)
}

fn record_servers(state: &mut Snapshot) -> Outcome {
    let [web, blog, cart] = ["app:web/database:db", "app:blog/database:db", "app:web/kv:cart"].try_map(str::parse::<Address>)?;
    let rows = "instance:rows".parse::<Id<{ Kind::Instance }>>()?;
    let server = |kind, engine, share: &str, owner: &Address| Ownership { category: ServiceKind::Resource(kind), engine, shares: [(share.to_owned(), owner.clone())].into(), .. };
    let servers = [
        (literal!(Name, "main"), server(ResourceKind::Postgres, Engine::Postgres(None), "web_db", &web)),
        (literal!(Name, "rows"), Ownership { declared: Some(rows.clone()), ..server(ResourceKind::Postgres, Engine::Postgres(None), "blog_db", &blog) }),
        (literal!(Name, "kv"), server(ResourceKind::Kv, Engine::KeyValue(zirbana_valkey::Engine::Valkey), "web_cart", &cart)),
    ];
    state.services.instances.extend(servers.map(|(name, ownership)| (name.into(), Instance { ownership: Some(Box::new(ownership)), .. })));
    for protected in [web, (&rows).into(), cart] {
        state.place(&protected, Request { protected: true, ..Request::completed((), ()) });
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[tokio::test]
async fn an_archive_goes_by_its_id_after_a_review_unless_a_protection_or_a_lock_covers_it() -> Outcome {
    let (checkout, stored) = (Checkout::new("archives").await?, archive_store("archives", true).await?);
    let (bucket, s3) = ("archives", stored.storage.s3());
    let declare = |store: S3Compatible| {
        let backup = backups(store).deletion(ArchiveDeletion::new("ARCHIVE_DELETE"));
        checkout.declare(&checkout.backend().environments(environment("production").backup(backup)))
    };
    declare(stored.store())?;
    let remove = |Subject { service, name }: &Subject, id: Uuid, form: &[&str]| {
        let mut command = checkout.engine(&[&["backup", "remove", "production", &format!("{service}/{name}"), &id.to_string()], form].concat());
        command.envs(stored.deletion);
        command
    };

    let archives = Repository::new(Store::s3(stored.storage.clone(), bucket.to_owned()), &format!("{}/production/backups/", checkout.backend));
    let [shop, web, blog, cart] = [("main", "shop_db"), ("main", "web_db"), ("rows", "blog_db"), ("kv", "0")].map(|(service, name)| Subject { service: service.to_owned(), name: name.to_owned() });
    let (source, [unread, kept, locked]) = (file(b"archive")?, [1, 2, 3].map(Uuid::from_u128));
    let month = Timestamp::now() + SignedDuration::from_hours(30 * 24);
    archives.save(Capture { retain_until: Some(month), ..capture(&shop, locked, source.path()) }).await?;
    for subject in [&shop, &web, &blog, &cart] {
        archives.save(capture(subject, kept, source.path())).await?;
    }
    s3.put_object().bucket(bucket).key(archives.key(&shop, unread)).body(ByteStream::from_static(b"half")).send().await?;
    let claim = beside(&checkout).open(&literal!(Name, "production"), Scope::everything(), &holder("ann")).await?;
    claim.update(record_servers).await?;
    claim.release().await?;

    let listed = checkout.engine(&["backup", "list", "production"]).envs(stored.writer).answer::<Backups>().await?;
    assert_eq!(listed.listing.unread.into_iter().map(|archive| archive.id).collect::<Vec<_>>(), [unread], "archives that nobody can read");
    checkout.engine(&["backup", "test", "production", "main/shop_db"]).envs(stored.writer).refused(ExitCode::Unavailable).await?;
    let refusals = [
        ("of a protected database", &web, kept),
        ("on a protected server", &blog, kept),
        ("of a protected namespace", &cart, kept),
        ("under a lock", &shop, locked),
        ("nobody saved", &shop, Uuid::nil()),
    ];
    let refused = refusals.map(async |(reason, subject, id)| remove(subject, id, &["--apply"]).refused(ExitCode::DataErr).await.map_err(|failure| format!("the archive {reason}: {failure}")));
    join_all(refused).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    for (id, plan) in [(unread, "unread.json"), (kept, "kept.json")] {
        remove(&shop, id, &["--out", plan]).text().await?;
    }
    let present = async || {
        let keys = stored.storage.list_objects(bucket, "").try_filter_map(async |object| Ok(object.key.filter(|key| !key.contains("/.journal/"))));
        keys.try_collect::<BTreeSet<_>>().await
    };
    let before = [(&shop, unread), (&shop, kept), (&shop, locked), (&web, kept), (&blog, kept), (&cart, kept)].map(|(subject, id)| archives.key(subject, id));
    assert_eq!(present().await?, BTreeSet::from(before.clone()), "neither a refusal nor a plan deletes anything");

    let [_, replaced, ..] = &before;
    let replacement = s3.put_object().bucket(bucket).key(replaced).body(ByteStream::from_static(b"another")).send().await?;
    let version = replacement.version_id().ok_or("the locked bucket did not issue a replacement version")?;
    for (plan, archive, absent) in [("kept.json", kept, false), ("unread.json", unread, false), ("unread.json", unread, true)] {
        let removed = variant::<Removed>(checkout.engine(&["apply", "--plan", plan, "--json"]).envs(stored.deletion).text().await?.as_bytes())?;
        assert_eq!((removed.archive.id, removed.was_absent), (archive, absent), "{plan}");
    }
    let versions = s3.list_object_versions().bucket(bucket).prefix(replaced).send().await?;
    assert_eq!(versions.versions().iter().map(aws_sdk_s3::types::ObjectVersion::version_id).collect::<Vec<_>>(), [Some(version)], "only the replacement survives");
    let [_, left @ ..] = before;
    assert_eq!(present().await?, BTreeSet::from(left), "the reviewed archive goes alone");
    declare(s3_compatible("elsewhere", &stored.endpoint, REGION))?;
    checkout.engine(&["apply", "--plan", "unread.json"]).envs(stored.deletion).refused(ExitCode::DataErr).await.map_err(|failure| format!("a plan of another store: {failure}"))?;
    Ok(())
}

// --- [STATE]

#[tokio::test]
async fn state_moves_with_every_environment_that_opens_and_comes_back_with_all_of_them() -> Outcome {
    let server = SharedServer::of_this_run()?;
    let moving = async |database: &str| -> Outcome {
        let (studio, key) = (Studio::on(&server, database).await?, StateKey::generate());
        let ([production, staging], [_, staged]) = (&studio.environments, &studio.hosts);
        let unopened = environment("staging").secrets(SecretSources::new().state(sealed("absent")));
        studio.checkout.declare(&studio.backend().environments(unopened))?;
        let partial = studio.moving(&key)?.within(WITHIN).await?;
        assert!(!partial.status.success(), "the credentials of staging are absent: {partial:?}");
        assert_matches!(studio.local.read(production).await, Err(StateFailure::Moved { .. }), "the environment beside it moves: {partial:?}");
        assert_eq!(studio.local.read(staging).await?.hosts, *staged, "the one that cannot be opened stays");

        studio.checkout.declare(&studio.backend())?;
        for _ in 0..2 {
            studio.moving(&key)?.text().await?;
        }
        assert_matches!(studio.local.read(staging).await, Err(StateFailure::Moved { .. }), "the one that opens now has followed");
        assert_eq!(hosts(&studio.opened_by(&key).await?, &studio.environments).await?, studio.hosts, "both environments in PostgreSQL, after the move and its repetition");

        studio.checkout.declare(&studio.backend().state(studio.store()))?;
        studio.engine(&key, &["state", "move", "--to", "local"]).text().await?;
        assert_eq!(hosts(&studio.local, &studio.environments).await?, studio.hosts, "both environments back on this computer");
        Ok(())
    };
    moving(&server.database("moved").await?.name).await
}

#[tokio::test]
async fn moved_state_and_its_saved_plans_open_to_its_readers_alone() -> Outcome {
    let server = SharedServer::of_this_run()?;
    let sharing = async |database: &str| -> Outcome {
        let studio = Studio::on(&server, database).await?;
        let ([production, staging], checkout) = (&studio.environments, &studio.checkout);
        let [ann, bob, eve] = [StateKey::generate(), StateKey::generate(), StateKey::generate()];
        checkout.declare(&studio.backend())?;
        studio.moving(&ann)?.text().await?;
        checkout.declare(&studio.backend().state(studio.store()))?;
        let [added, excluded] = [studio.opened_by(&bob).await?, studio.opened_by(&eve).await?];
        assert_matches!(added.read(production).await, Err(StateFailure::Key(KeyFault::Excluded)), "a reader before anybody added them");

        let readers = [&ann, &bob].into_iter().map(|key| Ok(key.expose_secret().parse::<StateKey>()?.readers().to_string())).collect::<Result<String, StateFailure>>()?;
        checkout.write("readers.txt", &readers)?;
        studio.engine(&ann, &["state", "share", "readers.txt"]).text().await?;
        assert_eq!(hosts(&added, &studio.environments).await?, studio.hosts, "both environments to the reader who was added");
        assert_matches!(excluded.read(staging).await, Err(StateFailure::Key(KeyFault::Excluded)), "a reader nobody added");

        let inspect = ["state", "inspect", "production"];
        let shared = studio.engine(&ann, &inspect).answer::<Value>().await?;
        let given = |key: &SecretString| seal(checkout, "state", &json!({ "PGPASSWORD": PASSWORD, "ZIRBANA_ROOT_KEY": key.expose_secret() }));
        let absent = SecretSources::new().application(sealed("absent-app")).suppliers(sealed("absent-suppliers")).state(sealed("absent-state"));
        let opened = environment("production").secrets(SecretSources::new().state(sealed("state")));
        checkout.declare(&checkout.backend().state(studio.store()).secrets(absent).environments(opened))?;
        given(&bob)?;
        assert_eq!(checkout.engine(&inspect).answer::<Value>().await?, shared, "production, read with the credentials of its state alone");

        let plan = "removal.json";
        checkout.declare(&studio.backend().state(studio.store()).secrets(SecretSources::new().state(sealed("state"))))?;
        given(&ann)?;
        checkout.engine(&["destroy", "production", "--out", plan]).text().await?;
        given(&eve)?;
        checkout.engine(&["apply", "--plan", plan]).refused(ExitCode::NoPerm).await.map_err(|failure| format!("a plan sealed to other readers: {failure}"))?;
        given(&bob)?;
        checkout.engine(&["apply", "--plan", plan]).text().await.map(drop)
    };
    sharing(&server.database("shared").await?.name).await
}

#[tokio::test]
async fn a_run_from_before_a_move_of_the_state_goes_on_under_its_id_after_it() -> Outcome {
    let server = SharedServer::of_this_run()?;
    let resuming = async |database: &str| -> Outcome {
        let (studio, key) = (Studio::on(&server, database).await?, StateKey::generate());
        studio.checkout.declare(&studio.backend())?;
        let rejected = studio.checkout.engine(&["apply", "production", "app:absent", "--progress", "json"]).within(WITHIN).await?;
        let first = rejected.stderr.split(|&byte| byte == b'\n').next().ok_or("no run identity")?;
        let Progress::Run { id, .. } = zirbana::decoding::read::<Progress>(first)? else { return Err(String::from_utf8(rejected.stderr)?.into()) };
        studio.moving(&key)?.text().await?;

        studio.checkout.declare(&studio.backend().state(studio.store()))?;
        let operation = async |action: &str| studio.engine(&key, &["run", action, &id.to_string(), "production"]).answer::<RunReport>().await;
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
    resuming(&server.database("resumed").await?.name).await
}

// --- [SEALED_FILES]

#[tokio::test]
async fn a_command_of_an_app_gets_the_value_its_sealed_file_has_now() -> Outcome {
    let checkout = Checkout::new("sealed").await?;
    let web = app("web", image(BUSYBOX)).settings("message", secret("APP_MESSAGE"));
    checkout.declare(&checkout.backend().apps(&web).local(local().secrets(sealed("app"))))?;
    for message in ["first", "rotated"] {
        seal(&checkout, "app", &json!({ "APP_MESSAGE": message }))?;
        assert_eq!(checkout.engine(&["exec", &web.address(), "--", "printenv", "ZIRBANA_MESSAGE"]).text().await?.trim_end(), message, "what the command reads after each edit of the file");
    }
    Ok(())
}
