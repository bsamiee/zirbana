use core::{assert_matches, error::Error, time::Duration};
use std::{collections::BTreeSet, process::Output};

use aws_sdk_s3::primitives::ByteStream;
use futures::TryStreamExt;
use jiff::{SignedDuration, Timestamp};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::{literal, reference::Address};
use zirbana_backup::{Capture, Repository, Store, Subject};
use zirbana_backup_tests::{capture, file};
use zirbana_deployment::FailureClass;
use zirbana_deployment::definition::Source;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::requests::invoke;
use zirbana_deployment::requests::releases::Apply;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres_tests::{PASSWORD, SharedServer};
use zirbana_provisioning::{graph::Action, outputs::Outputs};
use zirbana_state::{Files, KeyFault, Postgres, Scope, StateFailure, StateKey};
use zirbana_state_tests::holder;

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::stores::archive_store;
use crate::support::{ENGINE, succeeded, unique};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Backups {
    unread: Vec<Unread>,
}

#[derive(Deserialize)]
struct Unread {
    id: Uuid,
}

// --- [TESTS] ---------------------------------------------------------------------------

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
    let run = async |credentials: [(&str, &str); 2], arguments: &[&str]| -> Result<Output, Box<dyn Error>> {
        let mut command = checkout.engine(arguments)?;
        Ok(timeout(Duration::from_secs(30), command.envs(credentials).output()).await??)
    };
    let remove = async |Subject { service, name }: &Subject, id: Uuid, form: &[&str]| run(deletion, &[&["backup", "remove", "production", service, name, &id.to_string()], form].concat()).await;

    let archives = Repository::new(Store::s3(storage.clone(), bucket.to_owned()), format!("{}/production/backups/", checkout.backend));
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
        let held = |kind, engine, declared: Option<&str>, shares: Value| {
            json!({
                "secrets": {}, "ports": {}, "shares": {},
                "ownership": { "category": ServiceKind::Resource(kind), "engine": engine, "declared": declared, "shares": shares }
            })
        };
        draft.services = serde_path_to_error::deserialize(json!({ "instances": {
            "main": held(ResourceKind::Postgres, ServiceEngine::Postgres, None, json!({ "web_db": "app:web/database:db" })),
            "rows": held(ResourceKind::Postgres, ServiceEngine::Postgres, Some("instance:rows"), json!({ "blog_db": "app:blog/database:db" })),
            "kv": held(ResourceKind::Kv, ServiceEngine::Valkey, None, json!({ "web_cart": "app:web/kv:cart" })),
        } }))?;
        for owner in ["app:web/database:db", "instance:rows", "app:web/kv:cart"] {
            let address = owner.parse::<Address>()?;
            let object = draft.records.entry(address.clone()).or_default();
            object.intend(&address, Action::Create, json!({}), Value::Null, None)?;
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
    for (reason, subject, id) in refusals {
        let refused = remove(subject, id, &["--apply"]).await?;
        assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "the archive {reason}: {refused:?}");
    }
    for (id, plan) in [(unread, "unread.json"), (kept, "kept.json")] {
        succeeded(remove(&shop, id, &["--out", plan]).await?)?;
    }
    let ids = async || storage.list_objects(bucket, "").try_filter_map(async |object| Ok(object.key)).try_collect::<BTreeSet<_>>().await;
    let before = [(&shop, unread), (&shop, kept), (&shop, locked), (&web, kept), (&blog, kept), (&cart, kept)].map(|(subject, id)| archives.key(subject, id));
    assert_eq!(ids().await?, BTreeSet::from(before.clone()), "neither a refusal nor a plan deletes anything");

    let replacement = s3.put_object().bucket(bucket).key(&before[1]).body(ByteStream::from_static(b"another")).send().await?;
    let version = replacement.version_id().ok_or("the locked bucket did not issue a replacement version")?;
    for (plan, archive, absent) in [("kept.json", kept, false), ("unread.json", unread, false), ("unread.json", unread, true)] {
        let removed = succeeded(run(deletion, &["apply", "--plan", plan, "--json"]).await?)?.parse::<Value>()?;
        assert_eq!((removed.get("archive"), removed.get("wasAbsent")), (Some(&json!(archive)), Some(&json!(absent))), "{plan}");
    }
    let versions = s3.list_object_versions().bucket(bucket).prefix(&before[1]).send().await?;
    assert_eq!(versions.versions().iter().map(aws_sdk_s3::types::ObjectVersion::version_id).collect::<Vec<_>>(), [Some(version)], "only the replacement survives");
    let [_, left @ ..] = before;
    let (entries, remaining): (BTreeSet<_>, BTreeSet<_>) = ids().await?.into_iter().partition(|key| key.contains("/.journal/"));
    let tickets = |kind: &str| entries.iter().filter_map(|key| key.split_once(kind)?.1.split('/').next()).collect::<BTreeSet<_>>();
    let deletions = tickets("/.journal/deleting/");
    assert_eq!(deletions.len(), 2, "only the two present archives require a deletion");
    assert_eq!(tickets("/.journal/closed/"), deletions, "both deletions were answered");
    assert_eq!(remaining, BTreeSet::from(left), "the reviewed archive goes alone");
    declare("elsewhere")?;
    let refused = run(deletion, &["apply", "--plan", "unread.json"]).await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "a plan of another store: {refused:?}");
    Ok(())
}

