use core::assert_matches;
use std::collections::BTreeSet;

use aws_sdk_s3::primitives::ByteStream;
use futures::TryStreamExt;
use futures::future::join_all;
use jiff::{SignedDuration, Timestamp};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sysexits::ExitCode;
use uuid::Uuid;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::literal;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_backup::{Capture, Subject};
use zirbana_backup_tests::{ArchiveStore, capture, file};
use zirbana_declarations::{ArchiveDeletion, S3Compatible, SealedFile, SealedFileIdentity, SecretSources, app, backups, environment, image, local, postgres_store, s3_compatible, sealed_file, secret};
use zirbana_deployment::FailureClass;
use zirbana_deployment::continuity::Backups;
use zirbana_deployment::continuity::removal::Removed;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::state::record::{Instance, Ownership};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_object_storage::{Engine, REGION};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres_tests::{PASSWORD, SharedServer};
use zirbana_provisioning::record::Request;
use zirbana_state::{Files, KeyFault, Postgres, StateFailure, StateKey};

use crate::support::checkout::{Checkout, revise};
use crate::support::stores::{REMOVER, WRITER, bucket_of};
use crate::support::{BUSYBOX, Invocation, WITHIN, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

fn beside(checkout: &Checkout) -> ClaimStore {
    let files = Files::new(EngineHome::User(checkout.home.path()).path(Location::Store));
    ClaimStore::new(files, &checkout.backend, None)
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
        (literal!(Name, "main"), server(ResourceKind::Postgres, ServiceEngine::Postgres, "web_db", &web)),
        (literal!(Name, "rows"), Ownership { declared: Some(rows.clone()), ..server(ResourceKind::Postgres, ServiceEngine::Postgres, "blog_db", &blog) }),
        (literal!(Name, "kv"), server(ResourceKind::Kv, ServiceEngine::KeyValue(zirbana_valkey::Engine::Valkey), "web_cart", &cart)),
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
    let (checkout, stored) = (Checkout::new("archives").await?, ArchiveStore::with_object_lock(Engine::Seaweedfs).await?);
    let (bucket, storage) = (ArchiveStore::BUCKET, stored.storage());
    let s3 = storage.s3();
    let declare = |store: S3Compatible| {
        let backup = backups(store).deletion(ArchiveDeletion::new("ARCHIVE_DELETE"));
        checkout.declare(&checkout.backend().environments(environment("production").backup(backup)))
    };
    declare(bucket_of(&stored))?;
    let remove = |Subject { service, name }: &Subject, id: Uuid, form: &[&str]| {
        let mut command = checkout.engine(&[&["backup", "remove", "production", &format!("{service}/{name}"), &id.to_string()], form].concat());
        command.envs(REMOVER);
        command
    };

    let archives = checkout.repository(&stored, "backups");
    let [shop, web, blog, cart] = [("main", "shop_db"), ("main", "web_db"), ("rows", "blog_db"), ("kv", "0")].map(|(service, name)| Subject { service: service.to_owned(), name: name.to_owned() });
    let (source, [unread, kept, locked]) = (file(b"archive")?, [1, 2, 3].map(Uuid::from_u128));
    let month = Timestamp::now() + SignedDuration::from_hours(30 * 24);
    archives.save(Capture { retain_until: Some(month), ..capture(&shop, locked, source.path()) }).await?;
    for subject in [&shop, &web, &blog, &cart] {
        archives.save(capture(subject, kept, source.path())).await?;
    }
    s3.put_object().bucket(bucket).key(archives.key(&shop, unread)).body(ByteStream::from_static(b"half")).send().await?;
    revise(&beside(&checkout), &literal!(Name, "production"), record_servers).await?;

    let listed = checkout.engine(&["backup", "list", "production"]).envs(WRITER).answer::<Backups>().await?;
    assert_eq!(listed.stores.iter().flat_map(|store| &store.listing.unread).map(|archive| archive.id.uuid).collect::<Vec<_>>(), [unread], "archives that nobody can read");
    checkout.engine(&["backup", "test", "production", "main/shop_db"]).envs(WRITER).refused(ExitCode::Unavailable).await?;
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
        let keys = storage.list_objects(bucket, "").try_filter_map(async |object| Ok(object.key.filter(|key| !key.contains("/.journal/"))));
        keys.try_collect::<BTreeSet<_>>().await
    };
    let before = [(&shop, unread), (&shop, kept), (&shop, locked), (&web, kept), (&blog, kept), (&cart, kept)].map(|(subject, id)| archives.key(subject, id));
    assert_eq!(present().await?, BTreeSet::from(before.clone()), "neither a refusal nor a plan deletes anything");

    let [_, replaced, ..] = &before;
    let replacement = s3.put_object().bucket(bucket).key(replaced).body(ByteStream::from_static(b"another")).send().await?;
    let version = replacement.version_id().ok_or("the locked bucket did not issue a replacement version")?;
    for (plan, archive, absent) in [("kept.json", kept, false), ("unread.json", unread, false), ("unread.json", unread, true)] {
        let removed = checkout.engine(&["apply", "--plan", plan]).envs(REMOVER).recorded::<Removed>().await?;
        assert_eq!((removed.archive.uuid, removed.was_absent), (archive, absent), "{plan}");
    }
    let versions = s3.list_object_versions().bucket(bucket).prefix(replaced).send().await?;
    assert_eq!(versions.versions().iter().map(aws_sdk_s3::types::ObjectVersion::version_id).collect::<Vec<_>>(), [Some(version)], "only the replacement survives");
    let [_, left @ ..] = before;
    assert_eq!(present().await?, BTreeSet::from(left), "the reviewed archive goes alone");
    declare(s3_compatible("elsewhere", stored.endpoint(), REGION))?;
    checkout.engine(&["apply", "--plan", "unread.json"]).envs(REMOVER).refused(ExitCode::DataErr).await.map_err(|failure| format!("a plan of another store: {failure}"))?;
    Ok(())
}