#[tokio::test]
async fn state_moves_with_every_environment_and_opens_to_its_readers_alone() -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    server.with_database("moved", async |database| moved(&server, database).await).await
}

async fn moved(server: &SharedServer, database: &str) -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::new(&local_docker().await?, "studio")?;
    let [ann, bob, eve] = [StateKey::generate(), StateKey::generate(), StateKey::generate()];
    let run = async |key: &secrecy::SecretString, arguments: &[&str]| -> Result<Output, Box<dyn Error>> {
        let mut command = checkout.engine(arguments)?;
        Ok(timeout(Duration::from_secs(30), command.env("PGPASSWORD", PASSWORD).env("ZIRBANA_ROOT_KEY", key.expose_secret()).output()).await??)
    };
    let define = |state: Option<&Value>| checkout.define(&json!({ "environments": [{ "id": "environment:production" }], "state": state }));
    let [production, staging] = [literal!(Name, "production"), literal!(Name, "staging")];
    let web = literal!(Name, "web");
    let files = Files::new(EngineHome::User(checkout.home.path()).path(Location::Directory(Directory::Store)));
    let local = ClaimStore::new(files, &checkout.backend, None);
    for environment in [&production, &staging] {
        let claim = local.open(environment, Scope::everything(), &holder("ann")).await?;
        claim.update(|draft| Ok::<_, StateFailure>(draft.hosts.insert(web.clone(), unique("key")))).await?;
        claim.release().await?;
    }
    let original_hosts = [local.read(&production).await?.hosts, local.read(&staging).await?.hosts];
    let url = format!("postgresql://postgres@127.0.0.1:{}/{database}", server.port);
    let store = json!({ "postgresStore": { "url": url } });
    define(None)?;
    let rejected = timeout(Duration::from_secs(30), checkout.engine(&["apply", "production", "app:absent", "--progress", "json"])?.output()).await??;
    assert!(!rejected.status.success(), "the missing application must fail before moving state");
    let first = rejected.stderr.split(|&byte| byte == b'\n').next().ok_or("no run identity")?;
    let Progress::Run { id, .. } = zirbana::decoding::read::<Progress>(first)? else { return Err(String::from_utf8(rejected.stderr)?.into()) };
    let unavailable = json!({ "sealedFile": { "file": "absent.age", "identity": { "file": "absent.identity" } } });
    checkout.define(&json!({ "environments": [{ "id": "environment:production" }, { "id": "environment:staging", "secrets": { "state": unavailable } }] }))?;
    let partial = run(&ann, &["state", "move", "--to", &store.to_string()]).await?;
    assert!(!partial.status.success(), "staging cannot be opened: {partial:?}");
    assert_matches!(local.read(&production).await, Err(StateFailure::Moved { .. }), "the other environment moves");
    assert_eq!(local.read(&staging).await?.hosts, original_hosts[1], "the one that cannot be opened stays");
    define(None)?;
    for _ in 0..2 {
        succeeded(run(&ann, &["state", "move", "--to", &store.to_string()]).await?)?;
    }
    assert_matches!(local.read(&production).await, Err(StateFailure::Moved { .. }));

    define(Some(&store))?;
    let readers = [&ann, &bob].into_iter().map(|key| Ok(key.expose_secret().parse::<StateKey>()?.readers().to_string())).collect::<Result<String, StateFailure>>()?;
    fs_err::write(checkout.root.path().join("readers.txt"), readers)?;
    let postgres = Postgres::open(server.login(database)).await?;
    let reader = |key: &secrecy::SecretString| key.expose_secret().parse::<StateKey>().map(|key| ClaimStore::new(postgres.clone(), &checkout.backend, Some(key)));
    let [original, added, excluded] = [reader(&ann)?, reader(&bob)?, reader(&eve)?];
    assert_eq!(original.read(&production).await?.hosts, original_hosts[0], "the original reader retains production after the move");
    assert_matches!(added.read(&production).await, Err(StateFailure::Key(KeyFault::Excluded)));
    succeeded(run(&ann, &["state", "share", "readers.txt"]).await?)?;
    assert_eq!([added.read(&production).await?.hosts, added.read(&staging).await?.hosts], original_hosts, "the new reader gains both environments");
    assert_matches!(excluded.read(&staging).await, Err(StateFailure::Key(KeyFault::Excluded)));
    let operation = async |action: &str| -> Result<RunReport, Box<dyn Error>> {
        let output = run(&bob, &["run", action, &id.to_string(), "production", "--json"]).await?;
        Ok(zirbana::decoding::read(succeeded(output)?.as_bytes())?)
    };
    let before = operation("follow").await?;
    let resumed = operation("resume").await?;
    let after = operation("follow").await?;
    assert!(after.updated_at > before.updated_at && resumed.run.id == id, "resuming after a move advances the same run");
    for report in [before, after] {
        let RunState::Failed { failure } = report.status else { return Err(report.to_string().into()) };
        assert_eq!((failure.run.as_ref().map(|handle| handle.id), failure.class), (Some(id), FailureClass::Refused), "the moved run still refuses the unknown app");
    }

    let inspect = ["state", "inspect", "production", "--json"];
    let shared = succeeded(run(&ann, &inspect).await?)?;
    let source = |name: &str| json!({ "sealedFile": { "file": format!("{name}.age"), "identity": { "file": format!("{name}.identity") } } });
    let seal = |name: &str, values: Value| -> Result<(), Box<dyn Error>> {
        let identity = age::pq::Identity::generate();
        fs_err::write(checkout.home.path().join(format!("{name}.identity")), identity.to_string().expose_secret())?;
        Ok(fs_err::write(checkout.root.path().join(format!("{name}.age")), age::encrypt(&identity.to_public(), &serde_json::to_vec(&values)?)?)?)
    };
    checkout.define(&json!({
        "state": store,
        "apps": [{ "id": "app:web", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "settings": { "message": { "secret": { "name": "APP_MESSAGE" } } } }],
        "secrets": { "application": source("unavailable-app"), "suppliers": source("unavailable-suppliers"), "state": source("unavailable-state") },
        "local": { "secrets": source("app") },
        "environments": [{ "id": "environment:production", "secrets": { "state": source("state") } }]
    }))?;
    let sealed = async |arguments: &[&str]| succeeded(timeout(Duration::from_secs(30), checkout.engine(arguments)?.output()).await??);
    for message in ["first", "rotated"] {
        seal("app", json!({ "APP_MESSAGE": message }))?;
        assert_eq!(sealed(&["exec", "app:web", "--", "printenv", "ZIRBANA_MESSAGE"]).await?, format!("{message}\n"), "the app reads the latest sealed value");
    }
    seal("state", json!({ "PGPASSWORD": PASSWORD, "ZIRBANA_ROOT_KEY": bob.expose_secret() }))?;
    assert_eq!(sealed(&inspect).await?.parse::<Value>()?, shared.parse::<Value>()?, "the second reader sees the same PostgreSQL state without app or supplier access");
    checkout.define(&json!({ "state": store, "secrets": { "state": source("state") }, "environments": [{ "id": "environment:production" }] }))?;
    let plan = "removal.json";
    let access = |key: &secrecy::SecretString| seal("state", json!({ "PGPASSWORD": PASSWORD, "ZIRBANA_ROOT_KEY": key.expose_secret() }));
    access(&ann)?;
    sealed(&["destroy", "production", "--out", plan]).await?;
    access(&eve)?;
    let host = Host {
        root: checkout.root.path().to_owned(),
        definition: Source::Project,
        secret_root: None,
        sql: None,
        home: checkout.home.path().to_owned(),
        path: std::env::var_os("PATH").unwrap_or_default(),
        engine: Engine::read(ENGINE.into())?,
        started: Timestamp::now(),
    };
    let request: Apply = serde_path_to_error::deserialize(json!({ "plan": plan }))?;
    let refused = Box::pin(invoke(request, &Run::new("apply", host.started), &host)).await;
    assert_matches!(refused, Err((error, None)) if error.class() == FailureClass::Forbidden, "a plan sealed to other readers");
    access(&bob)?;
    sealed(&["apply", "--plan", plan]).await?;

    define(Some(&store))?;
    succeeded(run(&bob, &["state", "move", "--to", "local"]).await?)?;
    define(None)?;
    assert_eq!([local.read(&production).await?.hosts, local.read(&staging).await?.hosts], original_hosts, "returning to local storage restores both environments");
    Ok(())
}