// --- [STATE]

#[tokio::test]
async fn state_moves_with_every_environment_that_opens_to_its_readers_alone_and_comes_back_with_all_of_them() -> Outcome {
    const INSPECT: &[&str] = &["state", "inspect", "production"];
    let (checkout, database) = (Checkout::new("studio").await?, SharedServer::of_this_run()?.database("studio").await?);
    let ([ann, bob, eve], [production, staging]) = (&[(); 3].map(|()| StateKey::generate()), &[literal!(Name, "production"), literal!(Name, "staging")]);
    let (local, store) = (beside(&checkout), postgres_store(format!("postgresql://postgres@127.0.0.1:{}/{}", database.server.port, database.name)));
    let backend = || checkout.backend().environments(environment("production"));
    let by = |key: &SecretString, arguments: &[&str]| {
        let mut command = checkout.engine(arguments);
        command.env("PGPASSWORD", PASSWORD).env("ZIRBANA_ROOT_KEY", key.expose_secret());
        command
    };
    let opened_by = async |key: &SecretString| -> Outcome<ClaimStore> {
        let moved = Postgres::open(database.server.login(&database.name)).await?;
        Ok(ClaimStore::new(moved, &checkout.backend, Some(key.expose_secret().parse()?)))
    };
    let hosts = async |store: &ClaimStore| -> Outcome<_> { Ok([store.read(production).await?.hosts, store.read(staging).await?.hosts]) };
    for environment in [production, staging] {
        revise(&local, environment, |state| Ok(state.hosts.insert("machine:web".parse()?, unique("key")))).await?;
    }
    let before = hosts(&local).await?;
    checkout.declare(&backend())?;
    let mut rejected = checkout.engine(&["apply", "production", "app:absent", "--progress", "json"]).start()?;
    let id = rejected.submitted().await?;
    rejected.ended(WITHIN).await?;

    let destination = store.document()?.to_string();
    let moving = || by(ann, &["state", "move", "--to", &destination]);
    checkout.declare(&backend().environments(environment("staging").secrets(SecretSources::new().state(sealed("absent")))))?;
    let partial = moving().within(WITHIN).await?;
    assert!(!partial.status.success(), "the credentials of staging are absent: {partial:?}");
    assert_matches!(local.read(production).await, Err(StateFailure::Moved { .. }), "the environment beside it moves: {partial:?}");
    assert_eq!(Some(&local.read(staging).await?.hosts), before.last(), "the one that cannot be opened stays");
    checkout.declare(&backend())?;
    for _ in 0..2 {
        moving().text().await?;
    }
    assert_matches!(local.read(staging).await, Err(StateFailure::Moved { .. }), "the one that opens now has followed");
    let [own, added, excluded] = [opened_by(ann).await?, opened_by(bob).await?, opened_by(eve).await?];
    assert_eq!(hosts(&own).await?, before, "both environments in PostgreSQL, after the move and its repetition");
    assert_matches!(added.read(production).await, Err(StateFailure::Key(KeyFault::Excluded)), "a reader before anybody added them");

    checkout.declare(&backend().state(&store))?;
    let operation = async |action: &str| by(ann, &["run", action, &id.to_string(), "production"]).answer::<RunReport>().await;
    let (followed, resumed, after) = (operation("follow").await?, operation("resume").await?, operation("follow").await?);
    assert!(resumed.run.id == id && after.updated_at > followed.updated_at, "the run from before the move goes on under its ID: {followed}, {resumed}, then {after}");
    for RunReport { status, .. } in [followed, after] {
        let RunState::Failed { failure } = status else { return Err(format!("{status}, though nothing declares the app").into()) };
        assert_eq!((failure.run.as_ref().map(|run| run.id), failure.class), (Some(id), FailureClass::Refused), "the run still refuses the unknown app");
    }

    let readers = [ann, bob].into_iter().map(|key| Ok(key.expose_secret().parse::<StateKey>()?.readers().to_string())).collect::<Result<String, StateFailure>>()?;
    checkout.write("readers.txt", &readers)?;
    by(ann, &["state", "share", "readers.txt"]).text().await?;
    assert_eq!(hosts(&added).await?, before, "both environments to the reader who was added");
    assert_matches!(excluded.read(staging).await, Err(StateFailure::Key(KeyFault::Excluded)), "a reader nobody added");
    let shared = by(ann, INSPECT).answer::<Value>().await?;
    let given = |key: &SecretString| seal(&checkout, "state", &json!({ "PGPASSWORD": PASSWORD, "ZIRBANA_ROOT_KEY": key.expose_secret() }));
    let opened = SecretSources::new().state(sealed("state"));
    let absent = SecretSources::new().application(sealed("absent-app")).suppliers(sealed("absent-suppliers")).state(sealed("absent-state"));
    checkout.declare(&checkout.backend().state(&store).secrets(absent).environments(environment("production").secrets(&opened)))?;
    given(bob)?;
    assert_eq!(checkout.engine(INSPECT).answer::<Value>().await?, shared, "production, read with the credentials of its state alone");

    let plan = ["apply", "--plan", "removal.json"];
    checkout.declare(&backend().state(&store).secrets(&opened))?;
    given(ann)?;
    checkout.engine(&["destroy", "production", "--out", "removal.json"]).text().await?;
    given(eve)?;
    checkout.engine(&plan).refused(ExitCode::NoPerm).await.map_err(|failure| format!("a plan sealed to other readers: {failure}"))?;
    given(bob)?;
    checkout.engine(&plan).text().await?;

    let left = hosts(&own).await?;
    checkout.engine(&["state", "move", "--to", "local"]).text().await?;
    assert_eq!(hosts(&local).await?, left, "both environments back on this computer, moved by the reader who was added");
    Ok(())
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
